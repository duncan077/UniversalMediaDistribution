// Tauri links its Windows manifest to the application binary. The library's
// standalone test executable also invokes native dialogs that use Common Controls v6.
#[cfg(all(test, windows, target_env = "msvc"))]
#[link(name = "resource.lib", kind = "dylib", modifiers = "+verbatim")]
unsafe extern "C" {}

mod ad_filter;
mod artwork;
mod capibara;
mod chapter_lookup;
mod database;
mod downloads;
mod epub;
mod hls_proxy;
mod media;
mod metadata;
mod native_player;
mod private_files;
mod providers;
#[cfg(target_os = "android")]
mod reader_tiles;
mod remote;
mod streams;
mod torrent_manifest;
mod torrent_stream;
#[cfg(any(windows, target_os = "linux", target_os = "android"))]
mod updates;
use media::{get_progress, open_media, save_progress};
use remote::{account_backup_info, account_login, account_logout, account_restore, account_upload};

use std::io::{Read, Write};
use tauri::{Manager, State};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_fs::{FilePath, FsExt, OpenOptions};
use umd_core::{CatalogDocument, CatalogQuery, CatalogStore, LibraryPage, MAX_DOCUMENT_BYTES};
use uuid::Uuid;

type CommandResult<T> = Result<T, String>;

fn with_document<T>(
    app: &tauri::AppHandle,
    path: FilePath,
    options: OpenOptions,
    operation: impl FnOnce(std::fs::File) -> CommandResult<T>,
) -> CommandResult<T> {
    let file = app
        .fs()
        .open(path.clone(), options)
        .map_err(|e| e.to_string())?;
    let result = operation(file);
    #[cfg(target_os = "ios")]
    if matches!(&path, FilePath::Url(u) if u.scheme() == "file") {
        let _ = app.fs().stop_accessing_security_scoped_resource(path);
    }
    result
}

/// One connection pool for requests to the person's own server and to the
/// metadata services, instead of a new client and TLS setup per command.
/// Redirects are never followed and each request sets its own timeout.
/// Requests to arbitrary public hosts keep their own address-pinned clients.
pub(crate) fn direct_client() -> CommandResult<reqwest::Client> {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client.clone());
    }
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| e.to_string())?;
    Ok(CLIENT.get_or_init(|| client).clone())
}

async fn work<T: Send + 'static>(
    task: impl FnOnce() -> CommandResult<T> + Send + 'static,
) -> CommandResult<T> {
    tauri::async_runtime::spawn_blocking(task)
        .await
        .map_err(|error| error.to_string())?
}

pub(crate) struct CatalogReads(umd_core::CatalogReaders);

#[derive(Default)]
struct LibraryStartup(tokio::sync::OnceCell<CommandResult<()>>);

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct HomeBootstrap {
    page: LibraryPage,
    recent: serde_json::Value,
    continuing: Vec<serde_json::Value>,
    lists: Vec<serde_json::Value>,
    server_address: String,
}

#[tauri::command]
async fn home_bootstrap(
    query: CatalogQuery,
    hide_adult: bool,
    preferred_providers: Vec<String>,
    profile_id: Uuid,
    reader: State<'_, CatalogReads>,
) -> CommandResult<HomeBootstrap> {
    let reader = reader.0.get();
    work(move || {
        let profile = reader.for_profile(profile_id).map_err(|e| e.to_string())?;
        let get = || -> umd_core::Result<HomeBootstrap> {
            Ok(HomeBootstrap {
                page: profile.display_page(&query, hide_adult, &preferred_providers)?,
                recent: reader.home_recent(hide_adult)?,
                continuing: profile.continue_items(hide_adult, 12)?,
                lists: profile.personal_lists()?,
                server_address: reader.setting("server_url")?.unwrap_or_default(),
            })
        };
        get().map_err(|e| e.to_string())
    }).await
}

#[tauri::command]
async fn library_summaries(ids: Vec<Uuid>, reader: State<'_, CatalogReads>) -> CommandResult<Vec<umd_core::CatalogItem>> {
    let store = reader.0.get();
    work(move || store.summaries(&ids).map_err(|e| e.to_string())).await
}

#[tauri::command]
async fn initialize_library(
    app: tauri::AppHandle,
    startup: State<'_, LibraryStartup>,
) -> CommandResult<()> {
    startup
        .0
        .get_or_init(|| work(move || open_library(&app)))
        .await
        .clone()
}

fn open_library(app: &tauri::AppHandle) -> CommandResult<()> {
    let directory = match std::env::var_os("UMD_RUST_DESKTOP_DATA_DIRECTORY") {
        Some(path) => path.into(),
        None => app.path().app_data_dir().map_err(|e| e.to_string())?,
    };
    std::fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
    let (store, db) = database::LocalDatabase::open(directory.clone())?;
    let files = private_files::PrivateFiles(directory.join("private-profiles"));
    remote::reuse_legacy_server(&store, &files)?;
    let reader = store.readers(if cfg!(target_os = "android") { 2 } else { 4 }).map_err(|e| e.to_string())?;
    let capibara = capibara::Capibara::new().map_err(|e| e.to_string())?;
    providers::setup_sources(&store)?;
    ad_filter::setup(app, &directory, &store).map_err(|e| e.to_string())?;
    let downloads = downloads::Downloads::new(directory.join("downloads"));
    downloads.fast_resume.store(
        store.setting("torrent-fast-resume").map_err(|e| e.to_string())?.as_deref() != Some("off"),
        std::sync::atomic::Ordering::Relaxed,
    );
    app.manage(files);
    app.manage(downloads);
    app.manage(capibara);
    app.manage(CatalogReads(reader));
    app.state::<artwork::Origin>().set(store.setting("server_url").ok().flatten().and_then(|url| server_base(&url).ok()));
    if let Ok(cache) = app.path().app_cache_dir() {
        app.state::<artwork::Origin>().set_cache(cache);
    }
    app.manage(store);
    app.manage(db);
    #[cfg(desktop)]
    updates::desktop::started();
    Ok(())
}

