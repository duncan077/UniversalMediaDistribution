mod ad_block;
mod engine;
mod store;
mod upload;
mod webview;

use engine::{CrawlEngine, LiveStatus};
use serde::Serialize;
use store::{provider_base, provider_name, EventRow, LocalStore, ProviderRow};
use tauri::{AppHandle, Manager, State};
use tauri_plugin_dialog::DialogExt;
use url::Url;

type CommandResult<T> = Result<T, String>;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    catalog_titles: i64,
    catalog_revision: i64,
    catalog_updated_at: String,
    data_directory: String,
    webview_host: Option<String>,
    webview_url: Option<String>,
    auto_scrape_manual: bool,
    block_webview_ads: bool,
    parallel_webviews: usize,
    upload: upload::UploadStatus,
    live: LiveStatus,
    providers: Vec<ProviderRow>,
    events: Vec<EventRow>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportReply {
    saved: bool,
    path: Option<String>,
    items: usize,
    bytes: usize,
    thumbnails: usize,
}

#[tauri::command]
async fn crawler_snapshot(app: AppHandle, engine: State<'_, CrawlEngine>) -> CommandResult<Snapshot> {
    let live = engine.live_status();
    let webview_host = engine.webview.is_open(&app);
    let webview_url = engine.webview.current_url(&app).map(|u| u.to_string());
    let store = engine.store.clone();
    let upload = engine.upload.clone();
    let active = live
        .active_providers
        .keys()
        .chain(live.active_provider.iter())
        .cloned()
        .collect();
    let data_dir = store.directory.to_string_lossy().into_owned();
    tokio::task::spawn_blocking(move || {
        let (catalog_titles, catalog_revision, catalog_updated_at) =
            store.catalog.crawl_summary().map_err(|e| e.to_string())?;
        let auto_scrape_manual = store.auto_scrape_manual();
        let block_webview_ads = store.block_webview_ads();
        let parallel_webviews = store.parallel_webviews();
        let providers = store.providers_snapshot(&active)?;
        let events = store.recent_events(120)?;
        Ok(Snapshot {
            catalog_titles,
            catalog_revision,
            catalog_updated_at,
            data_directory: data_dir,
            webview_host,
            webview_url,
            auto_scrape_manual,
            block_webview_ads,
            parallel_webviews,
            upload: upload.status(&store)?,
            live,
            providers,
            events,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn crawler_set_upload(
    engine: State<'_, CrawlEngine>,
    webview: tauri::Webview,
    server: Option<String>,
    key: Option<String>,
) -> CommandResult<()> {
    if webview.label() != "main" {
        return Err("Configurá el envío desde la ventana principal del extractor.".into());
    }
    engine.upload.configure(engine.store.clone(), server, key).await
}

#[tauri::command]
async fn crawler_set_auto_scrape_manual(
    engine: State<'_, CrawlEngine>,
    enabled: bool,
) -> CommandResult<()> {
    let store = engine.store.clone();
    tokio::task::spawn_blocking(move || store.set_auto_scrape_manual(enabled))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn crawler_set_block_webview_ads(engine: State<'_, CrawlEngine>, enabled: bool) -> CommandResult<()> {
    let store = engine.store.clone();
    tokio::task::spawn_blocking(move || store.set_block_webview_ads(enabled))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn crawler_set_parallel_webviews(
    engine: State<'_, CrawlEngine>,
    count: usize,
) -> CommandResult<()> {
    let store = engine.store.clone();
    tokio::task::spawn_blocking(move || store.set_parallel_webviews(count))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn crawler_scrape_current_page(
    app: AppHandle,
    engine: State<'_, CrawlEngine>,
) -> CommandResult<String> {
    engine.scrape_current_page(app).await
}

#[tauri::command]
async fn crawler_set_provider(
    engine: State<'_, CrawlEngine>,
    provider_id: String,
    enabled: bool,
    interval_seconds: u32,
    pages_per_run: u32,
) -> CommandResult<()> {
    let store = engine.store.clone();
    tokio::task::spawn_blocking(move || {
        store.update_provider(&provider_id, enabled, interval_seconds, pages_per_run)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn crawler_open_webview(
    app: AppHandle,
    engine: State<'_, CrawlEngine>,
    provider_id: String,
) -> CommandResult<()> {
    let base = provider_base(&provider_id).ok_or_else(|| "Proveedor desconocido.".to_owned())?;
    if let Some(focused) = engine.focus_parallel_webview(&app, &provider_id) {
        return focused;
    }
    let url = Url::parse(base).map_err(|e| e.to_string())?;
    let name = provider_name(&provider_id);
    engine.webview.open_provider(&app, &url, name, &engine.store).await?;
    engine.store.log(
        Some(&provider_id),
        "webview",
        "info",
        "opened",
        &format!("Se abrió la ventana WebView visible para {name}."),
        None,
    );
    Ok(())
}

#[tauri::command]
async fn crawler_close_webview(app: AppHandle, engine: State<'_, CrawlEngine>) -> CommandResult<()> {
    engine.webview.close_provider(&app).await
}

#[tauri::command]
async fn crawler_start(
    app: AppHandle,
    engine: State<'_, CrawlEngine>,
    provider_id: Option<String>,
    retry_failures: bool,
) -> CommandResult<Vec<String>> {
    engine.start(app, provider_id, retry_failures)
}

#[tauri::command]
async fn crawler_stop(engine: State<'_, CrawlEngine>) -> CommandResult<bool> {
    Ok(engine.stop())
}

#[tauri::command]
async fn crawler_reset_provider(
    engine: State<'_, CrawlEngine>,
    provider_id: String,
) -> CommandResult<()> {
    if engine.live_status().running {
        return Err("Detené la extracción antes de reiniciar un proveedor.".into());
    }
    let store = engine.store.clone();
    tokio::task::spawn_blocking(move || store.reset_provider(&provider_id))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn crawler_export_json(
    app: AppHandle,
    engine: State<'_, CrawlEngine>,
    pretty: Option<bool>,
) -> CommandResult<ExportReply> {
    let catalog = engine.store.catalog.clone();
    let store = engine.store.clone();
    let pretty = pretty.unwrap_or(false);
    let default_name = format!(
        "umd-catalog-webview-{}.json",
        chrono::Local::now().format("%Y%m%d-%H%M")
    );
    tokio::task::spawn_blocking(move || {
        let mut doc = catalog.export_with_provider_bindings().map_err(|e| e.to_string())?;
        doc.source_label = Some("UMD WebView Crawler".into());
        let items = doc.items.len();
        if items == 0 {
            return Err("Todavía no hay títulos extraídos para exportar.".into());
        }
        let Some(file) = app
            .dialog()
            .file()
            .add_filter("Catálogo UMD (JSON)", &["json"])
            .set_file_name(&default_name)
            .blocking_save_file()
        else {
            return Ok(ExportReply {
                saved: false,
                path: None,
                items,
                bytes: 0,
                thumbnails: 0,
            });
        };
        let path = file
            .into_path()
            .map_err(|_| "No se pudo resolver la ruta de destino.".to_owned())?;
        let (bytes, thumbnails) = store.encode_export(doc, pretty)?;
        std::fs::write(&path, &bytes).map_err(|e| e.to_string())?;
        let path_str = path.to_string_lossy().into_owned();
        store.log(
            None,
            "export",
            "info",
            "completed",
            &format!("Exportado JSON con {items} títulos y {thumbnails} miniaturas adjuntas en {path_str}."),
            None,
        );
        Ok(ExportReply {
            saved: true,
            path: Some(path_str),
            items,
            bytes: bytes.len(),
            thumbnails,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn crawler_clear_catalog(engine: State<'_, CrawlEngine>) -> CommandResult<()> {
    if engine.live_status().running {
        return Err("Detené la extracción antes de vaciar el catálogo local.".into());
    }
    let store = engine.store.clone();
    tokio::task::spawn_blocking(move || {
        let empty = umd_core::CatalogDocument::new(Vec::new());
        store
            .catalog
            .publish(&empty)
            .map_err(|e| e.to_string())?;
        let mut db = store.db()?;
        let tx = db.transaction().map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM titles", [])
            .map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM thumbnail_images", [])
            .map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM cursors", [])
            .map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM fingerprints", [])
            .map_err(|e| e.to_string())?;
        tx.execute(
            "UPDATE providers SET cursor=NULL, complete=0, discovery=NULL, updates=NULL, attempt=NULL, success=NULL, failures=0, kind=NULL, retry=NULL",
            [],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        drop(db);
        store.log(
            None,
            "catalog",
            "info",
            "cleared",
            "Se vació el catálogo local del extractor.",
            None,
        );
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let dir = std::env::var("UMD_CRAWLER_DATA_DIRECTORY")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| {
                    app.path()
                        .app_local_data_dir()
                        .unwrap_or_else(|_| std::path::PathBuf::from("umd-crawler-data"))
                        .join("crawler-data")
                });
            let store = LocalStore::open(&dir)?;
            let engine = CrawlEngine::new(store)?;
            engine.start_webview_watcher(app.handle().clone());
            engine.upload.start(engine.store.clone());
            app.manage(engine);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            crawler_snapshot,
            crawler_set_provider,
            crawler_set_auto_scrape_manual,
            crawler_set_block_webview_ads,
            crawler_set_parallel_webviews,
            crawler_set_upload,
            crawler_scrape_current_page,
            crawler_open_webview,
            crawler_close_webview,
            crawler_start,
            crawler_stop,
            crawler_reset_provider,
            crawler_export_json,
            crawler_clear_catalog,
        ])
        .run(tauri::generate_context!())
        .expect("error while running UMD WebView Crawler");
}
