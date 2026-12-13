use crate::{
    ad_block,
    store::{provider_for_url, LocalStore},
};
use base64::Engine as _;
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tauri::{webview::NewWindowResponse, AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};
use tokio::sync::Mutex;
use umd_providers::{ExternalFetcher, ExternalPage, ExternalRequest, Failure};
use url::Url;

const WEBVIEW_LABEL: &str = "provider-webview";
const OLYMPUS_PROVIDER: &str = "olympusxyz";
pub(crate) const NAVIGATION_CHANGED: &str = "navigation_changed";

fn allows_olympus_navigation(url: &Url) -> bool {
    matches!(url.as_str(), "about:blank" | "about:srcdoc")
        || (url.scheme() == "https"
            && umd_core::public_url::web_url(url)
            && (provider_for_url(url) == Some(OLYMPUS_PROVIDER)
                || url.host_str() == Some("challenges.cloudflare.com")))
}

#[derive(Clone)]
pub struct WebViewRunner {
    label: Arc<str>,
    /// Serializes every WebView navigation and fetch so strictly one event runs at a time.
    lock: Arc<Mutex<()>>,
    /// Tracks the last URL opened programmatically so the manual-navigation watcher skips it.
    programmatic_url: Arc<std::sync::Mutex<Option<String>>>,
    restrict_olympus_navigation: Arc<AtomicBool>,
}

impl WebViewRunner {
    pub fn new() -> Self {
        Self::with_label(WEBVIEW_LABEL)
    }

    pub(crate) fn for_provider(id: &str) -> Self {
        Self::with_label(format!("{WEBVIEW_LABEL}-{id}"))
    }

    fn with_label(label: impl Into<Arc<str>>) -> Self {
        Self {
            label: label.into(),
            lock: Arc::default(),
            programmatic_url: Arc::default(),
            restrict_olympus_navigation: Arc::default(),
        }
    }

    pub(crate) fn focus(&self, app: &AppHandle) -> Result<(), String> {
        let window = app
            .get_webview_window(&self.label)
            .ok_or_else(|| "El WebView de este proveedor todavía se está abriendo.".to_owned())?;
        window.show().map_err(|e| e.to_string())?;
        window.set_focus().map_err(|e| e.to_string())
    }

    fn set_programmatic_url(&self, url: &Url) {
        if let Ok(mut guard) = self.programmatic_url.lock() {
            *guard = Some(normalize_url_key(url));
        }
    }

    pub fn is_programmatic_url(&self, url: &Url) -> bool {
        self.programmatic_url
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .is_some_and(|saved| saved == normalize_url_key(url))
    }

    pub fn clear_programmatic_url(&self) {
        if let Ok(mut guard) = self.programmatic_url.lock() {
            *guard = None;
        }
    }