#[tauri::command]
async fn profiles(reader: State<'_, CatalogReads>) -> CommandResult<umd_core::Profiles> {
    let store = reader.0.get();
    work(move || store.profiles().map_err(|e| e.to_string())).await
}

#[tauri::command]
async fn legacy_preferences(
    profile_id: Uuid,
    reader: State<'_, CatalogReads>,
) -> CommandResult<Option<serde_json::Value>> {
    let store = reader.0.get();
    work(move || {
        store.for_profile(profile_id).map_err(|e| e.to_string())?;
        store
            .setting(&format!("legacy-prefs-{profile_id}"))
            .map_err(|e| e.to_string())?
            .map(|raw| serde_json::from_str(&raw).map_err(|e| e.to_string()))
            .transpose()
    })
    .await
}

#[tauri::command]
async fn resume_item(
    profile_id: Uuid,
    hide_adult: bool,
    reader: State<'_, CatalogReads>,
) -> CommandResult<Option<serde_json::Value>> {
    let store = reader.0.get();
    work(move || {
        store
            .for_profile(profile_id).map_err(|e| e.to_string())?
            .continue_reading_or_watching(hide_adult)
            .map_err(|e| e.to_string())
    })
    .await
}

#[tauri::command]
async fn continue_items(
    profile_id: Uuid,
    hide_adult: bool,
    limit: Option<usize>,
    reader: State<'_, CatalogReads>,
) -> CommandResult<Vec<serde_json::Value>> {
    let store = reader.0.get();
    let limit = limit.unwrap_or(12).clamp(1, 40);
    work(move || {
        store
            .for_profile(profile_id).map_err(|e| e.to_string())?
            .continue_items(hide_adult, limit)
            .map_err(|e| e.to_string())
    })
    .await
}

#[tauri::command]
async fn shelf_units(
    ids: Vec<Uuid>,
    profile_id: Uuid,
    reader: State<'_, CatalogReads>,
) -> CommandResult<std::collections::HashMap<String, serde_json::Value>> {
    let store = reader.0.get();
    work(move || store.for_profile(profile_id).and_then(|store| store.shelf_updates(&ids)).map_err(|e| e.to_string())).await
}
#[tauri::command]
async fn delete_unit(
    target: umd_core::ProgressTarget,
    store: State<'_, CatalogStore>,
) -> CommandResult<umd_core::CatalogItem> {
    let store = store.inner().clone();
    work(move || store.delete_unit(&target).map_err(|e| e.to_string())).await
}
#[tauri::command]
async fn filter_choices(reader: State<'_, CatalogReads>) -> CommandResult<serde_json::Value> {
    let store = reader.0.get();
    work(move || store.filter_choices().map_err(|e| e.to_string())).await
}
#[tauri::command]
async fn home_recent(reader: State<'_, CatalogReads>, hide_adult: Option<bool>) -> CommandResult<serde_json::Value> {
    let store = reader.0.get();
    work(move || store.home_recent(hide_adult.unwrap_or(false)).map_err(|e| e.to_string())).await
}
#[tauri::command]
async fn delete_catalog_item(id: Uuid, store: State<'_, CatalogStore>) -> CommandResult<bool> {
    let store = store.inner().clone();
    work(move || store.delete_item(id).map_err(|e| e.to_string())).await
}

#[tauri::command]
async fn library(
    query: CatalogQuery,
    hide_adult: Option<bool>,
    preferred_providers: Option<Vec<String>>,
    profile_id: uuid::Uuid,
    reader: State<'_, CatalogReads>,
) -> CommandResult<LibraryPage> {
    let store = reader.0.get();
    work(move || {
        store
            .for_profile(profile_id).map_err(|e| e.to_string())?
            .display_page(
                &query,
                hide_adult.unwrap_or(false),
                preferred_providers.as_deref().unwrap_or_default(),
            )
            .map_err(|error| error.to_string())
    })
    .await
}

#[tauri::command]
async fn favorite(
    id: Uuid,
    enabled: bool,
    profile_id: uuid::Uuid,
    store: State<'_, CatalogStore>,
) -> CommandResult<()> {
    let store = store.for_profile(profile_id).map_err(|e| e.to_string())?;
    work(move || {
        store
            .set_favorite(id, enabled)
            .map_err(|error| error.to_string())
    })
    .await
}

#[tauri::command]
async fn reader_mode(
    id: Uuid,
    mode: Option<String>,
    fallback: Option<String>,
    profile_id: uuid::Uuid,
    store: State<'_, CatalogStore>,
) -> CommandResult<String> {
    let store = store.for_profile(profile_id).map_err(|e| e.to_string())?;
    work(move || {
        store
            .reader_mode_with_default(id, mode.as_deref(), fallback.as_deref().unwrap_or("paged"))
            .map_err(|e| e.to_string())
    })
    .await
}

#[tauri::command]
async fn personal_lists(
    profile_id: uuid::Uuid,
    reader: State<'_, CatalogReads>,
) -> CommandResult<Vec<serde_json::Value>> {
    let store = reader.0.get();
    work(move || {
        store.for_profile(profile_id)
            .and_then(|store| store.personal_lists())
            .map_err(|e| e.to_string())
    }).await
}

