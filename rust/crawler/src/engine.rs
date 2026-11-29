use crate::{
    store::{now, provider_base, provider_for_url, provider_name, LocalStore, Preview},
    webview::{normalize_url_key, WebViewRunner},
};
use rusqlite::params;
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashSet, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tauri::AppHandle;
use tokio::sync::watch;
use umd_core::{capibara, CatalogItem, CatalogThumbnailUrls, MAX_DOCUMENT_BYTES};
use umd_providers::{Entry, ExternalRequest, Failure, Provider, Site};
use url::Url;
use uuid::Uuid;

struct ManualJob {
    provider_id: String,
    origin: Url,
    entries: Vec<Preview>,
}

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveStatus {
    pub running: bool,
    pub active_provider: Option<String>,
    pub active_provider_name: Option<String>,
    pub stage: Option<String>,
    pub current_item: Option<String>,
    pub updated_in_run: u64,
    pub failures_in_run: u64,
    pub message: String,
}

#[derive(Clone)]
pub struct CrawlEngine {
    pub store: LocalStore,
    pub webview: WebViewRunner,
    status: Arc<Mutex<LiveStatus>>,
    stop_tx: Arc<Mutex<Option<watch::Sender<bool>>>>,
    manual_queue: Arc<Mutex<VecDeque<ManualJob>>>,
}