    pub async fn open_provider(
        &self,
        app: &AppHandle,
        url: &Url,
        name: &str,
        store: &LocalStore,
    ) -> Result<(), String> {
        if url.scheme() != "https" || !umd_core::public_url::web_url(url) {
            return Err("Solo se permiten direcciones públicas HTTPS.".into());
        }
        let _guard = self.lock.lock().await;
        let title = format!("UMD WebView · {name}");
        let restrict_navigation = provider_for_url(url) == Some(OLYMPUS_PROVIDER);
        if let Some(existing) = app.get_webview_window(&self.label) {
            // The manual WebView can be reused for a different provider.
            let previous = self
                .restrict_olympus_navigation
                .swap(restrict_navigation, Ordering::Relaxed);
            let _ = existing.set_title(&title);
            let _ = existing.show();
            let same_origin = existing
                .url()
                .ok()
                .is_some_and(|current| current.origin() == url.origin());
            if !same_origin {
                self.set_programmatic_url(url);
                if let Err(error) = existing.navigate(url.clone()) {
                    self.restrict_olympus_navigation
                        .store(previous, Ordering::Relaxed);
                    self.clear_programmatic_url();
                    return Err(error.to_string());
                }
            }
            return Ok(());
        }
        self.set_programmatic_url(url);
        self.restrict_olympus_navigation
            .store(restrict_navigation, Ordering::Relaxed);
        let block_ads = store.block_webview_ads();
        let initial = if block_ads { Url::parse("about:blank").expect("valid empty page") } else { url.clone() };
        let mut builder = WebviewWindowBuilder::new(app, self.label.as_ref(), WebviewUrl::External(initial))
            .title(title)
            .inner_size(1120.0, 760.0)
            .visible(!block_ads)
            .devtools(false)
            .disable_drag_drop_handler()
            .on_new_window(|_, _| NewWindowResponse::Deny)
            .on_download(|_, _| false);
        if block_ads {
            let restriction = Arc::clone(&self.restrict_olympus_navigation);
            builder = builder
                .on_navigation(move |url| {
                    !restriction.load(Ordering::Relaxed) || allows_olympus_navigation(url)
                })
                .initialization_script_for_all_frames(umd_webview_filter::COSMETIC_SEED);
        }
        let window = builder
            .build()
            .map_err(|e| format!("No se pudo abrir la ventana WebView: {e}"))?;
        if block_ads {
            let result = async {
                ad_block::attach(&window, url, &store.directory).await?;
                window.navigate(url.clone()).map_err(|e| e.to_string())
            }.await;
            if let Err(error) = result {
                let _ = window.destroy();
                return Err(format!("No se pudo iniciar el bloqueo de anuncios: {error}"));
            }
        }
        let _ = window.show();
        Ok(())
    }

