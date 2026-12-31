use crate::CommandResult;
use axum::{
    body::Body,
    extract::{Path, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use regex::Regex;
use reqwest::Url;
use serde::Serialize;
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};
use tokio::sync::{oneshot, Semaphore};
use uuid::Uuid;

mod quality;

type ActiveRelays = HashMap<String, (Uuid, oneshot::Sender<()>)>;
static ACTIVE: LazyLock<Mutex<ActiveRelays>> = LazyLock::new(Default::default);
static URI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)(?:^|[:,])URI="([^"]*)""#).unwrap());
static UNQUOTED_URI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)(?:^|[:,])URI=[^"]"#).unwrap());
static SRT_TIMING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:(\d{1,3}):)?(\d{2}:\d{2})[,.](\d{3})\s+-->\s+(?:(\d{1,3}):)?(\d{2}:\d{2})[,.](\d{3})(?:\s.*)?$").unwrap()
});
static VTT_TIMING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:(\d{1,3}):)?(\d{2}:\d{2})[.,](\d{3})\s+-->\s+(?:(\d{1,3}):)?(\d{2}:\d{2})[.,](\d{3})(?:\s.*)?$").unwrap()
});
#[derive(Clone)]
struct Relay {
    page: Option<Url>,
    token: Uuid,
    origin: String,
    resources: Arc<Mutex<HashMap<Uuid, Resource>>>,
    permits: Arc<Semaphore>,
    subtitle_permits: Arc<Semaphore>,
    quality: Option<u16>,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Auto,
    Hls,
    HlsMaster,
    Subtitle,
    VlcSubtitle,
}

#[derive(Clone)]
struct Resource {
    url: Url,
    kind: Kind,
    referer: Option<Url>,
}

#[derive(Serialize)]
pub struct Source {
    pub url: String,
    pub tracks: Vec<String>,
}

impl Relay {
    fn link(&self, url: Url, kind: Kind, referer: Option<Url>) -> CommandResult<String> {
        if !umd_core::public_url::web_url(&url) {
            return Err("Dirección HLS inválida.".into());
        }
        let id = Uuid::new_v5(
            &self.token,
            &[&[kind as u8], url.as_str().as_bytes()].concat(),
        );
        let mut map = self.resources.lock().map_err(|_| "Reproductor ocupado.")?;
        if map.len() >= 32768 && !map.contains_key(&id) {
            return Err("La transmisión publicó demasiados recursos.".into());
        }
        let name = match kind {
            Kind::Hls | Kind::HlsMaster => "stream.m3u8",
            Kind::Subtitle => "track.vtt",
            Kind::VlcSubtitle => "track.srt",
            Kind::Auto if url.path().to_ascii_lowercase().ends_with(".mp4") => "video.mp4",
            Kind::Auto => "media",
        };
        map.insert(id, Resource { url, kind, referer });
        Ok(format!("{}/{}/{id}/{name}", self.origin, self.token))
    }
    fn manifest(&self, base: &Url, body: &str, referer: Option<&Url>) -> CommandResult<String> {
        if !body.trim_start_matches('\u{feff}').starts_with("#EXTM3U") {
            return Err("Lista HLS inválida.".into());
        }
        let mut out = String::new();
        let mut variant = false;
        let mut has_uri = false;
        for line in body.trim_start_matches('\u{feff}').lines().map(str::trim) {
            if line.starts_with("#EXT-X-DEFINE") || line.contains("{$") {
                return Err("La lista HLS usa variables externas.".into());
            }
            if line.starts_with('#') {
                if !(line == "#EXTM3U"
                    || line.starts_with("#EXT-X-")
                    || line.starts_with("#EXTINF:"))
                {
                    continue;
                }
                if UNQUOTED_URI.is_match(line) {
                    return Err("Atributo HLS no compatible.".into());
                }
                if URI.is_match(line) {
                    let mut at = 0;
                    for c in URI.captures_iter(line) {
                        let span = c.get(1).unwrap();
                        out.push_str(&line[at..span.start()]);
                        if !span.as_str().is_empty() {
                            out.push_str(
                                &self.link(
                                    base.join(span.as_str())
                                        .map_err(|_| "Dirección HLS inválida.")?,
                                    if line.starts_with("#EXT-X-MEDIA:")
                                        || line.starts_with("#EXT-X-I-FRAME-STREAM-INF:")
                                        || line.starts_with("#EXT-X-RENDITION-REPORT:")
                                    {
                                        Kind::Hls
                                    } else {
                                        Kind::Auto
                                    },
                                    referer.cloned(),
                                )?,
                            );
                            has_uri = true;
                        }
                        at = span.end();
                    }
                    out.push_str(&line[at..]);
                } else {
                    out.push_str(line);
                }
                variant |= line.starts_with("#EXT-X-STREAM-INF:");
            } else if !line.is_empty() {
                let kind = if std::mem::take(&mut variant) {
                    Kind::Hls
                } else {
                    Kind::Auto
                };
                out.push_str(&self.link(
                    base.join(line).map_err(|_| "Dirección HLS inválida.")?,
                    kind,
                    referer.cloned(),
                )?);
                has_uri = true;
            }
            out.push('\n');
        }
        if !has_uri {
            return Err("Lista HLS vacía.".into());
        }
        Ok(out)
    }
}
pub fn end(id: &str) {
    if let Ok(mut active) = ACTIVE.lock() {
        active.remove(id);
    }
}
fn end_token(id: &str, token: Uuid) {
    if let Ok(mut active) = ACTIVE.lock() {
        if active.get(id).is_some_and(|(current, _)| *current == token) {
            active.remove(id);
        }
    }
}
pub async fn start(
    id: Uuid,
    address: &str,
    referer: Option<&str>,
    hls: bool,
    tracks: &[String],
) -> CommandResult<Source> {
    start_relay(id, address, referer, hls, None, tracks.iter().map(|url| (url.as_str(), None))).await
}