#[tauri::command]
async fn edit_list(
    edit: umd_core::ListEdit,
    profile_id: uuid::Uuid,
    store: State<'_, CatalogStore>,
) -> CommandResult<()> {
    let store = store.for_profile(profile_id).map_err(|e| e.to_string())?;
    work(move || store.edit_list(edit).map_err(|e| e.to_string())).await
}

#[tauri::command]
async fn party_titles(
    media_type: String,
    name: String,
    store: State<'_, CatalogStore>,
) -> CommandResult<Vec<Uuid>> {
    let store = store.inner().clone();
    work(move || {
        store
            .party_titles(&media_type, &name)
            .map_err(|e| e.to_string())
    })
    .await
}

#[tauri::command]
async fn library_item(
    id: Uuid,
    reader: State<'_, CatalogReads>,
) -> CommandResult<umd_core::CatalogItem> {
    let store = reader.0.get();
    work(move || {
        store
            .item(id)
            .map_err(|e| e.to_string())?
            .and_then(|d| d.items.into_iter().next())
            .ok_or("El título ya no está en la biblioteca.".into())
    })
    .await
}

#[tauri::command]
async fn import_catalog(
    app: tauri::AppHandle,
    store: State<'_, CatalogStore>,
) -> CommandResult<Option<usize>> {
    let store = store.inner().clone();
    work(move || {
        let Some(file) = app
            .dialog()
            .file()
            .add_filter("UMD catalog", &["json"])
            .blocking_pick_file()
        else {
            return Ok(None);
        };
        let mut bytes = Vec::new();
        let mut opts = OpenOptions::new();
        opts.read(true);
        with_document(&app, file, opts, |f| {
            f.take(MAX_DOCUMENT_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
                .map_err(|error| error.to_string())
        })?;
        let document = CatalogDocument::parse(&bytes).map_err(|error| error.to_string())?;
        store
            .import(&document, false)
            .map(Some)
            .map_err(|error| error.to_string())
    })
    .await
}

#[tauri::command]
async fn export_catalog(
    app: tauri::AppHandle,
    store: State<'_, CatalogStore>,
) -> CommandResult<bool> {
    let store = store.inner().clone();
    work(move || {
        let Some(file) = app
            .dialog()
            .file()
            .add_filter("UMD catalog", &["json"])
            .set_file_name("umd-catalog.json")
            .blocking_save_file()
        else {
            return Ok(false);
        };
        let document = store.export().map_err(|error| error.to_string())?;
        let bytes = serde_json::to_vec_pretty(&document).map_err(|error| error.to_string())?;
        if bytes.len() > MAX_DOCUMENT_BYTES {
            return Err("Catalog exceeds the 32 MiB JSON transfer limit".into());
        }
        #[cfg(mobile)]
        {
            let mut opts = OpenOptions::new();
            opts.write(true).truncate(true);
            with_document(&app, file, opts, |mut f| {
                f.write_all(&bytes)
                    .and_then(|_| f.flush())
                    .map_err(|e| e.to_string())
            })?;
        }
        #[cfg(desktop)]
        {
            let path = file.into_path().map_err(|error| error.to_string())?;
            let parent = path.parent().ok_or("Export directory is unavailable")?;
            let mut temporary =
                tempfile::NamedTempFile::new_in(parent).map_err(|error| error.to_string())?;
            temporary
                .write_all(&bytes)
                .map_err(|error| error.to_string())?;
            temporary
                .as_file()
                .sync_all()
                .map_err(|error| error.to_string())?;
            temporary.persist(path).map_err(|error| error.to_string())?;
        }
        Ok(true)
    })
    .await
}

#[tauri::command]
async fn server_url(reader: State<'_, CatalogReads>) -> CommandResult<String> {
    let store = reader.0.get();
    work(move || {
        store
            .setting("server_url")
            .map(|value| value.unwrap_or_default())
            .map_err(|error| error.to_string())
    }).await
}

fn catalog_base(store: &CatalogStore) -> CommandResult<reqwest::Url> {
    let raw = store
        .setting("server_url")
        .map_err(|e| e.to_string())?
        .ok_or("Primero conectá un servidor.")?;
    server_base(&raw)
}

fn loopback_server(base: &reqwest::Url) -> bool {
    matches!(base.host_str(), Some("localhost" | "127.0.0.1" | "[::1]" | "::1"))
}

fn server_base(address: &str) -> CommandResult<reqwest::Url> {
    let address = address.trim();
    let invalid = || "Dirección de servidor inválida.".to_owned();
    if address.is_empty() || address.contains('\\') || address.chars().any(char::is_control) {
        return Err(invalid());
    }
    let implicit = !address.split_once("://")
        .is_some_and(|(prefix, _)| !prefix.contains(['/', '?', '#']));
    let authority = address.strip_prefix("//").unwrap_or(address);
    if implicit && (authority.starts_with('/') || authority.split(['/', '?', '#']).next().is_some_and(|host| host.ends_with(':'))) {
        return Err(invalid());
    }
    let mut base = if implicit {
        reqwest::Url::parse(&format!("https://{authority}"))
    } else {
        reqwest::Url::parse(address)
    }.map_err(|_| invalid())?;
    if !matches!(base.scheme(), "http" | "https")
        || base.host_str().is_none()
        || !base.username().is_empty()
        || base.password().is_some()
    {
        return Err(invalid());
    }
    if implicit && loopback_server(&base) {
        base = reqwest::Url::parse(&format!("http://{authority}")).map_err(|_| invalid())?;
    }
    base.set_query(None);
    base.set_fragment(None);
    let path = base.path().trim_end_matches('/');
    let path = path.strip_suffix("/api/v1").unwrap_or(path);
    base.set_path(&format!("{path}/"));
    Ok(base)
}

async fn catalog_response(
    base: &reqwest::Url,
    route: &str,
    params: &[(&str, &str)],
) -> CommandResult<reqwest::Response> {
    let mut url = base.join(route).map_err(|e| e.to_string())?;
    url.query_pairs_mut().extend_pairs(params.iter().copied());
    direct_client()?
        .get(url)
        .timeout(std::time::Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| e.to_string())
}

async fn catalog_document(
    response: reqwest::Response,
) -> CommandResult<(CatalogDocument, Option<String>)> {
    let response = response.error_for_status().map_err(|e| e.to_string())?;
    let next = response
        .headers()
        .get("x-umd-next-cursor")
        .and_then(|s| s.to_str().ok())
        .map(str::to_owned);
    let value = remote::json_response(response).await?;
    work(move || {
        let doc: CatalogDocument = serde_json::from_value(value).map_err(|e| e.to_string())?;
        doc.validate().map_err(|e| e.to_string())?;
        Ok((doc, next))
    }).await
}

#[tauri::command]
async fn search_remote_catalog(
    store: State<'_, CatalogStore>,
    query: String,
    cursor: Option<String>,
    media_type: Option<String>,
    subtype_group: Option<String>,
    hide_adult: Option<bool>,
) -> CommandResult<(Vec<umd_core::CatalogItem>, Option<String>)> {
    let query = CatalogQuery {
        q: query,
        cursor,
        media_type,
        filters: umd_core::CatalogFilters {
            subtype_group,
            ..Default::default()
        },
        ..Default::default()
    };
    let page = tokio::time::timeout(
        std::time::Duration::from_secs(6),
        online_page(&store, query, false, hide_adult.unwrap_or(false)),
    )
    .await
    .map_err(|_| "El servidor tardó demasiado en responder.")??;
    Ok((page.items, page.next))
}

fn checked_catalog_base(store: &CatalogStore, server: Option<&str>) -> CommandResult<reqwest::Url> {
    let base = catalog_base(store)?;
    if server.is_some_and(|expected| expected != base.as_str()) {
        return Err("Cambió el servidor. Volvé a buscar el título.".into());
    }
    Ok(base)
}

async fn fetch_remote_title(
    base: &reqwest::Url, id: Uuid, hide_adult: bool,
) -> CommandResult<Option<umd_core::CatalogItem>> {
    let response = catalog_response(base, &format!("api/v1/catalog/items/{id}"), &[]).await?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let (mut doc, _) = catalog_document(response).await?;
    if doc.items.len() != 1 || doc.items[0].sync_id != Some(id) {
        return Err("El servidor devolvió otro título.".into());
    }
    if hide_adult && doc.items[0].adult() {
        return Err("El filtro +18 ocultó esta ficha.".into());
    }
    if let Some(links) = doc.items[0].metadata.get_mut("onlineProviders").and_then(serde_json::Value::as_object_mut) {
        links.retain(|site, external| {
            (site == "capibaratraductor" || umd_providers::Site::parse(site).is_some())
                && external.as_str().is_some_and(umd_core::provider_reference)
        });
    }
    Ok(doc.items.pop())
}

async fn save_remote_title(
    store: CatalogStore, base: reqwest::Url, incoming: umd_core::CatalogItem, local_id: Option<Uuid>,
) -> CommandResult<umd_core::CatalogItem> {
    work(move || {
        let remote_id = incoming.id().map_err(|e| e.to_string())?;
        store.merge_remote_item_from(Some(base.as_str()), remote_id, incoming, local_id)
            .map(|(item, _)| item).map_err(|e| e.to_string())
    }).await
}

async fn find_previous_remote_title(
    store: &CatalogStore,
    base: &reqwest::Url,
    item: &umd_core::CatalogItem,
    local: Uuid,
    hide_adult: bool,
) -> CommandResult<Option<Uuid>> {
    let mut query = CatalogQuery {
        q: item.name.clone(),
        media_type: Some(item.media_type.clone()),
        ..Default::default()
    };
    let mut visited = std::collections::HashSet::new();
    let mut candidate = None;
    loop {
        let page = online_page_at(base, query.clone(), false, hide_adult).await?;
        let db = store.clone();
        let origin = base.to_string();
        let matches = work(move || {
            db.matching_catalog_summaries_for(Some(&origin), &page.items)
                .map_err(|e| e.to_string())
        }).await?;
        for (id, title) in matches {
            if title.sync_id != Some(local) {
                continue;
            }
            if candidate.is_some_and(|previous| previous != id) {
                return Err("Hay varias ediciones compatibles en el servidor.".into());
            }
            candidate = Some(id);
        }
        let Some(next) = page.next else { return Ok(candidate) };
        if !visited.insert(next.clone()) {
            return Err("El servidor repitió una página de resultados.".into());
        }
        query.cursor = Some(next);
    }
}

async fn refresh_server_title(
    store: &CatalogStore, item: &umd_core::CatalogItem, remote_id: Option<Uuid>,
    server: Option<&str>, hide_adult: bool,
) -> CommandResult<umd_core::CatalogItem> {
    let local = item.id().map_err(|e| e.to_string())?;
    let reader = store.clone();
    let expected_server = server.map(str::to_owned);
    let (base, bound) = work(move || {
        let base = checked_catalog_base(&reader, expected_server.as_deref())?;
        let bound = reader.remote_title_id(base.as_str(), local).map_err(|e| e.to_string())?;
        Ok((base, bound))
    }).await?;
    let known = bound.or(remote_id);
    let mut incoming = fetch_remote_title(&base, known.unwrap_or(local), hide_adult).await?;
    // Earlier releases kept the server ID only while the detail page was open.
    if incoming.is_none() && known.is_none() {
        let id = tokio::time::timeout(
            std::time::Duration::from_secs(20),
            find_previous_remote_title(store, &base, item, local, hide_adult),
        ).await.map_err(|_| "El servidor tardó demasiado en responder.")??;
        if let Some(id) = id {
            incoming = fetch_remote_title(&base, id, hide_adult).await?;
        }
    }
    let incoming = incoming.ok_or("El título no está en el catálogo del servidor.")?;
    save_remote_title(store.clone(), base, incoming, Some(local)).await
}

#[tauri::command]
async fn import_remote_item(
    store: State<'_, CatalogStore>,
    id: Uuid,
    hide_adult: Option<bool>,
    server: Option<String>,
) -> CommandResult<umd_core::CatalogItem> {
    let reader = store.inner().clone();
    let base = work(move || checked_catalog_base(&reader, server.as_deref())).await?;
    let incoming = fetch_remote_title(&base, id, hide_adult.unwrap_or(false)).await?
        .ok_or("El título no está en el catálogo del servidor.")?;
    save_remote_title(store.inner().clone(), base, incoming, None).await
}

#[tauri::command]
async fn catalog_torrent_sources(
    store: State<'_, CatalogStore>,
    id: Uuid,
    server_id: Option<Uuid>,
    server: String,
    season: Option<u16>,
    episode: Option<String>,
    hide_adult: bool,
    exclude_providers: Option<Vec<String>>,
) -> CommandResult<Vec<umd_core::torrent_sources::TorrentSource>> {
    use umd_core::torrent_sources::{canonical_hash, provider_id, TorrentSource, MAX_SOURCES, PROVIDER};
    let reader = store.inner().clone();
    let (base, remote_id) = work(move || {
        let base = checked_catalog_base(&reader, Some(&server))?;
        let bound = reader.remote_title_id(base.as_str(), id).map_err(|e| e.to_string())?;
        Ok((base, bound.or(server_id)))
    }).await?;
    let Some(remote_id) = remote_id else { return Ok(Vec::new()); };
    let season = season.map(|value| value.to_string());
    let mut params = vec![("hideAdult", if hide_adult { "true" } else { "false" })];
    params.extend(season.as_deref().map(|value| ("season", value)));
    params.extend(episode.as_deref().map(|value| ("episode", value)));
    let mut excluded = exclude_providers.unwrap_or_default();
    excluded.retain(|id| provider_id(id));
    excluded.sort_unstable();
    excluded.dedup();
    let exclude_query = excluded.join(",");
    if !exclude_query.is_empty() {
        params.push(("excludeProviders", &exclude_query));
    }
    let route = format!("api/v1/catalog/items/{remote_id}/torrent-sources");
    let values: Vec<TorrentSource> = torrent_catalog_json(&base, &route, &params).await?.unwrap_or_default();
    Ok(values.into_iter().take(MAX_SOURCES).filter_map(|mut source| {
        source.info_hash_v1 = canonical_hash(&source.info_hash_v1)?;
        if source.providers.is_empty() { source.providers.push(PROVIDER.into()); }
        source.providers.retain(|id| provider_id(id) && excluded.binary_search(id).is_err());
        (!source.providers.is_empty() && source.name.len() <= 256 && !source.name.chars().any(char::is_control)).then_some(source)
    }).collect())
}

#[tauri::command]
async fn catalog_torrent_providers(store: State<'_, CatalogStore>) -> CommandResult<Vec<umd_core::torrent_sources::TorrentProvider>> {
    use umd_core::torrent_sources::{provider_id, provider_name, TorrentProvider, TorrentSource, MAX_PROVIDERS, PROVIDER};
    let reader = store.inner().clone();
    let base = work(move || {
        reader.setting("server_url").map_err(|error| error.to_string())?
            .map(|address| server_base(&address)).transpose()
    }).await?;
    let Some(base) = base else { return Ok(Vec::new()); };
    let configured: Option<Vec<TorrentProvider>> = torrent_catalog_json(&base, "api/v1/catalog/torrent-providers", &[]).await?;
    let Some(providers) = configured else {
        let route = format!("api/v1/catalog/items/{}/torrent-sources", Uuid::nil());
        let legacy: Option<Vec<TorrentSource>> = torrent_catalog_json(&base, &route, &[]).await?;
        return Ok(legacy.map(|_| vec![TorrentProvider { id: PROVIDER.into(), name: "Torrents del servidor".into() }]).unwrap_or_default());
    };
    let mut seen = std::collections::HashSet::new();
    Ok(providers.into_iter().take(MAX_PROVIDERS).filter(|provider| {
        provider_id(&provider.id) && provider_name(&provider.name) && seen.insert(provider.id.clone())
    }).collect())
}

async fn torrent_catalog_json<T: serde::de::DeserializeOwned>(
    base: &reqwest::Url, route: &str, params: &[(&str, &str)],
) -> CommandResult<Option<T>> {
    let response = catalog_response(base, route, params).await?;
    if response.status() == reqwest::StatusCode::NOT_FOUND { return Ok(None); }
    let mut response = response.error_for_status().map_err(|e| e.to_string())?;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
        if chunk.len() > (64 << 10) - body.len() { return Err("La lista de torrents supera el límite permitido.".into()); }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map(Some).map_err(|_| "El servidor devolvió datos BitTorrent inválidos.".into())
}

async fn check_catalog_address(address: &str) -> CommandResult<reqwest::Url> {
    let base = server_base(address)?;
    let response = catalog_response(
        &base,
        "api/v1/catalog/search",
        &[("browse", "true"), ("summary", "true"), ("limit", "1")],
    )
    .await?;
    catalog_document(response).await?;
    Ok(base)
}

#[tauri::command]
async fn connect_server(
    app: tauri::AppHandle,
    store: State<'_, CatalogStore>,
    remote: State<'_, remote::RemoteState>,
    base_url: String,
) -> CommandResult<String> {
    let base = check_catalog_address(&base_url).await?;
    remote.configure_server(&app, &store, &base).await?;
    Ok(base.into())
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct OnlinePage {
    items: Vec<umd_core::CatalogItem>,
    local_matches: std::collections::BTreeMap<Uuid, umd_core::CatalogItem>,
    next: Option<String>,
    recent: bool,
}

async fn online_page(
    store: &CatalogStore,
    query: CatalogQuery,
    recent: bool,
    hide_adult: bool,
) -> CommandResult<OnlinePage> {
    let reader = store.clone();
    let base = work(move || catalog_base(&reader)).await?;
    online_page_at(&base, query, recent, hide_adult).await
}

async fn online_page_at(
    base: &reqwest::Url,
    query: CatalogQuery,
    recent: bool,
    hide_adult: bool,
) -> CommandResult<OnlinePage> {
    let result = if recent {
        let params = [("hideAdult", "true")];
        let mut response = catalog_response(base, "api/v1/catalog/recent", if hide_adult { &params } else { &[] }).await?;
        if hide_adult && response.status() == reqwest::StatusCode::BAD_REQUEST {
            response = catalog_response(base, "api/v1/catalog/recent", &[]).await?;
        }
        if matches!(
            response.status(),
            reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::METHOD_NOT_ALLOWED
        ) {
            None
        } else {
            Some(catalog_document(response).await?)
        }
    } else {
        None
    };
    let ordered = result.is_some();
    let (doc, next) = if let Some(page) = result {
        page
    } else {
        let f = &query.filters;
        let year = f.year.map(|n| n.to_string());
        let mut params = vec![
            ("browse", "true"),
            ("summary", "true"),
            ("limit", if recent { "12" } else { "24" }),
        ];
        if hide_adult {
            params.push(("hideAdult", "true"));
        }
        for (key, value) in [
            ("q", Some(query.q.as_str())),
            ("cursor", query.cursor.as_deref()),
            ("mediaType", query.media_type.as_deref()),
            ("genre", f.genre.as_deref()),
            ("year", year.as_deref()),
            ("category", f.category.as_deref()),
            ("status", f.status.as_deref()),
            (
                "provider",
                f.source_provider.as_deref().or(f.provider.as_deref()),
            ),
            ("subtypeGroup", f.subtype_group.as_deref()),
        ] {
            if let Some(v) = value.filter(|v| !v.is_empty()) {
                params.push((key, v));
            }
        }
        let mut response = catalog_response(base, "api/v1/catalog/search", &params).await?;
        if hide_adult && response.status() == reqwest::StatusCode::BAD_REQUEST {
            params.retain(|(name, _)| *name != "hideAdult");
            response = catalog_response(base, "api/v1/catalog/search", &params).await?;
        }
        if response.status() == reqwest::StatusCode::BAD_REQUEST
            && f.subtype_group.as_deref()
                .is_some_and(|g| matches!(g, "manga" | "prose" | "comic"))
        {
            // Older .NET servers accept the book media type and only know the video groups.
            params.retain(|(name, _)| *name != "subtypeGroup");
            if query.media_type.is_none() {
                params.push(("mediaType", "book"));
            }
            response = catalog_response(base, "api/v1/catalog/search", &params).await?;
        }
        catalog_document(response).await?
    };
    Ok(OnlinePage {
        items: doc
            .items
            .into_iter()
            .filter(|i| i.sync_id.is_some() && !i.deleted && !(hide_adult && i.adult()))
            .filter(|item| {
                query.filters.subtype_group.as_deref()
                    .is_none_or(|group| item.matches_subtype_group(group))
            })
            .filter(|item| {
                // The server's provider filter also matches distribution credits.
                query.filters.source_provider.as_deref()
                    .is_none_or(|provider| item.matches_source_provider(provider))
            })
            .collect(),
        local_matches: Default::default(),
        next: if recent {
            None
        } else {
            next.filter(|c| !c.is_empty() && Some(c) != query.cursor.as_ref())
        },
        recent: ordered,
    })
}

#[tauri::command]
async fn browse_online_catalog(
    reader: State<'_, CatalogReads>,
    query: CatalogQuery,
    recent: bool,
    hide_adult: bool,
) -> CommandResult<OnlinePage> {
    let store = reader.0.get();
    let settings = store.clone();
    let base = work(move || catalog_base(&settings)).await?;
    let mut page = tokio::time::timeout(
        std::time::Duration::from_secs(6),
        online_page_at(&base, query, recent, hide_adult),
    )
    .await
    .map_err(|_| "El servidor tardó demasiado en responder.")??;
    work(move || {
        page.local_matches = store
            .matching_catalog_summaries_for(Some(base.as_str()), &page.items)
            .map_err(|e| e.to_string())?;
        Ok(page)
    })
    .await
}

#[tauri::command]
async fn catalog_favorites(
    reader: State<'_, CatalogReads>,
    profile_id: Uuid,
    hide_adult: bool,
) -> CommandResult<Vec<Uuid>> {
    let store = reader.0.get().for_profile(profile_id).map_err(|e| e.to_string())?;
    work(move || store.favorite_ids(hide_adult).map_err(|e| e.to_string())).await
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    #[cfg(desktop)]
    if let Some(code) = updates::desktop::run_helper() {
        std::process::exit(code);
    }
    let builder = tauri::Builder::default();
    #[cfg(any(windows, target_os = "linux"))]
    let builder = if std::env::var_os("UMD_RUST_DESKTOP_DATA_DIRECTORY").is_none() {
        builder.plugin(tauri_plugin_single_instance::init(|app, _, _| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.show();
                let _ = window.set_focus();
            }
        }))
    } else {
        builder
    };
    builder
        .plugin(tauri_plugin_deep_link::init())
        .register_asynchronous_uri_scheme_protocol("umdstream", torrent_stream::protocol)
        .manage(torrent_stream::Streams::default())
        .manage(artwork::Origin::default())
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .manage(LibraryStartup::default())
        .setup(|app| {
            downloads::setup_magnets(app)?;
            app.manage(media::MediaState::default());
            #[cfg(target_os = "android")]
            app.manage(reader_tiles::TileBook::default());
            app.manage(remote::RemoteState::default());
            #[cfg(any(windows, target_os = "linux", target_os = "android"))]
            app.manage(updates::Updates::default());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            initialize_library,
            #[cfg(target_os = "android")]
            reader_tiles::prepare_reader_tiles,
            #[cfg(target_os = "android")]
            reader_tiles::release_reader_tiles,
            home_bootstrap,
            library_summaries,
            library,
            profiles,
            legacy_preferences,
            remote::edit_profile,
            remote::account_current,
            remote::account_sync,
            remote::account_set_automatic,
            remote::friends::friend_action,
            remote::party::party_action,
            remote::party::party_connect,
            remote::party::party_send,
            remote::device_playback::device_playback_connect,
            remote::device_playback::device_playback_send,
            remote::device_playback::device_playback_disconnect,
            party_titles,
            remote::shared_lists::published_lists,
            remote::shared_lists::publish_list,
            remote::shared_lists::revoke_list,
            remote::shared_lists::open_shared_list,
            remote::shared_lists::save_shared_list,
            favorite,
            personal_lists,
            reader_mode,
            edit_list,
            library_item,
            resume_item,
            continue_items,
            delete_catalog_item,
            delete_unit,
            filter_choices,
            home_recent,
            shelf_units,
            downloads::add_download,
            downloads::inspect_catalog_torrent,
            downloads::list_downloads,
            downloads::pause_download,
            downloads::delete_download,
            downloads::download_files,
            torrent_manifest::import_download_manifest,
            downloads::catalog_download_files,
            downloads::choose_download_files,
            torrent_stream::stream_download,
            downloads::torrent_options,
            downloads::next_magnet,
            torrent_stream::close_book,
            downloads::register_magnets,
            downloads::open_download,
            import_catalog,
            export_catalog,
            database::database_copy,
            database::library_notice,
            metadata::metadata_preferences,
            metadata::metadata_search,
            metadata::metadata_apply,
            server_url,
            search_remote_catalog,
            import_remote_item,
            catalog_torrent_sources,
            catalog_torrent_providers,
            #[cfg(any(windows, target_os = "linux", target_os = "android"))]
            updates::check_update,
            #[cfg(any(windows, target_os = "linux", target_os = "android"))]
            updates::install_update,
            #[cfg(desktop)]
            updates::restart_update,
            connect_server,
            browse_online_catalog,
            catalog_favorites,
            native_player::native_playback,
            streams::resolve_video,
            streams::live_variants,
            hls_proxy::web_stream_relay,
            hls_proxy::close_stream_relay,
            streams::live_channels,
            providers::provider_locations,
            providers::json_provider_search,
            providers::json_provider_add,
            providers::provider_search,
            providers::filtered_provider_page,
            providers::provider_updates,
            providers::refresh_saved_editions,
            providers::import_daily_updates,
            providers::refresh_item,
            providers::provider_interactive,
            chapter_lookup::find_unit_sources,
            chapter_lookup::select_unit_source,
            providers::provider_add,
            providers::provider_unit,
            providers::open_provider_player,
            ad_filter::player_ad_filter,
            ad_filter::filter_status,
            ad_filter::open_filtered_player,
            ad_filter::playback::provider_playback,
            ad_filter::playback::provider_layout,
            ad_filter::playback::provider_public_stream,
            capibara::capibara_search,
            capibara::capibara_updates,
            capibara::capibara_add,
            capibara::capibara_linked,
            capibara::capibara_pages,
            open_media,
            media::open_catalog_book,
            get_progress,
            media::item_progress,
            media::save_progress_batch,
            save_progress,
            account_login,
            account_logout,
            account_backup_info,
            account_upload,
            account_restore
        ])
        .build(tauri::generate_context!())
        .expect("Unable to start Universal Media Distribution")
        .run(|_app, _event| {
            #[cfg(windows)]
            if matches!(_event, tauri::RunEvent::Exit) {
                unsafe extern "C" {
                    fn umd_audio_shutdown();
                }
                unsafe {
                    umd_audio_shutdown();
                }
            }
        });
}