    pub async fn close_provider(&self, app: &AppHandle) -> Result<(), String> {
        let _guard = self.lock.lock().await;
        self.clear_programmatic_url();
        if let Some(window) = app.get_webview_window(&self.label) {
            window.destroy().map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub fn is_open(&self, app: &AppHandle) -> Option<String> {
        let window = app.get_webview_window(&self.label)?;
        window
            .url()
            .ok()
            .and_then(|u| u.host_str().map(str::to_owned))
            .or_else(|| Some("abierto".to_owned()))
    }

    pub fn current_url(&self, app: &AppHandle) -> Option<Url> {
        let window = app.get_webview_window(&self.label)?;
        window.url().ok()
    }

    pub async fn wait_document_complete(
        &self,
        app: &AppHandle,
        max_wait: Duration,
    ) -> Result<(), String> {
        let _guard = self.lock.lock().await;
        let deadline = Instant::now() + max_wait;
        loop {
            let Some(window) = app.get_webview_window(&self.label) else {
                return Err("La ventana WebView no está abierta.".into());
            };
            if let Ok(raw) = eval_window(&window, "document.readyState".to_owned()).await {
                if let Ok(state) = serde_json::from_str::<String>(&raw) {
                    if state == "complete" {
                        return Ok(());
                    }
                }
            }
            if Instant::now() >= deadline {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    pub async fn capture_page_snapshot(&self, app: &AppHandle) -> Result<(Url, String), String> {
        let _guard = self.lock.lock().await;
        let Some(window) = app.get_webview_window(&self.label) else {
            return Err("La ventana WebView no está abierta.".into());
        };
        let fallback_url = window
            .url()
            .map_err(|_| "No se pudo leer la URL actual del WebView.".to_owned())?;
        read_live_dom(&window, &fallback_url).await
    }

    pub async fn wait_origin_ready(
        &self,
        app: &AppHandle,
        expected: &Url,
        max_wait: Duration,
    ) -> Result<(), String> {
        let _guard = self.lock.lock().await;
        let deadline = Instant::now() + max_wait;
        let expected_origin = expected.origin().ascii_serialization();
        loop {
            let Some(window) = app.get_webview_window(&self.label) else {
                return Err("Se cerró la ventana WebView del proveedor.".into());
            };
            if let Ok(raw) = eval_window(
                &window,
                "JSON.stringify({origin: location.origin, ready: document.readyState})".to_owned(),
            )
            .await
            {
                if let Ok(text) = serde_json::from_str::<String>(&raw) {
                    if let Ok(info) = serde_json::from_str::<serde_json::Value>(&text) {
                        let origin_ok = info["origin"].as_str() == Some(expected_origin.as_str());
                        let ready_ok = info["ready"].as_str() != Some("loading");
                        if origin_ok && ready_ok {
                            return Ok(());
                        }
                    }
                }
            }
            if Instant::now() >= deadline {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    pub fn fetcher(&self, app: AppHandle, origin: Url) -> ExternalFetcher {
        let runner = self.clone();
        Arc::new(move |req: ExternalRequest| {
            let runner = runner.clone();
            let app = app.clone();
            let origin = origin.clone();
            Box::pin(async move { runner.fetch_one(&app, &origin, req).await })
        })
    }

    pub async fn fetch_one(
        &self,
        app: &AppHandle,
        session_origin: &Url,
        req: ExternalRequest,
    ) -> umd_providers::Result<ExternalPage> {
        self.fetch_with_timeout(app, session_origin, req, Duration::from_secs(30)).await
    }

    pub(crate) async fn fetch_with_timeout(
        &self,
        app: &AppHandle,
        session_origin: &Url,
        req: ExternalRequest,
        timeout: Duration,
    ) -> umd_providers::Result<ExternalPage> {
        if req.url.scheme() != "https" || !umd_core::public_url::web_url(&req.url) {
            return Err(failure("parse_or_storage_error", None));
        }
        // Strictly serialize one WebView fetch at a time.
        let _guard = self.lock.lock().await;

        let Some(window) = app.get_webview_window(&self.label) else {
            return Err(failure("challenge_or_access_denied", None));
        };

        let parallel = self.label.as_ref() != WEBVIEW_LABEL;
        let initial_url = if parallel { window.url().ok() } else { None };
        let request_error = |error: Failure| {
            if let Some(initial) = &initial_url {
                if window.url().is_ok_and(|current| {
                    normalize_url_key(&current) != normalize_url_key(initial)
                }) {
                    return failure(NAVIGATION_CHANGED, None);
                }
            }
            error
        };

        let same_origin = req.url.origin() == session_origin.origin();
        let slot = format!("__umdCrawl{}", uuid::Uuid::new_v4().simple());
        let slot_json = serde_json::to_string(&slot).map_err(|_| failure("parse_or_storage_error", None))?;
        let url_json =
            serde_json::to_string(req.url.as_str()).map_err(|_| failure("parse_or_storage_error", None))?;
        let method_json =
            serde_json::to_string(&req.method).map_err(|_| failure("parse_or_storage_error", None))?;

        let safe_headers: Vec<(String, String)> = req
            .headers
            .into_iter()
            .filter(|(k, _)| !is_forbidden_browser_header(k))
            .collect();
        let headers_json =
            serde_json::to_string(&safe_headers).map_err(|_| failure("parse_or_storage_error", None))?;
        let body_b64_json = match req.body {
            Some(bytes) => serde_json::to_string(&base64::engine::general_purpose::STANDARD.encode(bytes))
                .map_err(|_| failure("parse_or_storage_error", None))?,
            None => "null".to_owned(),
        };
        let limit = req.limit.min(16 * 1024 * 1024);
        let timeout_ms = timeout.saturating_sub(Duration::from_secs(1)).min(Duration::from_secs(25)).as_millis();
        let mode_json = if same_origin { "\"same-origin\"" } else { "\"cors\"" };
        let creds_json = if same_origin { "\"include\"" } else { "\"omit\"" };

        let start_script = format!(
            r#"(()=>{{
              window[{slot_json}]={{done:false}};
              (async()=>{{
                try{{
                  const hdrs={{}};
                  for(const [k,v] of {headers_json}) hdrs[k]=v;
                  let body=undefined;
                  const b64={body_b64_json};
                  if(b64!==null){{
                    const bin=atob(b64);
                    const arr=new Uint8Array(bin.length);
                    for(let i=0;i<bin.length;i++) arr[i]=bin.charCodeAt(i);
                    body=arr;
                  }}
                  const res=await fetch({url_json},{{
                    method:{method_json},
                    headers:hdrs,
                    body,
                    mode:{mode_json},
                    credentials:{creds_json},
                    redirect:"follow",
                    signal:AbortSignal.timeout({timeout_ms})
                  }});
                  if(Number(res.headers.get("content-length"))>{limit}){{
                    if(res.body) await res.body.cancel();
                    throw new Error("limit");
                  }}
                  let bytes=new Uint8Array(0);
                  if(res.body && res.body.getReader){{
                    const reader=res.body.getReader();
                    const chunks=[];
                    let total=0;
                    while(true){{
                      const part=await reader.read();
                      if(part.done) break;
                      total+=part.value.length;
                      if(total>{limit}){{await reader.cancel();throw new Error("limit");}}
                      chunks.push(part.value);
                    }}
                    bytes=new Uint8Array(total);
                    let off=0;
                    for(const c of chunks){{bytes.set(c,off);off+=c.length;}}
                  }} else {{
                    const buf=new Uint8Array(await res.arrayBuffer());
                    if(buf.length>{limit}) throw new Error("limit");
                    bytes=buf;
                  }}
                  window[{slot_json}]={{
                    done:true,
                    ok:true,
                    status:res.status,
                    url:res.url||{url_json},
                    retryAfter:res.headers.get("retry-after")||null,
                    bytes
                  }};
                }}catch(err){{
                  window[{slot_json}]={{done:true,ok:false,error:String(err)}};
                }}
              }})();
              return true;
            }})()"#
        );

        let started = eval_window(&window, start_script)
            .await
            .map_err(|_| request_error(failure("network", None)))?;
        if started != "true" {
            return Err(request_error(failure("network", None)));
        }

        // Full navigation replaces the document and discards the in-flight fetch slot.
        let missing_slot = if parallel { "'navigation_changed'" } else { "null" };
        let read_result = tokio::time::timeout(timeout, async {
            loop {
                let poll_script = format!(
                    "(()=>{{const s=window[{slot_json}];if(!s)return {missing_slot};if(!s.done)return null;return JSON.stringify({{ok:s.ok,status:s.status||0,url:s.url||'',retryAfter:s.retryAfter||null,len:s.bytes?s.bytes.length:0,error:s.error||''}});}})()"
                );
                let raw = eval_window(&window, poll_script)
                    .await
                    .map_err(|_| failure("network", None))?;
                if raw == "null" {
                    tokio::time::sleep(Duration::from_millis(120)).await;
                    continue;
                }
                if raw == "\"navigation_changed\"" {
                    return Err(failure(NAVIGATION_CHANGED, None));
                }
                let json_str: String =
                    serde_json::from_str(&raw).map_err(|_| failure("parse_or_storage_error", None))?;
                let meta: serde_json::Value = serde_json::from_str(&json_str)
                    .map_err(|_| failure("parse_or_storage_error", None))?;
                if meta["ok"].as_bool() != Some(true) {
                    let err_msg = meta["error"].as_str().unwrap_or_default();
                    return Err(failure(
                        if err_msg.contains("limit") {
                            "parse_or_storage_error"
                        } else {
                            "network"
                        },
                        None,
                    ));
                }
                let status = meta["status"].as_u64().unwrap_or(0) as u16;
                let final_url = meta["url"]
                    .as_str()
                    .and_then(|s| Url::parse(s).ok())
                    .filter(|u| umd_core::public_url::web_url(u))
                    .unwrap_or_else(|| req.url.clone());
                let retry_after = meta["retryAfter"].as_str().and_then(parse_retry_after);
                let total_len = meta["len"].as_u64().unwrap_or(0) as usize;
                if total_len > limit {
                    return Err(failure("parse_or_storage_error", Some(status)));
                }
                let mut bytes = Vec::with_capacity(total_len);
                for offset in (0..total_len).step_by(32768) {
                    let chunk_script = format!(
                        "(()=>{{const b=window[{slot_json}].bytes.subarray({offset},{offset}+32768);let s='';for(let i=0;i<b.length;i++)s+=String.fromCharCode(b[i]);return btoa(s);}})()"
                    );
                    let encoded = eval_window(&window, chunk_script)
                        .await
                        .map_err(|_| failure("network", None))?;
                    let b64: String = serde_json::from_str(&encoded)
                        .map_err(|_| failure("parse_or_storage_error", None))?;
                    let piece = base64::engine::general_purpose::STANDARD
                        .decode(b64)
                        .map_err(|_| failure("parse_or_storage_error", None))?;
                    bytes.extend_from_slice(&piece);
                }
                return Ok(ExternalPage {
                    bytes,
                    final_url,
                    status,
                    retry_after,
                });
            }
        })
        .await;

        let _ = eval_window(&window, format!("delete window[{slot_json}]")).await;

        let mut page = read_result
            .unwrap_or_else(|_| Err(failure("timeout", None)))
            .map_err(request_error)?;
        // If the user is already viewing this exact page in the visible WebView and a
        // secondary fetch() was rejected with 401/403, read the already-loaded DOM HTML.
        if req.method == "GET" && matches!(page.status, 401 | 403) {
            if let Ok(current) = window.url() {
                if normalize_url_key(&current) == normalize_url_key(&req.url) {
                    if let Ok((live_url, html)) = read_live_dom(&window, &current).await {
                        if !html.is_empty() && html.len() <= limit {
                            page = ExternalPage {
                                bytes: html.into_bytes(),
                                final_url: live_url,
                                status: 200,
                                retry_after: None,
                            };
                        }
                    }
                }
            }
        }
        Ok(page)
    }
}

pub fn normalize_url_key(url: &Url) -> String {
    let mut normalized = url.clone();
    normalized.set_fragment(None);
    let path = normalized.path().trim_end_matches('/').to_owned();
    normalized.set_path(if path.is_empty() { "/" } else { &path });
    normalized.to_string()
}

async fn read_live_dom(
    window: &tauri::WebviewWindow,
    fallback_url: &Url,
) -> Result<(Url, String), String> {
    let slot = format!("__umdDom{}", uuid::Uuid::new_v4().simple());
    let slot_json = serde_json::to_string(&slot).map_err(|e| e.to_string())?;
    let limit = 8 * 1024 * 1024usize;
    let init_script = format!(
        r#"(()=>{{
          try{{
            const html='<!doctype html>\n'+(document.documentElement?document.documentElement.outerHTML:'');
            const bytes=new TextEncoder().encode(html);
            if(bytes.length>{limit}) return JSON.stringify({{ok:false,error:'limit'}});
            window[{slot_json}]=bytes;
            return JSON.stringify({{ok:true,url:location.href,len:bytes.length}});
          }}catch(err){{
            return JSON.stringify({{ok:false,error:String(err)}});
          }}
        }})()"#
    );
    let raw = eval_window(window, init_script).await?;
    let json_str: String = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    let meta: serde_json::Value = serde_json::from_str(&json_str).map_err(|e| e.to_string())?;
    if meta["ok"].as_bool() != Some(true) {
        return Err(format!(
            "No se pudo leer el DOM del WebView: {}",
            meta["error"].as_str().unwrap_or("desconocido")
        ));
    }
    let live_url = meta["url"]
        .as_str()
        .and_then(|s| Url::parse(s).ok())
        .filter(|u| u.scheme() == "https" && umd_core::public_url::web_url(u))
        .unwrap_or_else(|| fallback_url.clone());
    let total_len = meta["len"].as_u64().unwrap_or(0) as usize;
    let mut bytes = Vec::with_capacity(total_len);
    for offset in (0..total_len).step_by(32768) {
        let chunk_script = format!(
            "(()=>{{const b=window[{slot_json}].subarray({offset},{offset}+32768);let s='';for(let i=0;i<b.length;i++)s+=String.fromCharCode(b[i]);return btoa(s);}})()"
        );
        let encoded = eval_window(window, chunk_script).await;
        let encoded = match encoded {
            Ok(v) => v,
            Err(err) => {
                let _ = eval_window(window, format!("delete window[{slot_json}]")).await;
                return Err(err);
            }
        };
        let b64: String = serde_json::from_str(&encoded).map_err(|e| e.to_string())?;
        let piece = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| e.to_string())?;
        bytes.extend_from_slice(&piece);
    }
    let _ = eval_window(window, format!("delete window[{slot_json}]")).await;
    let html = String::from_utf8(bytes).map_err(|e| e.to_string())?;
    Ok((live_url, html))
}

async fn eval_window(window: &tauri::WebviewWindow, script: String) -> Result<String, String> {
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    window
        .eval_with_callback(script, move |value| {
            let _ = tx.try_send(value);
        })
        .map_err(|e| e.to_string())?;
    tokio::time::timeout(Duration::from_secs(6), rx.recv())
        .await
        .map_err(|_| "El WebView no respondió a tiempo.".to_owned())?
        .ok_or_else(|| "El WebView cerró el canal.".to_owned())
}

fn is_forbidden_browser_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "origin"
            | "referer"
            | "host"
            | "user-agent"
            | "cookie"
            | "content-length"
            | "connection"
            | "accept-encoding"
    )
}