pub async fn start_native(
    id: Uuid,
    address: &str,
    referer: Option<&str>,
    hls: bool,
    quality: Option<u16>,
    tracks: &[serde_json::Value],
) -> CommandResult<Source> {
    start_relay(id, address, referer, hls, quality, tracks.iter().map(|track| {
        (track["url"].as_str().unwrap_or_default(), Some(track["language"].as_str().unwrap_or_default()))
    })).await
}

async fn start_relay<'a>(
    id: Uuid,
    address: &str,
    referer: Option<&str>,
    hls: bool,
    quality: Option<u16>,
    tracks: impl Iterator<Item = (&'a str, Option<&'a str>)>,
) -> CommandResult<Source> {
    let parse = |s: &str| {
        Url::parse(s)
            .ok()
            .filter(umd_core::public_url::web_url)
            .ok_or("Fuente HLS pública inválida.")
    };
    let page = referer.map(parse).transpose()?;
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(|e| e.to_string())?;
    let relay = Relay {
        page,
        token: Uuid::new_v4(),
        origin: format!(
            "http://{}",
            listener.local_addr().map_err(|e| e.to_string())?
        ),
        resources: Default::default(),
        permits: Arc::new(Semaphore::new(16)),
        subtitle_permits: Arc::new(Semaphore::new(8)),
        quality,
    };
    let token = relay.token;
    let root = if quality.is_some() {
        relay.link(parse(address)?, Kind::HlsMaster, relay.page.clone())?
    } else if relay.page.is_some() {
        relay.link(
            parse(address)?,
            if hls { Kind::Hls } else { Kind::Auto },
            relay.page.clone(),
        )?
    } else {
        address.to_owned()
    };
    let tracks = tracks.take(100).map(|(address, language)| {
        if let Some(language) = language {
            let safe_lang = if !language.is_empty()
                && language.len() <= 48
                && language.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
            {
                language
            } else {
                "und"
            };
            // VLC reads the language of external SubRip tracks from their filenames.
            return parse(address)
                .ok()
                .and_then(|url| relay.link(url, Kind::VlcSubtitle, relay.page.clone()).ok())
                .map(|url| url.trim_end_matches(".srt").to_owned() + "." + safe_lang + ".srt")
                .unwrap_or_default();
        }
        parse(address)
            .ok()
            .and_then(|url| relay.link(url, Kind::Subtitle, relay.page.clone()).ok())
            .unwrap_or_default()
        })
        .collect();
    let id = id.to_string();
    let (tx, rx) = oneshot::channel();
    {
        let mut active = ACTIVE.lock().map_err(|_| "Reproductor ocupado.")?;
        if active.len() >= 4 && !active.contains_key(&id) {
            return Err("Hay demasiados reproductores abiertos.".into());
        }
        active.insert(id.clone(), (token, tx));
    }
    tauri::async_runtime::spawn(async move {
        let app = Router::new()
            .route(
                "/{token}/{resource}/{name}",
                get(resource).options(preflight),
            )
            .with_state(relay);
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = tokio::time::timeout(Duration::from_secs(24 * 3600), rx).await;
            })
            .await;
        end_token(&id, token);
    });
    Ok(Source { url: root, tracks })
}