#[cfg(test)]
mod online_catalog_tests {
    use super::*;
    use axum::{extract::Query, routing::get, Json, Router};
    use std::{
        collections::HashMap,
        sync::{Arc, Mutex},
    };
    #[tokio::test]
    async fn old_favorite_recovers_server_id_once_and_refreshes_after_restart() {
        use axum::response::IntoResponse;
        let local = Uuid::from_u128(1);
        let remote = Uuid::from_u128(2);
        let title = |id| serde_json::json!({
            "syncId":id,"name":"Dune","mediaType":"movie","subtype":"movie","releaseYear":1984,
        });
        let doc = CatalogDocument::new(vec![serde_json::from_value(title(remote)).unwrap()]);
        let searches = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = searches.clone();
        let ambiguous = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let same_year = ambiguous.clone();
        let summary = doc.clone();
        let router = Router::new()
            .route("/api/v1/catalog/search", get(move |Query(params): Query<HashMap<String, String>>| {
                calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                assert_eq!(params["q"], "Dune");
                let response = if params.contains_key("cursor") {
                    assert_eq!(params["cursor"], "second");
                    Json(summary.clone()).into_response()
                } else {
                    let mut remake = summary.clone();
                    remake.items[0].sync_id = Some(Uuid::from_u128(3));
                    if !same_year.load(std::sync::atomic::Ordering::Relaxed) {
                        remake.items[0].metadata.insert("releaseYear".into(), 2021.into());
                    }
                    ([("x-umd-next-cursor", "second")], Json(remake)).into_response()
                };
                std::future::ready(response)
            }))
            .route(&format!("/api/v1/catalog/items/{remote}"), get(move || std::future::ready(Json(doc.clone()))));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("library.db");
        let store = CatalogStore::open(&path).unwrap();
        let item: umd_core::CatalogItem = serde_json::from_value(title(local)).unwrap();
        store.import(&CatalogDocument::new(vec![item.clone()]), false).unwrap();
        store.set_setting("server_url", &base).unwrap();
        assert!(refresh_server_title(&store, &item, None, None, true).await.is_err());
        assert_eq!(store.remote_title_id(&base, local).unwrap(), None);
        ambiguous.store(false, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(refresh_server_title(&store, &item, None, None, true).await.unwrap().sync_id, Some(local));
        drop(store);
        let restored = CatalogStore::open(&path).unwrap();
        assert_eq!(refresh_server_title(&restored, &item, None, None, true).await.unwrap().sync_id, Some(local));
        assert_eq!(searches.load(std::sync::atomic::Ordering::Relaxed), 4);
        task.abort();
    }
    #[tokio::test]
    async fn connecting_and_browsing_leave_the_catalog_local() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let observed = calls.clone();
        let app=Router::new().route("/api/v1/catalog/search",get(move |Query(q): Query<HashMap<String,String>>| {
            let calls=observed.clone();
            async move {
                calls.lock().unwrap().push(q);
                ([("x-umd-next-cursor","next-page")],Json(serde_json::json!({"format":"universal-media-distribution.catalog","version":1,"items":[{"syncId":"00000000-0000-0000-0000-000000000001","name":"Demo","subtype":"movie","mediaType":"movie"}]})))
            }
        }));
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = socket.local_addr().unwrap();
        let base = format!("http://{host}/");
        let server = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
        let store = CatalogStore::in_memory().unwrap();
        let verified = check_catalog_address(&format!("{host}/api/v1")).await.unwrap();
        assert_eq!(verified.as_str(), base);
        store.set_setting("server_url", verified.as_str()).unwrap();
        assert_eq!(calls.lock().unwrap().len(), 1);
        assert_eq!(calls.lock().unwrap()[0]["limit"], "1");
        let fallback = online_page(&store, Default::default(), true, false)
            .await
            .unwrap();
        assert!(!fallback.recent && fallback.next.is_none());
        let query = CatalogQuery {
            q: "Demo".into(),
            media_type: Some("movie".into()),
            ..Default::default()
        };
        let page = online_page(&store, query, false, false).await.unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.next.as_deref(), Some("next-page"));
        assert_eq!(calls.lock().unwrap().len(), 3);
        assert_eq!(calls.lock().unwrap()[2]["q"], "Demo");
        assert_eq!(store.page(&Default::default()).unwrap().total, 0);
        assert!(check_catalog_address(&format!("{base}missing/")).await.is_err());
        assert_eq!(
            store.setting("server_url").unwrap().as_deref(),
            Some(base.as_str())
        );
        server.abort();
    }

    #[tokio::test]
    async fn older_server_book_search_preserves_subtype_provider_and_pagination() {
        use axum::{http::StatusCode, response::IntoResponse};
        let app = Router::new().route(
            "/api/v1/catalog/search",
            get(|Query(query): Query<HashMap<String, String>>| async move {
                if query.contains_key("subtypeGroup") {
                    return StatusCode::BAD_REQUEST.into_response();
                }
                assert_eq!(query["mediaType"], "book");
                assert_eq!(query["provider"], "zonatmo");
                assert_eq!(query["cursor"], "previous");
                let document = serde_json::json!({
                    "format": "universal-media-distribution.catalog", "version":1,
                    "items": [
                        {"syncId":Uuid::from_u128(11),"name":"Obra","subtype":"manga","mediaType":"book", "onlineProviders":{"zonatmo":"manga"}},
                        {"syncId":Uuid::from_u128(12),"name":"Obra","subtype":"novel","mediaType":"book", "onlineProviders":{"zonatmo":"novela"}},
                        {"syncId":Uuid::from_u128(13),"name":"Otra","subtype":"manga","mediaType":"book"}
                    ]
                });
                ([("x-umd-next-cursor", "next")], Json(document)).into_response()
            }),
        );
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let store = CatalogStore::in_memory().unwrap();
        store
            .set_setting("server_url", &format!("http://{}/", socket.local_addr().unwrap()))
            .unwrap();
        let server = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
        let query = CatalogQuery {
            cursor: Some("previous".into()),
            filters: umd_core::CatalogFilters {
                subtype_group: Some("manga".into()),
                source_provider: Some("zonatmo".into()),
                ..Default::default()
            },
            ..Default::default()
        };
        let page = online_page(&store, query, false, false).await.unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].sync_id, Some(Uuid::from_u128(11)));
        assert_eq!(page.next.as_deref(), Some("next"));
        server.abort();
    }
}