impl CrawlEngine {
    pub fn new(store: LocalStore) -> Self {
        Self {
            store,
            webview: WebViewRunner::new(),
            status: Arc::new(Mutex::new(LiveStatus::default())),
            stop_tx: Arc::new(Mutex::new(None)),
            manual_queue: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    pub fn live_status(&self) -> LiveStatus {
        self.status
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    fn set_status(&self, update: impl FnOnce(&mut LiveStatus)) {
        if let Ok(mut guard) = self.status.lock() {
            update(&mut guard);
        }
    }

    async fn capture_thumbnail(
        &self,
        app: &AppHandle,
        item: &CatalogItem,
        next_request: &mut tokio::time::Instant,
        interval: Duration,
        stop: &mut watch::Receiver<bool>,
    ) {
        let Some(url) = item.metadata.get("thumbnailRef")
            .and_then(Value::as_str)
            .and_then(CatalogThumbnailUrls::source)
        else {
            return;
        };
        let key = CatalogThumbnailUrls::key(&url);
        if self.store.has_thumbnail(&key) != Ok(false) || !wait_or_stop(*next_request, stop).await {
            return;
        }
        let Some(origin) = self.webview.current_url(app) else {
            return;
        };
        let page = self.webview.fetch_with_timeout(
            app,
            &origin,
            ExternalRequest {
                url,
                method: "GET".into(),
                headers: vec![("accept".into(), "image/webp,image/jpeg,image/png,image/gif".into())],
                body: None,
                limit: 2 << 20,
            },
            Duration::from_secs(7),
        ).await;
        *next_request = tokio::time::Instant::now() + interval;
        if let Ok(umd_providers::ExternalPage { status: 200, bytes, .. }) = page {
            let store = self.store.clone();
            let _ = tokio::task::spawn_blocking(move || store.save_thumbnail(&key, &bytes)).await;
        }
    }

    pub fn stop(&self) -> bool {
        if let Ok(mut queue) = self.manual_queue.lock() {
            queue.clear();
        }
        if let Ok(guard) = self.stop_tx.lock() {
            if let Some(tx) = guard.as_ref() {
                let _ = tx.send(true);
                self.set_status(|s| s.message = "Deteniendo tras finalizar la petición actual…".into());
                return true;
            }
        }
        false
    }

    pub fn start_webview_watcher(&self, app: AppHandle) {
        let engine = self.clone();
        tauri::async_runtime::spawn(async move {
            let mut last_seen_key: Option<String> = None;
            let mut last_seen_since = Instant::now();
            let mut last_handled_key: Option<String> = None;
            loop {
                tokio::time::sleep(Duration::from_millis(650)).await;
                let Some(url) = engine.webview.current_url(&app) else {
                    last_seen_key = None;
                    last_handled_key = None;
                    continue;
                };
                if url.scheme() != "https" || !umd_core::public_url::web_url(&url) {
                    continue;
                }
                let key = normalize_url_key(&url);
                if last_seen_key.as_deref() != Some(key.as_str()) {
                    last_seen_key = Some(key);
                    last_seen_since = Instant::now();
                    continue;
                }
                if last_seen_since.elapsed() < Duration::from_millis(900) {
                    continue;
                }
                if last_handled_key.as_deref() == Some(key.as_str()) {
                    continue;
                }
                if engine.webview.is_programmatic_url(&url) {
                    last_handled_key = Some(key);
                    continue;
                }
                // User navigated away from the initial programmatic URL.
                engine.webview.clear_programmatic_url();
                last_handled_key = Some(key);

                if !engine.store.auto_scrape_manual() {
                    continue;
                }
                let Some(provider_id) = provider_for_url(&url) else {
                    continue;
                };
                if !engine.store.is_provider_enabled(provider_id).unwrap_or(false) {
                    let name = provider_name(provider_id);
                    engine.store.log(
                        Some(provider_id),
                        "manual",
                        "info",
                        "skipped",
                        &format!(
                            "Página detectada en {name}, pero está deshabilitado para WebView. Habilitalo o pulsá «Extraer página actual»."
                        ),
                        None,
                    );
                    continue;
                }
                let app_clone = app.clone();
                let eng_clone = engine.clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(err) = eng_clone.scrape_page_url(app_clone, false).await {
                        eng_clone.store.log(
                            Some(provider_id),
                            "manual",
                            "warning",
                            "failed",
                            &err,
                            None,
                        );
                    }
                });
            }
        });
    }

    pub async fn scrape_current_page(&self, app: AppHandle) -> Result<String, String> {
        self.scrape_page_url(app, true).await
    }

    async fn scrape_page_url(&self, app: AppHandle, explicit: bool) -> Result<String, String> {
        self.webview
            .wait_document_complete(&app, Duration::from_secs(6))
            .await?;
        let (final_url, html) = self.webview.capture_page_snapshot(&app).await?;
        let provider_id = provider_for_url(&final_url).ok_or_else(|| {
            "La página actual del WebView no corresponde a un proveedor compatible.".to_owned()
        })?;
        let name = provider_name(provider_id);
        if !explicit && !self.store.is_provider_enabled(provider_id)? {
            return Ok(format!(
                "{name} está deshabilitado para WebView (se omitió la extracción automática)."
            ));
        }

        let origin = final_url
            .join("/")
            .map_err(|e| format!("Origen inválido: {e}"))?;
        let interval = self.store.provider_interval(provider_id);
        let mut source = open_webview_source_for_page(
            provider_id,
            &origin,
            interval,
            app.clone(),
            self.webview.clone(),
        )
        .await
        .map_err(|err| format!("No se pudo preparar {name} para esta página ({}).", err.kind))?;

        let entries = source
            .inspect_page(&final_url, &html)
            .await
            .map_err(|err| format!("No se pudo leer la página actual de {name} ({}).", err.kind))?;

        let short_path = match final_url.query() {
            Some(q) if !q.is_empty() => format!("{}?{q}", final_url.path()),
            _ => final_url.path().to_owned(),
        };

        if entries.is_empty() {
            let msg = format!("No se detectaron títulos extraíbles en {short_path}.");
            self.store
                .log(Some(provider_id), "manual", "info", "skipped", &msg, None);
            if explicit {
                return Err(msg);
            }
            return Ok(msg);
        }

        let saved = self.store.upsert_manual_titles(provider_id, &entries)?;
        let msg = if saved == 1 {
            let title = entries[0]
                .preview
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(&entries[0].external_id);
            format!("Página manual ({short_path}): detectado «{title}». Extrayendo detalle…")
        } else {
            format!("Página manual ({short_path}): detectados {saved} títulos. Extrayendo 1 por 1…")
        };
        self.store
            .log(Some(provider_id), "manual", "info", "detected", &msg, None);

        {
            let mut queue = self
                .manual_queue
                .lock()
                .map_err(|_| "Cola de extracción manual ocupada.".to_owned())?;
            queue.push_back(ManualJob {
                provider_id: provider_id.to_owned(),
                origin,
                entries,
            });
        }
        self.ensure_manual_worker(app);
        Ok(msg)
    }

    fn ensure_manual_worker(&self, app: AppHandle) {
        let Ok(mut stop_slot) = self.stop_tx.lock() else {
            return;
        };
        if stop_slot.is_some() {
            return;
        }
        let (tx, rx) = watch::channel(false);
        *stop_slot = Some(tx);
        drop(stop_slot);

        self.set_status(|s| {
            s.running = true;
            s.stage = Some("manual".into());
            s.updated_in_run = 0;
            s.failures_in_run = 0;
            s.message = "Extrayendo página visitada en WebView…".into();
        });

        let engine = self.clone();
        tauri::async_runtime::spawn(async move {
            engine.run_manual_queue(app, rx).await;
        });
    }

    async fn run_manual_queue(&self, app: AppHandle, mut stop_rx: watch::Receiver<bool>) {
        let run_id = Uuid::new_v4().to_string();
        loop {
            if *stop_rx.borrow() {
                break;
            }
            let job = {
                self.manual_queue
                    .lock()
                    .ok()
                    .and_then(|mut q| q.pop_front())
            };
            let Some(job) = job else {
                break;
            };
            let name = provider_name(&job.provider_id);
            let interval = self.store.provider_interval(&job.provider_id);
            let distance = Duration::from_secs(interval.into());
            self.set_status(|s| {
                s.active_provider = Some(job.provider_id.clone());
                s.active_provider_name = Some(name.to_owned());
                s.stage = Some("manual".into());
                s.current_item = None;
                s.message = format!("{name}: extrayendo títulos de la página actual…");
            });

            let mut source = match open_webview_source_for_page(
                &job.provider_id,
                &job.origin,
                interval,
                app.clone(),
                self.webview.clone(),
            )
            .await
            {
                Ok(s) => s,
                Err(err) => {
                    self.record_provider_error(&job.provider_id, "manual", &err, None);
                    continue;
                }
            };

            let mut next_request = tokio::time::Instant::now();
            let mut consecutive = 0u32;
            let mut seen = HashSet::new();
            for entry in job.entries {
                if *stop_rx.borrow() {
                    break;
                }
                if !seen.insert(entry.external_id.clone()) {
                    continue;
                }
                if !wait_or_stop(next_request, &mut stop_rx).await {
                    break;
                }
                let title_label = entry
                    .preview
                    .get("name")
                    .or_else(|| entry.preview.get("title"))
                    .and_then(Value::as_str)
                    .unwrap_or(entry.external_id.as_str())
                    .to_owned();
                self.set_status(|s| {
                    s.stage = Some("manual".into());
                    s.current_item = Some(title_label.clone());
                    s.message = format!("{name}: extrayendo «{title_label}»…");
                });

                let detail_res = source.detail(&entry).await;
                next_request = tokio::time::Instant::now() + distance;

                match detail_res {
                    Ok(item) => {
                        self.capture_thumbnail(&app, &item, &mut next_request, distance, &mut stop_rx).await;
                        let catalog = self.store.catalog.clone();
                        let provider_id = job.provider_id.clone();
                        let external_id = entry.external_id.clone();
                        let merged = tokio::task::spawn_blocking(move || {
                            catalog.merge_scraped(&provider_id, &external_id, item)
                        })
                        .await
                        .ok()
                        .and_then(|r| r.ok());

                        match merged {
                            Some(changed) => {
                                consecutive = 0;
                                if let Ok(db) = self.store.db() {
                                    let _ = db.execute(
                                        "UPDATE titles SET due=?, success=?, failures=0, last_run=? WHERE provider=? AND external=?",
                                        params![now() + 7 * 86400, now(), &run_id, &job.provider_id, &entry.external_id],
                                    );
                                }
                                if changed {
                                    self.set_status(|s| s.updated_in_run += 1);
                                }
                            }
                            None => {
                                consecutive += 1;
                                let _ = self.mark_title_failed(
                                    &job.provider_id,
                                    &entry.external_id,
                                    &run_id,
                                    "parse_or_storage_error",
                                    None,
                                    false,
                                );
                                if consecutive >= 3 {
                                    break;
                                }
                            }
                        }
                    }
                    Err(err) => {
                        if matches!(
                            err.kind,
                            "throttled" | "timeout" | "network" | "challenge_or_access_denied"
                        ) {
                            self.record_provider_error(&job.provider_id, "manual", &err, None);
                            break;
                        }
                        let unsupported = err.kind == "unsupported";
                        consecutive = if unsupported { 0 } else { consecutive + 1 };
                        let _ = self.mark_title_failed(
                            &job.provider_id,
                            &entry.external_id,
                            &run_id,
                            err.kind,
                            err.status,
                            unsupported,
                        );
                        if consecutive >= 3 {
                            break;
                        }
                    }
                }
            }
        }

        let cancelled = *stop_rx.borrow();
        if let Ok(mut slot) = self.stop_tx.lock() {
            *slot = None;
        }
        let has_more = self
            .manual_queue
            .lock()
            .ok()
            .is_some_and(|q| !q.is_empty());
        if !cancelled && has_more {
            self.ensure_manual_worker(app);
            return;
        }
        self.set_status(|s| {
            s.running = false;
            s.active_provider = None;
            s.active_provider_name = None;
            s.stage = None;
            s.current_item = None;
            s.message = if cancelled {
                "Extracción manual detenida.".into()
            } else {
                format!(
                    "Página manual completada: {} títulos actualizados, {} fallos.",
                    s.updated_in_run, s.failures_in_run
                )
            };
        });
    }

    pub fn start(
        &self,
        app: AppHandle,
        only_provider: Option<String>,
        retry_failures: bool,
    ) -> Result<Vec<String>, String> {
        let targets = self.store.enabled_providers(only_provider.as_deref())?;
        if targets.is_empty() {
            return Err(if only_provider.is_some() {
                "Habilitá primero este proveedor para usar WebView.".into()
            } else {
                "No hay ningún proveedor habilitado para extraer por WebView.".into()
            });
        }
        let mut stop_slot = self
            .stop_tx
            .lock()
            .map_err(|_| "Estado del extractor ocupado.".to_owned())?;
        if stop_slot.is_some() {
            return Err("Ya hay una extracción en curso.".into());
        }
        let (tx, rx) = watch::channel(false);
        *stop_slot = Some(tx);
        drop(stop_slot);

        self.set_status(|s| {
            s.running = true;
            s.active_provider = None;
            s.active_provider_name = None;
            s.stage = Some("starting".into());
            s.current_item = None;
            s.updated_in_run = 0;
            s.failures_in_run = 0;
            s.message = format!(
                "Iniciando extracción secuencial de {} {}.",
                targets.len(),
                if targets.len() == 1 {
                    "proveedor"
                } else {
                    "proveedores"
                }
            );
        });

        let engine = self.clone();
        let queue = targets.clone();
        tauri::async_runtime::spawn(async move {
            engine.run_sequence(app, queue, retry_failures, rx).await;
        });
        Ok(targets)
    }

    async fn run_sequence(
        &self,
        app: AppHandle,
        providers: Vec<String>,
        retry_failures: bool,
        mut stop_rx: watch::Receiver<bool>,
    ) {
        let run_id = Uuid::new_v4().to_string();
        self.store.log(
            None,
            "run",
            "info",
            "started",
            &format!(
                "Comenzó extracción secuencial por WebView ({} proveedores).",
                providers.len()
            ),
            None,
        );

        // Strictly one provider at a time, never in parallel.
        for id in providers {
            if *stop_rx.borrow() {
                break;
            }
            let name = provider_name(&id);
            self.set_status(|s| {
                s.active_provider = Some(id.clone());
                s.active_provider_name = Some(name.to_owned());
                s.stage = Some("webview".into());
                s.current_item = None;
                s.message = format!("Abriendo WebView para {name}…");
            });
            if let Err(err) = self
                .crawl_provider(&app, &id, &run_id, retry_failures, &mut stop_rx)
                .await
            {
                self.store
                    .log(Some(&id), "provider", "error", "failed", &err, None);
            }
        }

        let cancelled = *stop_rx.borrow();
        self.store.log(
            None,
            "run",
            if cancelled { "warning" } else { "info" },
            if cancelled { "cancelled" } else { "completed" },
            if cancelled {
                "Extracción detenida por el usuario."
            } else {
                "Finalizó la extracción secuencial."
            },
            None,
        );

        if let Ok(mut slot) = self.stop_tx.lock() {
            *slot = None;
        }
        let has_manual = self
            .manual_queue
            .lock()
            .ok()
            .is_some_and(|q| !q.is_empty());
        if !cancelled && has_manual {
            self.ensure_manual_worker(app);
            return;
        }
        self.set_status(|s| {
            s.running = false;
            s.active_provider = None;
            s.active_provider_name = None;
            s.stage = None;
            s.current_item = None;
            s.message = if cancelled {
                "Extracción detenida.".into()
            } else {
                format!(
                    "Extracción finalizada: {} títulos actualizados, {} fallos.",
                    s.updated_in_run, s.failures_in_run
                )
            };
        });
    }

    fn record_provider_error(&self, id: &str, stage: &str, err: &Failure, custom: Option<&str>) {
        if let Ok(mut db) = self.store.db() {
            if let Ok(tx) = db.transaction() {
                let _ = tx.execute(
                    "UPDATE providers SET failures=failures+1, kind=?1, retry=?2 + CASE WHEN ?3>0 THEN ?3 ELSE min(86400, 3600*(1<<min(failures,5))) END WHERE id=?4",
                    params![err.kind, now(), err.retry, id],
                );
                let _ = tx.commit();
            }
        }
        self.set_status(|s| s.failures_in_run += 1);
        let msg = custom.unwrap_or(match err.kind {
            "challenge_or_access_denied" => {
                "El proveedor pidió verificación o denegó el acceso. Abrí su WebView visible, completá la vista y volvé a ejecutar."
            }
            "throttled" => "El proveedor solicitó esperar antes de nuevas peticiones.",
            "timeout" => "Se agotó el tiempo de espera en el WebView.",
            _ => "El proveedor no pudo completar la operación.",
        });
        self.store
            .log(Some(id), stage, "error", err.kind, msg, err.status);
    }

    async fn crawl_provider(
        &self,
        app: &AppHandle,
        id: &str,
        run_id: &str,
        retry: bool,
        stop_rx: &mut watch::Receiver<bool>,
    ) -> Result<(), String> {
        let (interval, pages_per_run, mut cursor, complete, discovery, updates, kind, retry_at) =
            self.store
                .db()?
                .query_row(
                    "SELECT interval, pages, cursor, complete, discovery, updates, kind, retry FROM providers WHERE id=?",
                    [id],
                    |r| {
                        Ok((
                            r.get::<_, u32>(0)?,
                            r.get::<_, u32>(1)?,
                            r.get::<_, Option<String>>(2)?,
                            r.get::<_, bool>(3)?,
                            r.get::<_, Option<i64>>(4)?,
                            r.get::<_, Option<i64>>(5)?,
                            r.get::<_, Option<String>>(6)?,
                            r.get::<_, Option<i64>>(7)?,
                        ))
                    },
                )
                .map_err(|e| e.to_string())?;

        if retry_at.is_some_and(|t| t > now()) && (!retry || kind.as_deref() == Some("throttled")) {
            self.store.log(
                Some(id),
                "provider",
                "info",
                "skipped",
                "En espera por límite previo del proveedor.",
                None,
            );
            return Ok(());
        }

        let base_str = provider_base(id).ok_or_else(|| "Proveedor desconocido.".to_owned())?;
        let base_url = Url::parse(base_str).map_err(|e| e.to_string())?;
        let name = provider_name(id);

        // Open visible interactive WebView on the provider origin.
        self.webview.open_provider(app, &base_url, name).await?;
        self.webview
            .wait_origin_ready(app, &base_url, Duration::from_secs(12))
            .await?;

        self.store
            .db()?
            .execute("UPDATE providers SET attempt=? WHERE id=?", params![now(), id])
            .map_err(|e| e.to_string())?;

        let mut source = open_webview_source(
            id,
            &base_url,
            interval,
            app.clone(),
            self.webview.clone(),
        )
        .await
        .map_err(|err| {
            self.record_provider_error(id, "provider", &err, None);
            format!("No se pudo inicializar {name} ({})", err.kind)
        })?;

        let distance = Duration::from_secs(interval.into());
        let mut next_request = tokio::time::Instant::now();
        let rescan = complete && discovery.unwrap_or(0) <= now() - 7 * 86400;
        if rescan {
            let mut db = self.store.db()?;
            let tx = db.transaction().map_err(|e| e.to_string())?;
            tx.execute("DELETE FROM cursors WHERE provider=?", [id])
                .map_err(|e| e.to_string())?;
            tx.execute("DELETE FROM fingerprints WHERE provider=?", [id])
                .map_err(|e| e.to_string())?;
            tx.execute(
                "UPDATE providers SET complete=0, cursor=NULL WHERE id=?",
                [id],
            )
            .map_err(|e| e.to_string())?;
            tx.commit().map_err(|e| e.to_string())?;
            cursor = None;
        }

        // Stage 1: updates + discovery (strictly sequential, page by page)
        for stage in ["updates", "discovery"] {
            if *stop_rx.borrow() {
                return Ok(());
            }
            if stage == "updates" && updates.unwrap_or(0) > now() - 86400 {
                continue;
            }
            if stage == "discovery" && complete && !rescan {
                continue;
            }
            for page_idx in 0..pages_per_run {
                if !wait_or_stop(next_request, stop_rx).await {
                    return Ok(());
                }
                self.set_status(|s| {
                    s.stage = Some(stage.to_owned());
                    s.current_item = Some(if stage == "updates" {
                        "Novedades recientes".to_owned()
                    } else {
                        format!(
                            "Página {} ({})",
                            page_idx + 1,
                            cursor.as_deref().unwrap_or("inicio")
                        )
                    });
                    s.message = format!("{name}: leyendo {stage} por WebView…");
                });

                let reply = match source
                    .list(
                        stage == "updates",
                        if stage == "updates" {
                            None
                        } else {
                            cursor.as_deref()
                        },
                    )
                    .await
                {
                    Ok(v) => v,
                    Err(err) => {
                        self.record_provider_error(id, stage, &err, None);
                        return Ok(());
                    }
                };
                next_request = tokio::time::Instant::now() + distance;

                let repeated = self.store_page_items(id, stage, &reply.0, reply.1.as_deref())?;
                if repeated {
                    self.record_provider_error(
                        id,
                        stage,
                        &Failure {
                            kind: "parse_or_storage_error",
                            retry: 0,
                            status: None,
                        },
                        Some("Se detectó un cursor o página repetida en el proveedor."),
                    );
                    return Ok(());
                }
                if stage == "discovery" {
                    cursor = reply.1;
                }
                if stage == "updates" || cursor.is_none() {
                    break;
                }
            }
        }

        // Stage 2: title details (strictly one title at a time)
        let mut consecutive = 0u32;
        loop {
            if *stop_rx.borrow() {
                return Ok(());
            }
            let Some(entry) = self.store.next_due_title(id, run_id, retry)? else {
                break;
            };
            if !wait_or_stop(next_request, stop_rx).await {
                return Ok(());
            }

            let title_label = entry
                .preview
                .get("name")
                .or_else(|| entry.preview.get("title"))
                .and_then(Value::as_str)
                .unwrap_or(entry.external_id.as_str())
                .to_owned();
            self.set_status(|s| {
                s.stage = Some("detail".into());
                s.current_item = Some(title_label.clone());
                s.message = format!("{name}: extrayendo «{title_label}»…");
            });

            let detail_res = source.detail(&entry).await;
            next_request = tokio::time::Instant::now() + distance;

            match detail_res {
                Ok(item) => {
                    self.capture_thumbnail(app, &item, &mut next_request, distance, stop_rx).await;
                    let catalog = self.store.catalog.clone();
                    let provider_id = id.to_owned();
                    let external_id = entry.external_id.clone();
                    let merged = tokio::task::spawn_blocking(move || {
                        catalog.merge_scraped(&provider_id, &external_id, item)
                    })
                    .await
                    .ok()
                    .and_then(|r| r.ok());

                    match merged {
                        Some(changed) => {
                            consecutive = 0;
                            self.store
                                .db()?
                                .execute(
                                    "UPDATE titles SET due=?, success=?, failures=0, last_run=? WHERE provider=? AND external=?",
                                    params![now() + 7 * 86400, now(), run_id, id, entry.external_id],
                                )
                                .map_err(|e| e.to_string())?;
                            if changed {
                                self.set_status(|s| s.updated_in_run += 1);
                            }
                        }
                        None => {
                            consecutive += 1;
                            self.mark_title_failed(
                                id,
                                &entry.external_id,
                                run_id,
                                "parse_or_storage_error",
                                None,
                                false,
                            )?;
                            if consecutive >= 3 {
                                self.record_provider_error(
                                    id,
                                    "circuit",
                                    &Failure {
                                        kind: "parse_or_storage_error",
                                        retry: 0,
                                        status: None,
                                    },
                                    Some("Se detuvo el proveedor tras 3 fallos seguidos."),
                                );
                                return Ok(());
                            }
                        }
                    }
                }
                Err(err) => {
                    if matches!(
                        err.kind,
                        "throttled" | "timeout" | "network" | "challenge_or_access_denied"
                    ) {
                        self.record_provider_error(id, "detail", &err, None);
                        return Ok(());
                    }
                    let unsupported = err.kind == "unsupported";
                    consecutive = if unsupported { 0 } else { consecutive + 1 };
                    self.mark_title_failed(
                        id,
                        &entry.external_id,
                        run_id,
                        err.kind,
                        err.status,
                        unsupported,
                    )?;
                    if consecutive >= 3 {
                        self.record_provider_error(
                            id,
                            "circuit",
                            &err,
                            Some("Se detuvo el proveedor tras 3 fallos seguidos."),
                        );
                        return Ok(());
                    }
                }
            }
        }

        self.store
            .db()?
            .execute(
                "UPDATE providers SET success=?, retry=NULL, kind=NULL, failures=0 WHERE id=?",
                params![now(), id],
            )
            .map_err(|e| e.to_string())?;
        self.store.log(
            Some(id),
            "provider",
            "info",
            "completed",
            &format!("Finalizó la extracción de {name}."),
            None,
        );
        Ok(())
    }

    fn store_page_items(
        &self,
        id: &str,
        stage: &str,
        items: &[Preview],
        next: Option<&str>,
    ) -> Result<bool, String> {
        let mut db = self.store.db()?;
        let tx = db.transaction().map_err(|e| e.to_string())?;
        let mut repeat = stage == "discovery"
            && match next {
                Some(cursor) => {
                    cursor.is_empty()
                        || cursor.len() > 8192
                        || tx
                            .execute("INSERT OR IGNORE INTO cursors VALUES(?,?)", params![id, cursor])
                            .map_err(|e| e.to_string())?
                            == 0
                }
                None => false,
            };
        if !repeat && stage == "discovery" && !items.is_empty() {
            let ids: BTreeSet<&str> = items.iter().map(|p| p.external_id.as_str()).collect();
            let mut digest = Sha256::new();
            for key in ids {
                digest.update((key.len() as u64).to_be_bytes());
                digest.update(key.as_bytes());
            }
            repeat = tx
                .execute(
                    "INSERT OR IGNORE INTO fingerprints VALUES(?,?)",
                    params![id, digest.finalize().as_slice()],
                )
                .map_err(|e| e.to_string())?
                == 0;
        }
        if !repeat {
            for item in items {
                if item.external_id.is_empty() || item.external_id.len() > 8192 {
                    return Err("Identificador de título inválido.".into());
                }
                tx.execute(
                    "INSERT INTO titles(provider, external, preview) VALUES(?1,?2,?3)
                     ON CONFLICT(provider, external) DO UPDATE SET
                       preview=excluded.preview,
                       due=CASE WHEN ?4 AND titles.failures=0 THEN 0 ELSE titles.due END",
                    params![
                        id,
                        item.external_id,
                        serde_json::to_string(&item.preview).map_err(|e| e.to_string())?,
                        stage == "updates"
                    ],
                )
                .map_err(|e| e.to_string())?;
            }
            if stage == "updates" {
                tx.execute("UPDATE providers SET updates=? WHERE id=?", params![now(), id])
                    .map_err(|e| e.to_string())?;
            } else {
                tx.execute(
                    "UPDATE providers SET cursor=?, complete=?, discovery=? WHERE id=?",
                    params![next, next.is_none(), now(), id],
                )
                .map_err(|e| e.to_string())?;
            }
            tx.commit().map_err(|e| e.to_string())?;
        }
        Ok(repeat)
    }

    fn mark_title_failed(
        &self,
        provider: &str,
        external: &str,
        run_id: &str,
        kind: &str,
        http_status: Option<u16>,
        unsupported: bool,
    ) -> Result<(), String> {
        self.store
            .db()?
            .execute(
                "UPDATE titles
                 SET failures=CASE WHEN ?1 THEN 0 ELSE failures+1 END,
                     due=?2+CASE WHEN ?1 THEN 604800 ELSE min(86400, 3600*(1<<min(failures,5))) END,
                     last_run=?3
                 WHERE provider=?4 AND external=?5",
                params![unsupported, now(), run_id, provider, external],
            )
            .map_err(|e| e.to_string())?;
        if !unsupported {
            self.set_status(|s| s.failures_in_run += 1);
        }
        self.store.log(
            Some(provider),
            "detail",
            if unsupported { "info" } else { "error" },
            kind,
            &format!("Se pospuso «{external}»."),
            http_status,
        );
        Ok(())
    }
}

async fn wait_or_stop(
    deadline: tokio::time::Instant,
    stop_rx: &mut watch::Receiver<bool>,
) -> bool {
    if *stop_rx.borrow() {
        return false;
    }
    tokio::select! {
        _ = tokio::time::sleep_until(deadline) => !*stop_rx.borrow(),
        _ = stop_rx.changed() => !*stop_rx.borrow(),
    }
}

enum WebViewSource {
    Native(Box<Provider>),
    Capibara {
        base: Url,
        app: AppHandle,
        webview: WebViewRunner,
    },
}

async fn open_webview_source(
    id: &str,
    base: &Url,
    interval: u32,
    app: AppHandle,
    webview: WebViewRunner,
) -> Result<WebViewSource, Failure> {
    if id == "capibaratraductor" {
        return Ok(WebViewSource::Capibara {
            base: base.clone(),
            app,
            webview,
        });
    }
    let site = Site::parse(id).ok_or(Failure {
        kind: "configuration_required",
        retry: 0,
        status: None,
    })?;
    let mut provider = Provider::open_with_interval(site, Duration::from_secs(interval.into())).await?;
    let fetcher = webview.fetcher(app, base.clone());
    provider.set_external_fetcher(fetcher);
    Ok(WebViewSource::Native(Box::new(provider)))
}

async fn open_webview_source_for_page(
    id: &str,
    origin: &Url,
    interval: u32,
    app: AppHandle,
    webview: WebViewRunner,
) -> Result<WebViewSource, Failure> {
    if id == "capibaratraductor" {
        return Ok(WebViewSource::Capibara {
            base: origin.clone(),
            app,
            webview,
        });
    }
    let site = Site::parse(id).ok_or(Failure {
        kind: "configuration_required",
        retry: 0,
        status: None,
    })?;
    let mut provider = if site == Site::Framex {
        Provider::open_with_interval(site, Duration::from_secs(interval.into())).await?
    } else {
        match Provider::open_at(site, origin.clone()).await {
            Ok(p) => p,
            Err(_) => {
                Provider::open_with_interval(site, Duration::from_secs(interval.into())).await?
            }
        }
    };
    let fetcher = webview.fetcher(app, origin.clone());
    provider.set_external_fetcher(fetcher);
    Ok(WebViewSource::Native(Box::new(provider)))
}

impl WebViewSource {
    async fn inspect_page(&mut self, url: &Url, html: &str) -> Result<Vec<Preview>, Failure> {
        match self {
            Self::Native(provider) => {
                let scraped = provider.inspect_page(url, html).await?;
                let mut entries = Vec::new();
                if let Some(title) = scraped.title {
                    entries.push(Preview {
                        external_id: title.external_id,
                        preview: title.preview,
                    });
                }
                for item in scraped.listed {
                    entries.push(Preview {
                        external_id: item.external_id,
                        preview: item.preview,
                    });
                }
                Ok(entries)
            }
            Self::Capibara { base, app, webview } => {
                let parts: Vec<_> = url
                    .path()
                    .trim_matches('/')
                    .split('/')
                    .filter(|s| !s.is_empty())
                    .collect();
                match parts.as_slice() {
                    [scan, "manga", slug]
                        if capibara::valid_slug(scan) && capibara::valid_slug(slug) =>
                    {
                        let api_url = base
                            .join(&format!("api/manga-custom/{slug}"))
                            .map_err(|_| Failure {
                                kind: "parse_or_storage_error",
                                retry: 0,
                                status: None,
                            })?;
                        let page = webview
                            .fetch_one(
                                app,
                                base,
                                ExternalRequest {
                                    url: api_url,
                                    method: "GET".into(),
                                    headers: vec![
                                        ("accept".into(), "application/json".into()),
                                        ("x-organization".into(), (*scan).to_owned()),
                                    ],
                                    body: None,
                                    limit: MAX_DOCUMENT_BYTES,
                                },
                            )
                            .await?;
                        let bytes = check_status(page)?;
                        let envelope: Value = serde_json::from_slice(&bytes).map_err(|_| Failure {
                            kind: "parse_or_storage_error",
                            retry: 0,
                            status: None,
                        })?;
                        if envelope["status"] == true {
                            if let Some(ed) = capibara::Edition::read(&envelope["data"]) {
                                return Ok(vec![Preview {
                                    external_id: ed.id.to_string(),
                                    preview: json!(ed),
                                }]);
                            }
                        }
                        Ok(Vec::new())
                    }
                    ["joint", slug] if capibara::valid_slug(slug) => {
                        let api_url = base.join(&format!("api/joint/{slug}")).map_err(|_| Failure {
                            kind: "parse_or_storage_error",
                            retry: 0,
                            status: None,
                        })?;
                        let page = webview
                            .fetch_one(
                                app,
                                base,
                                ExternalRequest {
                                    url: api_url,
                                    method: "GET".into(),
                                    headers: vec![("accept".into(), "application/json".into())],
                                    body: None,
                                    limit: MAX_DOCUMENT_BYTES,
                                },
                            )
                            .await?;
                        let bytes = check_status(page)?;
                        let envelope: Value = serde_json::from_slice(&bytes).map_err(|_| Failure {
                            kind: "parse_or_storage_error",
                            retry: 0,
                            status: None,
                        })?;
                        if envelope["status"] == true {
                            if let Some(ed) = capibara::Edition::read(&envelope["data"]) {
                                return Ok(vec![Preview {
                                    external_id: format!("joint-{}", ed.id),
                                    preview: json!(ed),
                                }]);
                            }
                        }
                        Ok(Vec::new())
                    }
                    _ => {
                        let page_num = url
                            .query_pairs()
                            .find(|(k, _)| k == "page")
                            .and_then(|(_, v)| v.parse::<u32>().ok())
                            .filter(|n| (1..=10000).contains(n))
                            .unwrap_or(1);
                        let (items, _) = self.list(false, Some(&page_num.to_string())).await?;
                        Ok(items)
                    }
                }
            }
        }
    }
    async fn list(
        &mut self,
        updates: bool,
        cursor: Option<&str>,
    ) -> Result<(Vec<Preview>, Option<String>), Failure> {
        match self {
            Self::Native(provider) => {
                let (entries, next) = if updates {
                    (provider.updates().await?, None)
                } else {
                    let page = provider.page(cursor).await?;
                    (page.items, page.next)
                };
                Ok((
                    entries
                        .into_iter()
                        .map(|e| Preview {
                            external_id: e.external_id,
                            preview: e.preview,
                        })
                        .collect(),
                    next,
                ))
            }
            Self::Capibara { base, app, webview } => {
                let page_num = cursor.unwrap_or("1").parse::<u32>().map_err(|_| Failure {
                    kind: "parse_or_storage_error",
                    retry: 0,
                    status: None,
                })?;
                let mut url = base.join("api/manga-custom").map_err(|_| Failure {
                    kind: "parse_or_storage_error",
                    retry: 0,
                    status: None,
                })?;
                url.query_pairs_mut()
                    .append_pair("page", &page_num.to_string())
                    .append_pair("limit", "20")
                    .append_pair("order", "latest")
                    .append_pair("nsfw", "false");
                let page = webview
                    .fetch_one(
                        app,
                        base,
                        ExternalRequest {
                            url,
                            method: "GET".into(),
                            headers: vec![("accept".into(), "application/json".into())],
                            body: None,
                            limit: MAX_DOCUMENT_BYTES,
                        },
                    )
                    .await?;
                let bytes = check_status(page)?;
                let envelope: Value = serde_json::from_slice(&bytes).map_err(|_| Failure {
                    kind: "parse_or_storage_error",
                    retry: 0,
                    status: None,
                })?;
                if envelope["status"] != true {
                    return Err(Failure {
                        kind: "parse_or_storage_error",
                        retry: 0,
                        status: None,
                    });
                }
                let listing = capibara::listing(&envelope["data"], page_num).map_err(|_| Failure {
                    kind: "parse_or_storage_error",
                    retry: 0,
                    status: None,
                })?;
                let items = listing
                    .items
                    .into_iter()
                    .map(|h| Preview {
                        external_id: format!(
                            "{}{}",
                            if h.edition.joint { "joint-" } else { "" },
                            h.edition.id
                        ),
                        preview: json!(h.edition),
                    })
                    .collect();
                Ok((items, listing.next_page.map(|n| n.to_string())))
            }
        }
    }

