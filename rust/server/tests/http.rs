use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
};
use serde_json::{json, Value};
use tower::ServiceExt;
use umd_core::CatalogStore;
use umd_server::{router, ServerState};

const TOKEN: &str = "test-admin-token-with-at-least-32-bytes";

#[tokio::test]
async fn adult_filter_runs_before_search_and_recent_limits() {
    let catalog = CatalogStore::in_memory().unwrap();
    let items = (1..=15).map(|id| {
        let genres = if id <= 2 { vec!["Fantasía"] } else { vec!["Erótico"] };
        serde_json::from_value(json!({
            "syncId":uuid::Uuid::from_u128(id),
            "name":format!("Obra {id}"), "mediaType":"book", "subtype":"manga", "genres":genres,
        })).unwrap()
    }).collect();
    catalog.import(&umd_core::CatalogDocument::new(items), false).unwrap();
    let app = app_with_catalog(catalog);
    for (path, expected) in [
        ("/api/v1/catalog/search?hideAdult=true&limit=3", vec!["Obra 1", "Obra 2"]),
        ("/api/v1/catalog/search?limit=3", vec!["Obra 1", "Obra 2", "Obra 3"]),
        ("/api/v1/catalog/recent?hideAdult=true", vec!["Obra 2", "Obra 1"]),
    ] {
        let response = app.clone().oneshot(Request::get(path).body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), 10000).await.unwrap();
        let document = umd_core::CatalogDocument::parse(&bytes).unwrap();
        assert_eq!(document.items.iter().map(|item| item.name.as_str()).collect::<Vec<_>>(), expected);
    }
}