pub async fn native_qualities(address: Url, page: Option<&Url>) -> CommandResult<serde_json::Value> {
    let (response, _) = crate::streams::relay_media_smart(address, page, None, false).await?;
    if !response.status().is_success() {
        return Err("No se pudo consultar la calidad del video.".into());
    }
    let master = crate::streams::bounded_text(response, 2 << 20).await?;
    Ok(serde_json::json!(quality::choices(&master)))
}

#[tauri::command]
pub async fn web_stream_relay(
    window: tauri::WebviewWindow,
    id: Uuid,
    address: String,
    referer: Option<String>,
    hls: bool,
    tracks: Vec<String>,
) -> CommandResult<Source> {
    if window.label() != "main" {
        return Err("Acción reservada a la biblioteca.".into());
    }
    start(id, &address, referer.as_deref(), hls, &tracks).await
}

fn format_hms(hours: Option<&str>, mmss: &str) -> String {
    match hours {
        Some(h) if h.len() == 1 => format!("0{h}:{mmss}"),
        Some(h) => format!("{h}:{mmss}"),
        None => format!("00:{mmss}"),
    }
}

fn subtitle_vtt(text: String) -> Option<String> {
    let text = text.trim_start_matches('\u{feff}');
    if text.lines().next().is_some_and(|line| {
        let trimmed = line.trim();
        trimmed == "WEBVTT" || trimmed.starts_with("WEBVTT ") || trimmed.starts_with("WEBVTT\t")
    }) {
        return Some(text.to_owned());
    }
    let mut out = String::from("WEBVTT\n\n");
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        let Some(timing) = SRT_TIMING.captures(line.trim()) else {
            continue;
        };
        let mut cue_lines = Vec::new();
        while lines.peek().is_some_and(|line| !line.trim().is_empty()) {
            cue_lines.push(lines.next().unwrap().trim_end_matches('\r'));
        }
        if cue_lines.is_empty() {
            continue;
        }
        let start = format_hms(timing.get(1).map(|m| m.as_str()), &timing[2]);
        let end = format_hms(timing.get(4).map(|m| m.as_str()), &timing[5]);
        out.push_str(&format!("{start}.{} --> {end}.{}\n", &timing[3], &timing[6]));
        for cue_line in cue_lines {
            out.push_str(cue_line);
            out.push('\n');
        }
        out.push('\n');
    }
    (out.len() > "WEBVTT\n\n".len()).then_some(out)
}

fn subtitle_srt(text: String) -> Option<String> {
    let text = text.trim_start_matches('\u{feff}');
    if !text.trim_start().starts_with("WEBVTT") {
        return text
            .lines()
            .any(|line| SRT_TIMING.is_match(line.trim()))
            .then(|| text.to_owned());
    }
    let mut out = String::new();
    let mut lines = text.lines().peekable();
    let mut index = 1;
    while let Some(line) = lines.next() {
        let Some(timing) = VTT_TIMING.captures(line.trim()) else {
            continue;
        };
        let mut cue_lines = Vec::new();
        while lines.peek().is_some_and(|line| !line.trim().is_empty()) {
            cue_lines.push(lines.next().unwrap().trim_end_matches('\r'));
        }
        if cue_lines.is_empty() {
            continue;
        }
        let start = format_hms(timing.get(1).map(|m| m.as_str()), &timing[2]);
        let end = format_hms(timing.get(4).map(|m| m.as_str()), &timing[5]);
        out.push_str(&format!(
            "{index}\n{start},{} --> {end},{}\n",
            &timing[3], &timing[6]
        ));
        for cue_line in cue_lines {
            out.push_str(cue_line);
            out.push('\n');
        }
        out.push('\n');
        index += 1;
    }
    (!out.is_empty()).then_some(out)
}

