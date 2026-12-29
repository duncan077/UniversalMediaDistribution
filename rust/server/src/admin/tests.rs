use super::*;
use crate::{AccountStore, ReleaseStore};
use axum::{
    body::{to_bytes, Body},
    http::Request,
    Router,
};
use std::{net::SocketAddr, sync::Arc};
use tempfile::TempDir;
use tower::ServiceExt;
use umd_core::{CatalogDocument, CatalogStore};
const TOKEN: &str = "administrative-test-token-32-bytes";
const EXTERNAL: &str = "umd-json-api";

#[tokio::test]
async fn admin_omits_the_generic_torrent_feed_when_it_has_no_url() {
    use umd_core::torrent_sources::PROVIDER;
    let dir = tempfile::tempdir().unwrap();
    let mut state = setup(&dir, "127.0.0.1:12345".parse().unwrap(), EXTERNAL);
    let mut config = state.admin.0.config.clone();
    config.bases.remove(PROVIDER);
    state.admin = Admin::configured(dir.path(), config).unwrap();
    let (status, diagnostics) = request(&crate::router(state), "", true, "GET", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    let providers = diagnostics["providers"].as_array().unwrap();
    assert!(providers.iter().any(|entry| entry["id"] == EXTERNAL));
    assert!(!providers.iter().any(|entry| entry["id"] == PROVIDER));
}

#[tokio::test]
async fn torrent_feeds_resume_filter_and_deduplicate_the_requested_episode() {
    use std::sync::Mutex;
    use umd_core::torrent_sources::PROVIDER;
    let requests = Arc::new(Mutex::new(Vec::new()));
    let observed = requests.clone();
    let named_requests = Arc::new(Mutex::new(Vec::new()));
    let named_observed = named_requests.clone();
    let named = "torrent-feed-archivo";
    let disabled = "torrent-feed-disabled";
    let series = uuid::Uuid::from_u128(1001);
    let movie = uuid::Uuid::from_u128(1002);
    let remake = uuid::Uuid::from_u128(1003);
    let pack = "0123456789abcdef0123456789abcdef01234567";
    let old_movie = "abcdef0123456789abcdef0123456789abcdef01";
    let named_only = "b123456789abcdef0123456789abcdef01234567";
    let addr = fixture(Router::new().route("/", get(move |Query(query): Query<std::collections::HashMap<String, String>>| {
        let observed = observed.clone();
        async move {
            let cursor = query.get("cursor").cloned();
            observed.lock().unwrap().push(cursor.clone());
            Json(match cursor.as_deref() {
                None => json!({"cursor":"one", "hasMore":true, "items":[
                    {"target":{"catalogId":series,"season":1,"episode":"1"},"magnetUri":format!("magnet:?xt=urn:btih:{pack}&tr=https%3A%2F%2Fexample.invalid%2Fsecret"),"fileIndex":3,"name":"Episodio uno"},
                    {"target":{"catalogId":series,"season":1,"episode":"1"},"magnetUri":format!("magnet:?xt=urn:btih:{pack}"),"fileIndex":3,"name":"Episodio uno"},
                    {"target":{"catalogId":series,"season":1,"episode":"1"},"magnetUri":format!("magnet:?xt=urn:btih:{pack}&x.umd.private=1"),"fileIndex":9}
                ]}),
                Some("one") => json!({"cursor":"two", "items":[
                    {"target":{"catalogId":series,"season":2,"episode":"1"},"magnetUri":format!("magnet:?xt=urn:btih:{pack}"),"fileIndex":7},
                    {"target":{"title":"Demo","subtype":"movie","releaseYear":2000},"magnetUri":format!("magnet:?xt=urn:btih:{old_movie}"),"fileIndex":0}
                ]}),
                _ => json!({"items":[]}),
            })
        }
    })).route("/archive", get(move |Query(query): Query<std::collections::HashMap<String, String>>| {
        let observed = named_observed.clone();
        async move {
            let cursor = query.get("cursor").cloned();
            observed.lock().unwrap().push(cursor.clone());
            Json(match cursor.as_deref() {
                None => json!({"cursor":"archive-1", "items":[
                    {"target":{"catalogId":series,"season":1,"episode":"1"},"magnetUri":format!("magnet:?xt=urn:btih:{pack}"),"name":"Archivo", "seeders":12},
                    {"target":{"catalogId":series,"season":1,"episode":"1"},"magnetUri":format!("magnet:?xt=urn:btih:{named_only}"),"fileIndex":0}
                ]}),
                Some("archive-1") => json!({"cursor":"archive-2", "items":[
                    {"target":{"catalogId":series,"season":2,"episode":"1"},"magnetUri":format!("magnet:?xt=urn:btih:{pack}"),"fileIndex":8}
                ]}),
                _ => json!({"items":[]}),
            })
        }
    }))).await;
    let dir = tempfile::tempdir().unwrap();
    let mut state = setup(&dir, addr, PROVIDER);
    let mut config = state.admin.0.config.clone();
    config.bases.insert(PROVIDER.into(), format!("http://{addr}/").parse().unwrap());
    let named_config = json!([
        {"id":named,"name":"Archivo","url":format!("http://{addr}/archive")},
        {"id":disabled,"name":"Deshabilitado","url":format!("http://{addr}/disabled")}
    ]);
    for (feed, url) in torrent_feed::parse_feeds(&named_config.to_string()).unwrap() {
        config.bases.insert(feed.id.clone(), url);
        config.torrent_providers.insert(feed.id, feed.name);
    }
    config.disabled.push(disabled.into());
    state.admin = Admin::configured(dir.path(), config).unwrap();
    let document = CatalogDocument::parse(&serde_json::to_vec(&json!({
        "format":"universal-media-distribution.catalog", "version":1, "items":[
            {"syncId":series,"name":"Temporadas","mediaType":"movie","subtype":"series","seasons":[
                {"number":1,"units":[{"kind":"episode","displayNumber":"1"}]},
                {"number":2,"units":[{"kind":"episode","displayNumber":"1"}]}]},
            {"syncId":movie,"name":"Demo","mediaType":"movie","subtype":"movie","releaseYear":2000},
            {"syncId":remake,"name":"Demo","mediaType":"movie","subtype":"movie","releaseYear":2020}
        ]
    })).unwrap()).unwrap();
    state.catalog.import(&document, false).unwrap();
    let app = crate::router(state.clone());
    for _ in 0..3 {
        assert_eq!(request(&app, "/crawl", true, "POST", json!({"providerId":PROVIDER})).await.0, 202);
        state.admin.finish_manual().await.unwrap();
    }
    assert_eq!(*requests.lock().unwrap(), [None, Some("one".into()), Some("two".into())]);
    let get = |path: String| {
        let app = app.clone();
        async move {
            let response = app.oneshot(Request::builder().uri(path).body(Body::empty()).unwrap()).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            serde_json::from_slice::<Value>(&to_bytes(response.into_body(), 100_000).await.unwrap()).unwrap()
        }
    };
    let season_one = get(format!("/api/v1/catalog/items/{series}/torrent-sources?season=1&episode=1")).await;
    assert_eq!(season_one, json!([{"infoHashV1":pack,"fileIndex":3,"name":"Episodio uno","seeders":null,"providers":[PROVIDER]}]));
    let season_two = get(format!("/api/v1/catalog/items/{series}/torrent-sources?season=2&episode=1")).await;
    assert_eq!(season_two[0]["fileIndex"], 7);
    assert_eq!(get(format!("/api/v1/catalog/items/{series}/torrent-sources?episode=1")).await, json!([]));
    assert_eq!(get(format!("/api/v1/catalog/items/{movie}/torrent-sources")).await[0]["infoHashV1"], old_movie);
    assert_eq!(get(format!("/api/v1/catalog/items/{remake}/torrent-sources")).await, json!([]));
    assert!(!get(format!("/api/v1/catalog/items/{series}")).await.to_string().contains(pack));
    let providers = get("/api/v1/catalog/torrent-providers".into()).await;
    assert_eq!(providers, json!([{"id":PROVIDER,"name":"Feed BitTorrent"},{"id":named,"name":"Archivo"}]));
    let (_, diagnostics) = request(&app, "", true, "GET", Value::Null).await;
    assert!(diagnostics["providers"].as_array().unwrap().iter().any(|provider| provider["id"] == named));
    assert_eq!(request(&app, "/crawl", true, "POST", json!({"providerId":disabled})).await.0, 400);
    for _ in 0..2 {
        assert_eq!(request(&app, "/crawl", true, "POST", json!({"providerId":named})).await.0, 202);
        state.admin.finish_manual().await.unwrap();
    }
    assert_eq!(*named_requests.lock().unwrap(), [None, Some("archive-1".into())]);
    let route = format!("/api/v1/catalog/items/{series}/torrent-sources");
    let both = get(format!("{route}?season=1&episode=1")).await;
    assert_eq!(both.as_array().unwrap().len(), 2);
    assert_eq!(both[0], json!({"infoHashV1":pack,"fileIndex":3,"name":"Archivo","seeders":12,"providers":[PROVIDER,named]}));
    assert_eq!(both[1]["infoHashV1"], named_only);
    assert_eq!(get(format!("{route}?season=1&episode=1&excludeProviders={named}")).await, season_one);
    assert_eq!(get(format!("{route}?season=1&episode=1&excludeProviders={PROVIDER}")).await[0]["providers"], json!([named]));
    assert_eq!(get(format!("{route}?season=1&episode=1&excludeProviders={PROVIDER}%2C{named}")).await, json!([]));
    assert!(get(format!("{route}?season=2&episode=1")).await[0]["fileIndex"].is_null());
}

async fn fixture(router: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    address
}
fn setup(dir: &TempDir, addr: SocketAddr, id: &str) -> ServerState {
    let mut cfg = source::Config::read().unwrap();
    cfg.disabled = PROVIDERS
        .iter()
        .filter(|(p, _)| *p != id)
        .map(|(p, _)| p.to_string())
        .collect();
    cfg.bases.insert(
        id.into(),
        format!("http://fixture.example:{}/", addr.port())
            .parse()
            .unwrap(),
    );
    cfg.fixture_address = Some(addr);
    cfg.pages = 1;
    ServerState {
        catalog: CatalogStore::open(dir.path().join("catalog.db")).unwrap(),
        admin: Admin::configured(dir.path(), cfg).unwrap(),
        accounts: AccountStore::in_memory().unwrap(),
        releases: ReleaseStore::new(dir.path(), 1024),
        admin_token: Some(TOKEN.into()),
        allow_registration: false,
    }
}
async fn request(
    app: &Router,
    path: &str,
    token: bool,
    method: &str,
    body: Value,
) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .uri(format!("/api/v1/admin/diagnostics{path}"))
        .method(method)
        .header("content-type", "application/json");
    if token {
        req = req.header("authorization", format!("Bearer {TOKEN}"))
    }
    let res = app
        .clone()
        .oneshot(req.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = res.status();
    assert_eq!(res.headers()["cache-control"], "no-store");
    (
        status,
        serde_json::from_slice(&to_bytes(res.into_body(), 4_000_000).await.unwrap()).unwrap(),
    )
}
#[tokio::test]
async fn panel_restarts_explicit_walks_from_page_one_and_preserves_manual_sources() {
    let items=(1..=501).map(|n|serde_json::from_value(json!({"syncId":uuid::Uuid::from_u128(n),"mediaType":"movie","subtype":"movie","name":format!("Título {n}"),"description":"Ficha nueva","thumbnailRef":"no-importar","units":[{"kind":"episode","displayNumber":"1","sources":[{"uri":"proveedor"}]}]})).unwrap()).collect();
    let doc = Arc::new(CatalogDocument::new(items));
    let addr = fixture(Router::new().route(
        "/current",
        get(move || {
            let doc = doc.clone();
            async move {
                tokio::time::sleep(std::time::Duration::from_millis(80)).await;
                Json((*doc).clone())
            }
        }),
    ))
    .await;
    let dir = tempfile::tempdir().unwrap();
    let state = setup(&dir, addr, EXTERNAL);
    let manual=serde_json::from_value(json!({"syncId":uuid::Uuid::from_u128(1),"mediaType":"movie","subtype":"movie","name":"Título 1","sources":[{"uri":"manual"}],"units":[{"kind":"episode","displayNumber":"1","sources":[{"uri":"manual-episodio"}]}]})).unwrap();
    state
        .catalog
        .import(&CatalogDocument::new(vec![manual]), false)
        .unwrap();
    let app = crate::router(state.clone());
    let page = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/admin")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(page.status(), 200);
    assert!(page.headers().contains_key("content-security-policy"));
    assert_eq!(request(&app, "", false, "GET", Value::Null).await.0, 401);
    assert_eq!(
        request(
            &app,
            "/provider-interval",
            true,
            "PUT",
            json!({"providerId":EXTERNAL,"intervalSeconds":0})
        )
        .await
        .0,
        400
    );
    assert_eq!(
        request(
            &app,
            "/provider-interval",
            true,
            "PUT",
            json!({"providerId":EXTERNAL,"intervalSeconds":7})
        )
        .await
        .0,
        200
    );
    let (status, reply) =
        request(&app, "/crawl", true, "POST", json!({"providerId":EXTERNAL})).await;
    assert_eq!(status, 202);
    assert!(reply["runId"].is_string());
    assert_eq!(
        request(&app, "/crawl", true, "POST", json!({})).await.0,
        409
    );
    let until = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let done = state
            .admin
            .db()
            .unwrap()
            .query_row(
                "SELECT finished IS NOT NULL FROM runs WHERE id=?",
                [reply["runId"].as_str().unwrap()],
                |r| r.get::<_, bool>(0),
            )
            .unwrap();
        if done {
            break;
        }
        assert!(tokio::time::Instant::now() < until);
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(state.catalog.crawl_summary().unwrap().0, 500);
    drop(app);
    drop(state);
    let restart = setup(&dir, addr, EXTERNAL);
    let app = crate::router(restart.clone());
    assert_eq!(
        request(&app, "/crawl", true, "POST", json!({"providerId":EXTERNAL,"pages":2}))
            .await
            .0,
        202
    );
    restart.admin.finish_manual().await.unwrap();
    let summary = restart.catalog.crawl_summary().unwrap();
    assert_eq!(summary.0, 501);
    let item = serde_json::to_value(
        restart
            .catalog
            .item(uuid::Uuid::from_u128(1))
            .unwrap()
            .unwrap()
            .items
            .remove(0),
    )
    .unwrap();
    assert_eq!(item["description"], "Ficha nueva");
    assert!(item["thumbnailRef"].is_null());
    assert_eq!(item["sources"], json!([{"uri":"manual"}]));
    assert_eq!(
        item["units"][0]["sources"],
        json!([{"uri":"manual-episodio"}])
    );
    assert_eq!(
        request(&app, "/crawl", true, "POST", json!({"providerId":EXTERNAL,"pages":2}))
            .await
            .0,
        202
    );
    restart.admin.finish_manual().await.unwrap();
    assert_eq!(restart.catalog.crawl_summary().unwrap(), summary);
    let (status, data) = request(&app, "", true, "GET", Value::Null).await;
    assert_eq!(status, 200);
    assert_eq!(data["catalog"]["titles"], 501);
    assert_eq!(data["crawlerRunning"], false);
    let provider = data["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == EXTERNAL)
        .unwrap();
    assert_eq!(provider["intervalSeconds"], 7);
    assert_eq!(provider["loaded"], 501);
    assert_eq!(provider["backfillComplete"], true);
    let (_, first) = request(&app, "/logs?limit=1", true, "GET", Value::Null).await;
    let cursor = first["before"].as_i64().unwrap();
    let (_, second) = request(
        &app,
        &format!("/logs?limit=1&before={cursor}"),
        true,
        "GET",
        Value::Null,
    )
    .await;
    assert!(second["items"][0]["id"].as_i64().unwrap() < cursor);
}
#[tokio::test]
async fn crawl_defaults_to_fresh_titles_and_limits_explicit_pages_per_run() {
    use std::{collections::HashMap, sync::{Arc, Mutex}};
    const FRAMEX: &str = "framextv";
    let calls = Arc::new(Mutex::new(Vec::new()));
    let home = calls.clone();
    let discover = calls.clone();
    let details = calls.clone();
    let addr = fixture(Router::new()
        .route("/api/home", get(move || {
            home.lock().unwrap().push("home".to_owned());
            async { Json(json!({"success":true,"hero":{"id":10,"type":"movie","title":"New release"}})) }
        }))
        .route("/api/discover", get(move |Query(query): Query<HashMap<String, String>>| {
            let page = query["page"].parse::<u32>().unwrap();
            discover.lock().unwrap().push(format!("page:{page}"));
            async move { Json(json!({"success":true,"totalPages":1001,"results":[
                {"id":20+page,"type":"movie","title":format!("Directory title {page}")}
            ]})) }
        }))
        .route("/api/details", get(move |Query(query): Query<HashMap<String, String>>| {
            let id = query["id"].parse::<u32>().unwrap();
            details.lock().unwrap().push(format!("title:{id}"));
            async move { Json(json!({"success":true,"id":id,"type":"movie","title":format!("Film {id}")})) }
        }))).await;
    let dir = tempfile::tempdir().unwrap();
    let mut state = setup(&dir, addr, FRAMEX);
    let mut config = state.admin.0.config.clone();
    config.pages = 0;
    state.admin = Admin::configured(dir.path(), config).unwrap();
    {
        let db = state.admin.db().unwrap();
        db.execute("UPDATE providers SET interval=0,cursor='movie:501',kind='network',retry=?1 WHERE id=?2", params![now()+3600,FRAMEX]).unwrap();
        db.execute("INSERT INTO events(time,level,provider,stage,status,message) VALUES(?1,'error',?2,'discovery','network','page 501')", params![now(),FRAMEX]).unwrap();
        db.execute("INSERT INTO titles(provider,external,preview) VALUES(?1,'movie/999','{}')", [FRAMEX]).unwrap();
    }
    assert_eq!(state.admin.scrape_once(state.catalog.clone()).await.unwrap(), 0);
    assert_eq!(calls.lock().unwrap().as_slice(), ["home", "title:10"]);

    let app = crate::router(state.clone());
    assert_eq!(request(&app, "/crawl", true, "POST", json!({"providerId":FRAMEX,"pages":1001})).await.0, 400);
    assert_eq!(request(&app, "/crawl", true, "POST", json!({"providerId":FRAMEX,"pages":2})).await.0, 202);
    state.admin.finish_manual().await.unwrap();
    assert_eq!(calls.lock().unwrap().as_slice(), ["home", "title:10", "page:1", "page:2", "title:21", "title:22"]);
    assert_eq!(state.catalog.crawl_summary().unwrap().0, 3);
}

#[tokio::test]
async fn manual_retry_respects_throttling_after_restart() {
    let addr = fixture(Router::new().route(
        "/current",
        get(|| async { (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "7200")]) }),
    ))
    .await;
    let dir = tempfile::tempdir().unwrap();
    let s = setup(&dir, addr, EXTERNAL);
    assert_eq!(s.admin.scrape_once(s.catalog.clone()).await.unwrap(), 2);
    drop(s);
    let s = setup(&dir, addr, EXTERNAL);
    let (lock, run) = s.admin.begin().unwrap().unwrap();
    assert_eq!(
        s.admin
            .execute(s.catalog, &run, lock, Some(EXTERNAL.into()), true, 0)
            .await
            .unwrap(),
        "completed"
    );
    let (kind, retry): (String, i64) = s
        .admin
        .db()
        .unwrap()
        .query_row(
            "SELECT kind,retry FROM providers WHERE id=?",
            [EXTERNAL],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(kind, "throttled");
    assert!(retry >= now() + 7190);
}
#[tokio::test]
async fn capibara_loads_only_public_chapter_metadata() {
    let ed = json!({"id":42,"title":"Historieta","manga":{"slug":"historieta"},"organization":{"slug":"grupo"},"chapters":[{"number":1},{"number":2,"hasAccess":false}]});
    let detail = ed.clone();
    let addr = fixture(
        Router::new()
            .route(
                "/api/manga-custom",
                get(move || {
                    let ed = ed.clone();
                    async move { Json(json!({"status":true,"data":{"maxPage":1,"items":[ed]}})) }
                }),
            )
            .route(
                "/api/manga-custom/historieta",
                get(move |headers: axum::http::HeaderMap| {
                    let detail = detail.clone();
                    async move {
                        assert_eq!(headers["x-organization"], "grupo");
                        Json(json!({"status":true,"data":detail}))
                    }
                }),
            ),
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let s = setup(&dir, addr, "capibaratraductor");
    assert_eq!(s.admin.scrape_once(s.catalog.clone()).await.unwrap(), 0);
    let out = s.catalog.export().unwrap();
    assert_eq!(out.items.len(), 1);
    assert_eq!(out.items[0].metadata["units"].as_array().unwrap().len(), 1);
}

#[test]
fn capibara_is_disabled_by_default_in_server_config() {
    let config = source::Config::read().unwrap();
    assert_eq!(config.availability("capibaratraductor"), Some("disabled"));
}

#[tokio::test]
async fn admin_import_catalog_merges_by_default_and_replaces_when_requested() {
    let dir = tempfile::tempdir().unwrap();
    let addr = fixture(Router::new()).await;
    let state = setup(&dir, addr, EXTERNAL);
    let existing = serde_json::from_value(json!({
        "syncId": uuid::Uuid::from_u128(10),
        "mediaType": "book",
        "subtype": "manga",
        "name": "Serie Existente",
        "sources": [{"uri": "manual-local"}],
        "onlineProviders": {"jkanime": "serie-existente"}
    }))
    .unwrap();
    state
        .catalog
        .import(&CatalogDocument::new(vec![existing]), false)
        .unwrap();

    let app = crate::router(state.clone());
    let incoming_doc = json!({
        "format": "universal-media-distribution.catalog",
        "version": 1,
        "exportedAt": "2026-11-28T00:00:00Z",
        "sourceLabel": "UMD WebView Crawler",
        "items": [
            {
                "syncId": uuid::Uuid::from_u128(20),
                "mediaType": "book",
                "subtype": "manga",
                "name": "Serie WebView",
                "description": "Extraída desde WebView",
                "onlineProviders": {
                    "zonatmo": "library/manga/20/serie-webview",
                    "leercapitulo": "serie-webview"
                }
            }
        ]
    });

    // Default merge preserves existing title and adds the new WebView title.
    let (status, reply) = request(&app, "/import-catalog", true, "POST", incoming_doc.clone()).await;
    assert_eq!(status, 200);
    assert_eq!(reply["mode"], "merge");
    assert_eq!(reply["imported"], 1);
    assert_eq!(reply["totalTitles"], 2);

    state.admin.db().unwrap().execute(
        "INSERT INTO titles(provider,external,preview) VALUES
            ('zonatmo','library/manga/20/serie-webview','{}'),
            ('zonatmo','library/manga/21/pendiente','{}')",
        [],
    ).unwrap();
    let assert_provider_counts = |diagnostics: Value| {
        let rows = diagnostics["providers"].as_array().unwrap();
        let zone = rows.iter().find(|row| row["id"] == "zonatmo").unwrap();
        assert_eq!(zone["discovered"], 2);
        assert_eq!(zone["loaded"], 1);
        let reader = rows.iter().find(|row| row["id"] == "leercapitulo").unwrap();
        assert_eq!(reader["discovered"], 1);
        assert_eq!(reader["loaded"], 1);
    };
    let (status, diagnostics) = request(&app, "", true, "GET", Value::Null).await;
    assert_eq!(status, 200);
    assert_provider_counts(diagnostics);
    let bindings = state.catalog.item_bindings(uuid::Uuid::from_u128(20)).unwrap();
    assert_eq!(bindings.len(), 2);

    // Explicit replace=true replaces the catalog cleanly.
    let (status, reply) = request(
        &app,
        "/import-catalog?replace=true",
        true,
        "POST",
        incoming_doc,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(reply["mode"], "replace");
    assert_eq!(reply["totalTitles"], 1);
    let (status, diagnostics) = request(&app, "", true, "GET", Value::Null).await;
    assert_eq!(status, 200);
    assert_provider_counts(diagnostics);
}

#[tokio::test]
async fn imported_webview_catalog_serves_embedded_thumbnails_from_disk() {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let dir = tempfile::tempdir().unwrap();
    let state = setup(&dir, "127.0.0.1:12345".parse().unwrap(), EXTERNAL);
    let origin = "https://catalog.example.org";
    let cache = ThumbnailCache::open(dir.path(), origin, 16 << 20).unwrap();
    let app = crate::router_with_thumbnails(state.clone(), Some(cache));
    let id = uuid::Uuid::from_u128(41);
    let source = "https://images.example.org/cover.webp";
    let key = CatalogThumbnailUrls::key(&CatalogThumbnailUrls::source(source).unwrap());
    let orphan = "0".repeat(64);
    let mut image = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(400, 600)
        .write_to(&mut image, image::ImageFormat::Png)
        .unwrap();
    let mut image = image.into_inner();
    image.resize(1_200_000, 0);
    let encoded = STANDARD.encode(&image);
    let doc = json!({
        "format": umd_core::CATALOG_FORMAT, "version": 1,
        "items": [{"syncId": id, "name": "Serie WebView", "mediaType": "book", "subtype": "manga",
            "thumbnailRef": source, "onlineProviders": {"zonatmo": "library/manga/41/serie-webview"}}],
        (CATALOG_THUMBNAIL_IMAGES): {(&key): &encoded, (&orphan): &encoded}
    });
    let (status, reply) = request(&app, "/import-catalog", true, "POST", doc).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(reply["storedThumbnails"], 1);
    assert_eq!(state.catalog.thumbnail_source(id).unwrap().as_deref(), Some(source));

    drop(app);
    let cache = ThumbnailCache::open(dir.path(), origin, 16 << 20).unwrap();
    let response = crate::router_with_thumbnails(state, Some(cache)).oneshot(
        Request::get(format!("/api/v1/catalog/thumbnails/{id}/{key}.jpg"))
            .body(Body::empty()).unwrap(),
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "image/png");
    assert_eq!(&to_bytes(response.into_body(), image.len()).await.unwrap()[..], image);
}

#[tokio::test]
async fn crawler_upload_uses_a_revocable_key_and_only_merges_provider_titles() {
    let dir = tempfile::tempdir().unwrap();
    let state = setup(&dir, "127.0.0.1:12345".parse().unwrap(), EXTERNAL);
    let local = serde_json::from_value(json!({"name":"Ficha manual","mediaType":"movie","subtype":"movie"})).unwrap();
    state.catalog.import(&CatalogDocument::new(vec![local]), false).unwrap();
    let app = crate::router(state.clone());
    assert_eq!(request(&app, "/crawler-key", false, "PUT", Value::Null).await.0, 401);
    let (status, body) = request(&app, "/crawler-key", true, "PUT", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    let key = body["key"].as_str().unwrap().to_owned();
    let addr = fixture(app.clone()).await;
    let api = format!("http://{addr}/api/v1");
    let upload = format!("{api}/crawler/catalog");
    let client = reqwest::Client::new();
    assert_eq!(client.get(&upload).bearer_auth(TOKEN).send().await.unwrap().status(), 401);
    assert_eq!(client.get(&upload).bearer_auth(&key).send().await.unwrap().json::<Value>().await.unwrap()["crawlerUpload"], true);
    assert_eq!(client.get(format!("{api}/admin/diagnostics")).bearer_auth(&key).send().await.unwrap().status(), 401);

    let mut document = json!({"format":umd_core::CATALOG_FORMAT,"version":1,"items":[
        {"mediaType":"book","subtype":"manga","name":"Manga del crawler","onlineProviders":{"zonatmo":"manga/41/demo"}}
    ]});
    for _ in 0..2 {
        let response = client.post(format!("{upload}?replace=true")).bearer_auth(&key).json(&document).send().await.unwrap();
        assert_eq!(response.status(), 200);
        let reply: Value = response.json().await.unwrap();
        assert_eq!(reply["mode"], "merge");
        assert_eq!(reply["imported"], 1);
        assert_eq!(reply["totalTitles"], 2);
    }
    let recent: Value = client.get(format!("{api}/catalog/recent")).send().await.unwrap().json().await.unwrap();
    assert_eq!(recent["items"][0]["name"], "Manga del crawler");
    document["items"][0]["deleted"] = json!(true);
    assert_eq!(client.post(&upload).bearer_auth(&key).json(&document).send().await.unwrap().status(), 400);
    assert_eq!(request(&app, "/crawler-key", true, "DELETE", Value::Null).await.0, 200);
    assert_eq!(client.get(upload).bearer_auth(key).send().await.unwrap().status(), 401);
    assert_eq!(state.catalog.crawl_summary().unwrap().0, 2);
}