#[tokio::test]
async fn recent_returns_at_most_one_hundred_titles_with_the_latest_chapter_first() {
    let catalog = CatalogStore::in_memory().unwrap();
    let items: Vec<umd_core::CatalogItem> = (1..=105).map(|n| serde_json::from_value(json!({
        "name":format!("Manga {n}"), "mediaType":"book", "subtype":"manga",
        "units":[{"kind":"chapter","displayNumber":"1"}],
    })).unwrap()).collect();
    let mut refreshed = items[0].clone();
    catalog.import(&umd_core::CatalogDocument::new(items), false).unwrap();
    refreshed.metadata.get_mut("units").unwrap().as_array_mut().unwrap().push(json!({"kind":"chapter","displayNumber":"2"}));
    catalog.import(&umd_core::CatalogDocument::new(vec![refreshed]), false).unwrap();
    let response = app_with_catalog(catalog).oneshot(
        Request::get("/api/v1/catalog/recent").body(Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 100_000).await.unwrap();
    let document = umd_core::CatalogDocument::parse(&body).unwrap();
    assert_eq!(document.items.len(), 100);
    assert_eq!(document.items[0].name, "Manga 1");
    assert_eq!(document.items[1].name, "Manga 105");
    assert!(document.items[0].metadata["recentActivityAt"].is_string());
    assert_eq!(document.items[0].metadata["latestUnit"], json!({"kind":"chapter","number":"2"}));
    assert_eq!(document.items[1].metadata["latestUnit"], json!({"kind":"chapter","number":"1"}));
    assert!(!document.items[0].metadata.contains_key("units"));
}

#[tokio::test]
async fn filtered_summary_preserves_id_and_full_detail() {
    let app = app();
    let document = json!({"format":"universal-media-distribution.catalog","version":1,"items":[
        {"name":"Serie","mediaType":"movie","subtype":"movie.anime_series","genres":["Acción"],"categories":["Juvenil"],
         "releaseDate":"2020-11-11","publicationStatus":"Finished Airing","units":[{"kind":"episode","displayNumber":"1"}],
         "contributors":[{"name":"Distribución","credits":[{"role":"distributor"}]}]},
        {"name":"Otra","mediaType":"movie","subtype":"movie"}]});
    let uploaded = app
        .clone()
        .oneshot(
            Request::put("/api/v1/catalog/current")
                .header("authorization", format!("Bearer {TOKEN}"))
                .body(Body::from(document.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(uploaded.status(), StatusCode::OK);
    let response = app.clone().oneshot(Request::get("/api/v1/catalog/search?genre=action&year=2020&category=juvenil&status=completed&subtypeGroup=anime&provider=Distribuci%C3%B3n&summary=true&limit=500")
        .body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(response.headers()["x-umd-summary"], "true");
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 10000).await.unwrap()).unwrap();
    assert_eq!(body["items"].as_array().unwrap().len(), 1);
    let row = &body["items"][0];
    assert_eq!(row["name"], "Serie");
    assert_eq!(row["latestUnit"], json!({"kind":"episode","number":"1"}));
    assert!(row.get("units").is_none());
    let detail = app
        .oneshot(
            Request::get(format!(
                "/api/v1/catalog/items/{}",
                row["syncId"].as_str().unwrap()
            ))
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    let detail: Value =
        serde_json::from_slice(&to_bytes(detail.into_body(), 10000).await.unwrap()).unwrap();
    assert_eq!(detail["items"][0]["units"][0]["displayNumber"], "1");
}

fn app() -> axum::Router {
    app_with_catalog(CatalogStore::in_memory().unwrap())
}

fn app_with_catalog(catalog: CatalogStore) -> axum::Router {
    let directory = std::sync::Arc::new(tempfile::tempdir().unwrap());
    router(ServerState {
        admin: umd_server::Admin::open(directory.path()).unwrap(),
        catalog,
        releases: umd_server::ReleaseStore::new(
            std::env::temp_dir().join(uuid::Uuid::new_v4().to_string()),
            umd_server::DEFAULT_MAX_PACKAGE_BYTES,
        ),
        admin_token: Some(TOKEN.into()),
        accounts: umd_server::AccountStore::in_memory().unwrap(),
        allow_registration: false,
    })
    .layer(axum::Extension(directory))
}

#[tokio::test]
async fn provider_search_and_detail_expose_crawler_bindings_on_legacy_titles() {
    let catalog = CatalogStore::in_memory().unwrap();
    let id = uuid::Uuid::new_v4();
    let item = serde_json::from_value(json!({
        "name":"Serie","mediaType":"movie","subtype":"anime_series","syncId":id,
        "units":[{"kind":"episode","displayNumber":"1"}]
    })).unwrap();
    catalog.merge_scraped("jkanime", "serie", item).unwrap();
    let query = serde_json::from_value(json!({"sourceProvider":"jkanime","summary":true})).unwrap();
    assert_eq!(catalog.page(&query).unwrap().total, 1);
    let app = app_with_catalog(catalog);
    let response = app.clone().oneshot(
        Request::get("/api/v1/catalog/search?provider=JKAnime&summary=true&subtypeGroup=anime&limit=1")
            .body(Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let summary: Value = serde_json::from_slice(&to_bytes(response.into_body(), 10000).await.unwrap()).unwrap();
    assert_eq!(summary["items"][0]["syncId"], json!(id));
    assert_eq!(summary["items"][0]["onlineProviders"], json!({"jkanime":"serie"}));
    assert!(summary["items"][0].get("units").is_none());
    let response = app.oneshot(
        Request::get(format!("/api/v1/catalog/items/{id}"))
            .body(Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&to_bytes(response.into_body(), 10000).await.unwrap()).unwrap();
    assert_eq!(body["items"][0]["onlineProviders"], json!({"jkanime":"serie"}));
    assert_eq!(body["items"][0]["units"][0]["displayNumber"], "1");
}

fn payload(name: &str) -> String {
    json!({
        "format":"universal-media-distribution.catalog", "version":1,
        "items":[{"name":name,"mediaType":"movie","subtype":"movie","sources":[]}]
    })
    .to_string()
}

async fn publish(app: axum::Router, name: &str) -> axum::response::Response {
    app.oneshot(
        Request::put("/api/v1/catalog/current")
            .header("authorization", format!("Bearer {TOKEN}"))
            .header("content-type", "application/json")
            .body(Body::from(payload(name)))
            .unwrap(),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn public_catalog_roundtrip_matches_dotnet_document_and_page_contracts() {
    let app = app();
    assert_eq!(
        publish(app.clone(), "Open skies").await.status(),
        StatusCode::OK
    );
    let response = app
        .clone()
        .oneshot(
            Request::get("/api/v1/catalog/items?limit=1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 10000).await.unwrap()).unwrap();
    assert_eq!(body["revision"], 1);
    assert_eq!(body["document"]["items"][0]["name"], "Open skies");
    let id = body["document"]["items"][0]["syncId"].as_str().unwrap();
    let response = app
        .oneshot(
            Request::get(format!("/api/v1/catalog/items/{id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn unauthorized_publish_and_invalid_replace_leave_catalog_intact() {
    let app = app();
    assert_eq!(
        publish(app.clone(), "Keep me").await.status(),
        StatusCode::OK
    );
    let response = app
        .clone()
        .oneshot(
            Request::put("/api/v1/catalog/current")
                .header("content-type", "application/json")
                .body(Body::from(payload("Denied")))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let response = app
        .clone()
        .oneshot(
            Request::put("/api/v1/catalog/current")
                .header("authorization", format!("Bearer {TOKEN}"))
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let response = app
        .oneshot(
            Request::get("/api/v1/catalog/current")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 10000).await.unwrap()).unwrap();
    assert_eq!(body["items"][0]["name"], "Keep me");
}

#[tokio::test]
async fn advertises_only_implemented_capabilities_and_rejects_unknown_search_filters() {
    let app = app();
    let response = app
        .clone()
        .oneshot(
            Request::get("/api/v1/capabilities")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 10000).await.unwrap()).unwrap();
    assert_eq!(body["onlineCatalog"], true);
    assert_eq!(body["accounts"], true);
    let response = app
        .oneshot(
            Request::get("/api/v1/catalog/search?unrecognized=action")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn catalog_is_gzipped_when_the_client_accepts_it() {
    let app = app();
    let uploaded = app
        .clone()
        .oneshot(
            Request::put("/api/v1/catalog/current")
                .header("authorization", format!("Bearer {TOKEN}"))
                .body(Body::from(payload("Comprimida")))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(uploaded.status(), StatusCode::OK);
    let get = |path: &str, gzip: bool| {
        let mut request = Request::get(path);
        if gzip {
            request = request.header("accept-encoding", "gzip");
        }
        app.clone().oneshot(request.body(Body::empty()).unwrap())
    };
    let plain = get("/api/v1/catalog/current", false).await.unwrap();
    assert!(plain.headers().get("content-encoding").is_none());
    let plain = to_bytes(plain.into_body(), 100_000).await.unwrap();

    let packed = get("/api/v1/catalog/current", true).await.unwrap();
    assert_eq!(packed.headers()["content-encoding"], "gzip");
    let packed = to_bytes(packed.into_body(), 100_000).await.unwrap();
    let mut text = Vec::new();
    std::io::Read::read_to_end(&mut flate2::read::GzDecoder::new(&packed[..]), &mut text).unwrap();
    assert_eq!(text, plain);

    // Routes outside the catalog and sync documents are left as they are.
    let health = get("/health", true).await.unwrap();
    assert!(health.headers().get("content-encoding").is_none());
}