#[tauri::command]
pub fn close_stream_relay(window: tauri::WebviewWindow, id: Uuid) {
    if window.label() == "main" {
        end(&id.to_string());
    }
}

fn origin(headers: &HeaderMap) -> Option<Option<HeaderValue>> {
    let Some(origin) = headers.get(header::ORIGIN) else {
        return Some(None);
    };
    matches!(
        origin.to_str().ok()?,
        "http://tauri.localhost"
            | "https://tauri.localhost"
            | "tauri://localhost"
            | "http://127.0.0.1:1420"
            | "null"
    )
    .then(|| Some(origin.clone()))
}

async fn preflight(
    State(relay): State<Relay>,
    Path((token, _, _)): Path<(Uuid, Uuid, String)>,
    headers: HeaderMap,
) -> Response {
    let Some(Some(origin)) = origin(&headers).filter(|_| token == relay.token) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    Response::builder()
        .status(StatusCode::NO_CONTENT)
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin)
        .header(header::ACCESS_CONTROL_ALLOW_HEADERS, "range")
        .header(header::ACCESS_CONTROL_ALLOW_METHODS, "GET, HEAD")
        .header(header::VARY, "Origin")
        .body(Body::empty())
        .unwrap()
}
async fn resource(
    State(relay): State<Relay>,
    Path((token, id, _)): Path<(Uuid, Uuid, String)>,
    headers: HeaderMap,
) -> Response {
    let Some(origin) = origin(&headers).filter(|_| token == relay.token) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(resource) = relay
        .resources
        .lock()
        .ok()
        .and_then(|m| m.get(&id).cloned())
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let subtitle = matches!(resource.kind, Kind::Subtitle | Kind::VlcSubtitle);
    let pool = if subtitle {
        relay.subtitle_permits.clone()
    } else {
        relay.permits.clone()
    };
    let Ok(Ok(permit)) = tokio::time::timeout(
        Duration::from_secs(10),
        pool.acquire_owned(),
    )
    .await
    else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let range = headers
        .get(header::RANGE)
        .and_then(|s| s.to_str().ok())
        .filter(|s| {
            !subtitle
                && s.len() <= 80
                && s.strip_prefix("bytes=")
                    .is_some_and(|v| v.bytes().all(|b| b.is_ascii_digit() || b == b'-'))
        });
    let effective_page = resource.referer.as_ref().or(relay.page.as_ref());
    let Ok((res, next_referer)) = crate::streams::relay_media_smart(
        resource.url,
        effective_page,
        range,
        subtitle,
    )
    .await
    else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    let mime = res
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|s| s.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_owned();
    let final_url = res.url().clone();
    let mime = mime.to_ascii_lowercase();
    let is_list = matches!(resource.kind, Kind::Hls | Kind::HlsMaster)
        || mime.contains("mpegurl")
        || final_url.path().to_ascii_lowercase().ends_with(".m3u8");
    if mime.starts_with("text/html") || mime.contains("json") || mime.contains("javascript") {
        return StatusCode::BAD_GATEWAY.into_response();
    }
    let mut builder = Response::builder()
        .status(res.status())
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::VARY, "Origin");
    if let Some(origin) = origin {
        builder = builder
            .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin)
            .header(
                header::ACCESS_CONTROL_EXPOSE_HEADERS,
                "Content-Range, Accept-Ranges, Content-Length",
            );
    }
    if subtitle {
        if !res.status().is_success() {
            return StatusCode::BAD_GATEWAY.into_response();
        }
        let Ok(Ok(text)) = tokio::time::timeout(
            Duration::from_secs(12),
            crate::streams::bounded_text(res, 1024 * 1024),
        ).await else {
            return StatusCode::BAD_GATEWAY.into_response();
        };
        let (text, mime) = if resource.kind == Kind::VlcSubtitle {
            (subtitle_srt(text), "application/x-subrip; charset=utf-8")
        } else {
            (subtitle_vtt(text), "text/vtt; charset=utf-8")
        };
        let Some(text) = text else {
            return StatusCode::BAD_GATEWAY.into_response();
        };
        return builder.header(header::CONTENT_TYPE, mime)
            .body(text.into()).unwrap();
    }
    if is_list {
        let Ok(text) = crate::streams::bounded_text(res, 2 << 20).await else {
            return StatusCode::BAD_GATEWAY.into_response();
        };
        let text = if resource.kind == Kind::HlsMaster {
            let Some(filtered) = relay.quality.and_then(|id| quality::master(&text, id)) else {
                return StatusCode::BAD_GATEWAY.into_response();
            };
            filtered
        } else {
            text
        };
        let Ok(text) = relay.manifest(&final_url, &text, next_referer.as_ref()) else {
            return StatusCode::BAD_GATEWAY.into_response();
        };
        return builder
            .header(header::CONTENT_TYPE, "application/vnd.apple.mpegurl")
            .body(text.into())
            .unwrap();
    }
    for key in [
        header::CONTENT_RANGE,
        header::ACCEPT_RANGES,
        header::CONTENT_LENGTH,
    ] {
        if let Some(v) = res.headers().get(&key) {
            builder = builder.header(key, v);
        }
    }
    let mime = if mime.starts_with("video/")
        || mime.starts_with("audio/")
        || mime.starts_with("text/vtt")
    {
        &mime
    } else {
        "application/octet-stream"
    };
    let body =
        futures_util::stream::try_unfold((res, permit), |(mut upstream, permit)| async move {
            Ok::<_, reqwest::Error>(
                upstream
                    .chunk()
                    .await?
                    .map(|bytes| (bytes, (upstream, permit))),
            )
        });
    builder
        .header(header::CONTENT_TYPE, mime)
        .body(Body::from_stream(body))
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_srt_sidecars_and_preserves_existing_webvtt() {
        let srt = "\u{feff}1\r\n00:00:38,208 --> 00:00:44,700\r\n<i>Prueba</i>\r\n\r\n2\r\n00:00:50,000 --> 00:00:52,000\r\n   \r\n\r\n3\r\n0:01:00,000 --> 0:01:02,000\r\nDos\r\n";
        let vtt = "WEBVTT\n\n00:00:38.208 --> 00:00:44.700\n<i>Prueba</i>\n\n00:01:00.000 --> 00:01:02.000\nDos\n\n";
        assert_eq!(subtitle_vtt(srt.into()).as_deref(), Some(vtt));
        assert_eq!(subtitle_vtt(vtt.into()).as_deref(), Some(vtt));
        assert_eq!(subtitle_vtt("invalid subtitle".into()), None);
        let short_vtt = "WEBVTT\n\n00:38.208 --> 00:44.700 align:start\n<i>Prueba</i>\n";
        assert_eq!(subtitle_srt(short_vtt.into()).as_deref(), Some("1\n00:00:38,208 --> 00:00:44,700\n<i>Prueba</i>\n\n"));
        assert_eq!(subtitle_srt(srt.into()).as_deref(), Some(srt.trim_start_matches('\u{feff}')));
    }

    #[test]
    fn manifest_rewrites_variants_fragments_and_inline_attributes() {
        let base = Url::parse("https://media.example.org/a/master.m3u8").unwrap();
        let relay = Relay {
            page: Some(base.clone()),
            token: Uuid::new_v4(),
            origin: "http://127.0.0.1:8181".into(),
            resources: Default::default(),
            permits: Arc::new(Semaphore::new(1)),
            subtitle_permits: Arc::new(Semaphore::new(1)),
            quality: None,
        };
        let rewritten = relay
            .manifest(
                &base,
                "#EXTM3U\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXT-X-MEDIA:TYPE=SUBTITLES,NAME=\"URI=Label\",URI=\"subs/es.m3u8\"\n#EXT-X-STREAM-INF:BANDWIDTH=1000\nlow/index.m3u8\n#EXTVLCOPT:http-referrer=outer\n",
                None,
            )
            .unwrap();
        assert!(!rewritten.contains("EXTVLCOPT") && !rewritten.contains("init.mp4"));
        assert_eq!(rewritten.matches(&relay.origin).count(), 3);
        assert!(relay
            .resources
            .lock()
            .unwrap()
            .values()
            .any(|resource| resource.url.path() == "/a/low/index.m3u8"));
        assert!(relay
            .manifest(&base, "#EXTM3U\n#EXT-X-MAP:URI=unquoted.mp4\nseg.ts", None)
            .is_err());
        assert!(relay
            .manifest(&base, "#EXTM3U\nfile:///tmp/file.ts", None)
            .is_err());
    }

    #[tokio::test]
    #[ignore = "prueba local en vivo de FramexTV + hls_proxy + subtítulos + LibVLC"]
    async fn framex_live_relay_and_subtitles_verification() {
        let mut provider = umd_providers::Provider::open(umd_providers::Site::Framex)
            .await
            .unwrap();
        let client = reqwest::Client::new();

        for (name, ext, season, ep, require_subs) in [
            ("Inception", "movie/27205", None, 1, true),
            ("Fight Club", "movie/550", None, 1, false),
            ("GoT S1E1", "tv/1399", Some(1), 1, true),
        ] {
            println!("\n================ {name} ================");
            let choices = provider.framex_streams(ext, season, ep).await.unwrap();
            let first = &choices[0];
            let url = first["url"].as_str().unwrap();
            let referer = first["referer"].as_str();
            let tracks: Vec<String> = first["tracks"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|t| t["url"].as_str().map(str::to_owned))
                .collect();
            let track_langs: Vec<String> = first["tracks"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|t| format!("{}({})", t["language"].as_str().unwrap_or("?"), t["label"].as_str().unwrap_or("?")))
                .collect();
            println!("PRIMARY: label={} tracks={} first5={:?}", first["label"], tracks.len(), &track_langs[..track_langs.len().min(5)]);
            if require_subs {
                assert!(!tracks.is_empty(), "{name}: expected subtitles");
            }

            let id = Uuid::new_v4();
            let src = start(id, url, referer, true, &tracks).await.unwrap();
            let r_m = client.get(&src.url).header("Origin", "http://tauri.localhost").send().await.unwrap();
            assert!(r_m.status().is_success(), "{name}: master failed with {}", r_m.status());
            let master_body = r_m.text().await.unwrap();
            assert!(master_body.starts_with("#EXTM3U"));
            println!("  MASTER via hls_proxy: 200 OK (len={})", master_body.len());

            // Verify first 3 tracks AND Spanish track return 200 OK text/vtt with non-empty cues
            let mut idxs: Vec<usize> = (0..src.tracks.len().min(3)).collect();
            if let Some(es_idx) = first["tracks"].as_array().and_then(|a| a.iter().position(|t| t["language"] == "es")) {
                if !idxs.contains(&es_idx) { idxs.push(es_idx); }
            }
            for i in idxs {
                let rt = client.get(&src.tracks[i]).header("Origin", "http://tauri.localhost").send().await.unwrap();
                let st = rt.status();
                let ct = rt.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_owned();
                let body = rt.text().await.unwrap_or_default();
                let preview: String = body.chars().take(90).collect();
                println!("  TRACK[{i}] {} -> HTTP {st} ct={ct} len={} preview={preview:?}", track_langs[i], body.len());
                assert!(st.is_success(), "{name} track[{i}] {} failed with {st}", track_langs[i]);
                assert!(ct.starts_with("text/vtt"), "{name} track[{i}] wrong content-type: {ct}");
                assert!(body.starts_with("WEBVTT") && body.len() > 100);
            }
            end(&id.to_string());
        }

        // Verify alternate servers: Polaris (multi-audio + HLS subs), Zephyr GoT (451 proxy unwrap fallback), Cobalt Fight Club (rewritten lola subs)
        let mut alt_ok = 0usize;
        for (label, embed_url) in [
            ("Polaris Fight Club", "https://framextv.app/embed/movie/550?server=polaris"),
            ("Zephyr GoT S1E1", "https://framextv.app/embed/tv/1399/1/1?server=zephyr"),
            ("Cobalt Fight Club", "https://framextv.app/embed/movie/550?server=cobalt"),
        ] {
            println!("\n================ ALT: {label} ================");
            let pe = Url::parse(embed_url).unwrap();
            let st = match provider.framex_alternate_stream(&pe).await {
                Ok(Some(st)) => st,
                other => {
                    println!("  SKIP/UNAVAILABLE upstream: {other:?}");
                    continue;
                }
            };
            let pu = st["url"].as_str().unwrap();
            let tracks: Vec<String> = st["tracks"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|t| t["url"].as_str().map(str::to_owned))
                .collect();
            let id = Uuid::new_v4();
            let src = start(id, pu, st["referer"].as_str(), true, &tracks).await.unwrap();
            let rm = client.get(&src.url).header("Origin", "http://tauri.localhost").send().await.unwrap();
            let status = rm.status();
            let text = rm.text().await.unwrap_or_default();
            println!("  MASTER: HTTP {status} len={} tracks={}", text.len(), tracks.len());
            assert!(status.is_success(), "{label}: master returned {status}");
            if let Some(variant) = text.lines().find(|l| l.starts_with("http://127.0.0.1")) {
                let rv = client.get(variant).header("Origin", "http://tauri.localhost").send().await.unwrap();
                let vst = rv.status();
                let vbody = rv.text().await.unwrap_or_default();
                println!("  VARIANT: HTTP {vst} len={}", vbody.len());
                assert!(vst.is_success(), "{label}: variant returned {vst}");
            }
            if let Some(first_track) = src.tracks.first() {
                let rt = client.get(first_track).header("Origin", "http://tauri.localhost").send().await.unwrap();
                let tst = rt.status();
                let tbody = rt.text().await.unwrap_or_default();
                println!("  TRACK[0]: HTTP {tst} len={} head={:?}", tbody.len(), &tbody[..tbody.len().min(70)]);
                assert!(tst.is_success(), "{label}: track[0] returned {tst}");
            }
            end(&id.to_string());
            alt_ok += 1;
        }
        assert!(alt_ok >= 2, "expected at least 2 alternate servers to succeed, got {alt_ok}");

        // Verify real LibVLC playback + Spanish subtitle track selection with prioritized tracks
        println!("\n================ LIBVLC LIVE PLAYBACK + SUBTITLES ================");
        let vlc_paths = [
            std::path::PathBuf::from(r"C:\Program Files\VideoLAN\VLC\libvlc.dll"),
            std::path::PathBuf::from(r"c:\Users\halod\source\repos\UniversalMediaDistribution\rust\target\release\vlc\x64\libvlc.dll"),
        ];
        if let Some(vlc_path) = vlc_paths.into_iter().find(|p| p.is_file()) {
            use std::ffi::{c_char, c_int, c_void, CStr, CString};
            #[repr(C)]
            struct VlcTrack { id: c_int, name: *const c_char, next: *const VlcTrack }

            let choices = provider.framex_streams("movie/27205", None, 1).await.unwrap();
            let first = &choices[0];
            let url = first["url"].as_str().unwrap();
            let referer = first["referer"].as_str();
            let all_tracks: Vec<serde_json::Value> = first["tracks"].as_array().cloned().unwrap_or_default();
            // Simulate prioritizeVlcTracks(..., "es", 12)
            let mut prioritized: Vec<serde_json::Value> = all_tracks
                .iter()
                .filter(|t| t["language"] == "es")
                .take(3)
                .cloned()
                .collect();
            prioritized.extend(
                all_tracks
                    .iter()
                    .filter(|t| t["language"] == "en")
                    .take(2)
                    .cloned(),
            );
            for t in &all_tracks {
                if prioritized.len() >= 12 { break; }
                if !prioritized.iter().any(|p| p["url"] == t["url"]) {
                    prioritized.push(t.clone());
                }
            }

            let id = Uuid::new_v4();
            let native_src = start_native(id, url, referer, true, None, &prioritized).await.unwrap();
            let murl = native_src.url.clone();
            let mtracks = native_src.tracks.clone();
            let played = tokio::task::spawn_blocking(move || unsafe {
                let lib: libloading::Library = libloading::os::windows::Library::load_with_flags(&vlc_path, 0x100 | 0x800).unwrap().into();
                let new: unsafe extern "C" fn(c_int, *const *const c_char) -> *mut c_void = *lib.get(b"libvlc_new").unwrap();
                let release_core: unsafe extern "C" fn(*mut c_void) = *lib.get(b"libvlc_release").unwrap();
                let media_new: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void = *lib.get(b"libvlc_media_new_location").unwrap();
                let media_release: unsafe extern "C" fn(*mut c_void) = *lib.get(b"libvlc_media_release").unwrap();
                let add_slave: unsafe extern "C" fn(*mut c_void, c_int, u32, *const c_char) -> c_int = *lib.get(b"libvlc_media_slaves_add").unwrap();
                let from_media: unsafe extern "C" fn(*mut c_void) -> *mut c_void = *lib.get(b"libvlc_media_player_new_from_media").unwrap();
                let play: unsafe extern "C" fn(*mut c_void) -> c_int = *lib.get(b"libvlc_media_player_play").unwrap();
                let stop: unsafe extern "C" fn(*mut c_void) = *lib.get(b"libvlc_media_player_stop").unwrap();
                let release_mp: unsafe extern "C" fn(*mut c_void) = *lib.get(b"libvlc_media_player_release").unwrap();
                let get_state: unsafe extern "C" fn(*mut c_void) -> c_int = *lib.get(b"libvlc_media_player_get_state").unwrap();
                let get_len: unsafe extern "C" fn(*mut c_void) -> i64 = *lib.get(b"libvlc_media_player_get_length").unwrap();
                let get_spu_desc: unsafe extern "C" fn(*mut c_void) -> *const VlcTrack = *lib.get(b"libvlc_video_get_spu_description").unwrap();
                let get_spu: unsafe extern "C" fn(*mut c_void) -> c_int = *lib.get(b"libvlc_video_get_spu").unwrap();
                let set_spu: unsafe extern "C" fn(*mut c_void, c_int) -> c_int = *lib.get(b"libvlc_video_set_spu").unwrap();
                let free_desc: unsafe extern "C" fn(*const VlcTrack) = *lib.get(b"libvlc_track_description_list_release").unwrap();

                let args = [c"--vout=dummy".as_ptr(), c"--aout=dummy".as_ptr(), c"--no-video-title-show".as_ptr()];
                let core = new(args.len() as c_int, args.as_ptr());
                let src_c = CString::new(murl).unwrap();
                let media = media_new(core, src_c.as_ptr());
                for t in &mtracks {
                    if !t.is_empty() {
                        let tc = CString::new(t.as_str()).unwrap();
                        add_slave(media, 0, 2, tc.as_ptr());
                    }
                }
                let mp = from_media(media);
                media_release(media);
                play(mp);
                let t0 = std::time::Instant::now();
                let mut ok = false;
                while t0.elapsed() < Duration::from_secs(15) {
                    let st = get_state(mp);
                    if st == 3 {
                        std::thread::sleep(Duration::from_secs(2));
                        let len = get_len(mp);
                        let mut spu_list = Vec::new();
                        let head = get_spu_desc(mp);
                        let mut cur = head;
                        while !cur.is_null() {
                            let name = if (*cur).name.is_null() { String::new() } else { CStr::from_ptr((*cur).name).to_string_lossy().into_owned() };
                            spu_list.push(((*cur).id, name));
                            cur = (*cur).next;
                        }
                        if !head.is_null() { free_desc(head); }
                        println!("  VLC Playing in {:.1}s! len={len}ms spu_count={} first6={:?}", t0.elapsed().as_secs_f32(), spu_list.len(), &spu_list[..spu_list.len().min(6)]);
                        if let Some((sid, sname)) = spu_list.iter().find(|(id, name)| *id >= 0 && (name.contains("Espa") || name.contains("Span"))) {
                            let r = set_spu(mp, *sid);
                            let now = get_spu(mp);
                            println!("  VLC set_spu({sid} {sname:?}) => {r}, active={now}");
                            ok = len > 0 && r == 0 && now == *sid;
                        }
                        break;
                    }
                    if st == 7 { break; }
                    std::thread::sleep(Duration::from_millis(250));
                }
                stop(mp);
                release_mp(mp);
                release_core(core);
                ok
            }).await.unwrap();
            end(&id.to_string());
            assert!(played, "LibVLC failed to play or activate Spanish subtitles");
        }
    }
}