fn parse_retry_after(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    trimmed.parse::<i64>().ok().or_else(|| {
        chrono::DateTime::parse_from_rfc2822(trimmed)
            .ok()
            .map(|dt| dt.timestamp() - chrono::Utc::now().timestamp())
    })
}

fn failure(kind: &'static str, status: Option<u16>) -> Failure {
    Failure {
        kind,
        retry: 0,
        status,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn olympus_navigation_allows_catalog_and_verification_but_refuses_other_sites() {
        for address in [
            "https://olympusxyz.com/series/title",
            "https://www.olympusxyz.com/catalog?pagina=2",
            "https://challenges.cloudflare.com/widget",
            "about:blank",
        ] {
            assert!(allows_olympus_navigation(&Url::parse(address).unwrap()), "{address}");
        }
        for address in [
            "https://redirect.example/click",
            "https://olympusxyz.com.example/click",
            "http://olympusxyz.com/",
            "https://olympusxyz.com@redirect.example/",
        ] {
            assert!(!allows_olympus_navigation(&Url::parse(address).unwrap()), "{address}");
        }
    }

    #[test]
    fn parallel_providers_use_separate_windows_and_navigation_state() {
        let manual = WebViewRunner::new();
        let first = WebViewRunner::for_provider("jkanime");
        let second = WebViewRunner::for_provider("zonatmo");
        let first_fetcher = first.clone();
        let url = Url::parse("https://example.org/").unwrap();

        let _busy = first.lock.try_lock().unwrap();
        first.set_programmatic_url(&url);

        assert_ne!(first.label, second.label);
        assert_ne!(first.label, manual.label);
        assert!(first_fetcher.lock.try_lock().is_err());
        assert!(first_fetcher.is_programmatic_url(&url));
        assert!(second.lock.try_lock().is_ok());
        assert!(!second.is_programmatic_url(&url));
        assert!(!manual.is_programmatic_url(&url));
    }
}