    async fn detail(&mut self, entry: &Preview) -> Result<CatalogItem, Failure> {
        match self {
            Self::Native(provider) => {
                provider
                    .detail(&Entry {
                        external_id: entry.external_id.clone(),
                        preview: entry.preview.clone(),
                    })
                    .await
            }
            Self::Capibara { base, app, webview } => {
                let ed: capibara::Edition =
                    serde_json::from_value(entry.preview.clone()).map_err(|_| Failure {
                        kind: "parse_or_storage_error",
                        retry: 0,
                        status: None,
                    })?;
                if !ed.valid() {
                    return Err(Failure {
                        kind: "parse_or_storage_error",
                        retry: 0,
                        status: None,
                    });
                }
                let part = if ed.joint { "joint" } else { "manga-custom" };
                let url = base
                    .join(&format!("api/{part}/{}", ed.slug))
                    .map_err(|_| Failure {
                        kind: "parse_or_storage_error",
                        retry: 0,
                        status: None,
                    })?;
                let mut headers = vec![("accept".into(), "application/json".into())];
                if !ed.joint {
                    headers.push(("x-organization".into(), ed.scan.clone()));
                }
                let page = webview
                    .fetch_one(
                        app,
                        base,
                        ExternalRequest {
                            url,
                            method: "GET".into(),
                            headers,
                            body: None,
                            limit: MAX_DOCUMENT_BYTES,
                        },
                    )
                    .await?;
                let bytes = check_status(page)?;
                let envelope: Value = serde_json::from_slice(&bytes).map_err(|_| Failure {
                    kind: "parse_or_storage_error",
                    retry: 0,
                    status: None,
                })?;
                if envelope["status"] != true {
                    return Err(Failure {
                        kind: "parse_or_storage_error",
                        retry: 0,
                        status: None,
                    });
                }
                capibara::detail(&ed, &envelope["data"]).map_err(|_| Failure {
                    kind: "parse_or_storage_error",
                    retry: 0,
                    status: None,
                })
            }
        }
    }
}

fn check_status(page: umd_providers::ExternalPage) -> Result<Vec<u8>, Failure> {
    if page.status == 429 || (page.status == 503 && page.retry_after.is_some()) {
        return Err(Failure {
            kind: "throttled",
            status: Some(page.status),
            retry: page.retry_after.unwrap_or(3600).clamp(1, 86400),
        });
    }
    if !(200..300).contains(&page.status) {
        return Err(Failure {
            status: Some(page.status),
            retry: 0,
            kind: match page.status {
                404 | 410 => "not_found",
                401 | 403 => "challenge_or_access_denied",
                _ => "network",
            },
        });
    }
    Ok(page.bytes)
}
