use axum::{
    extract::Query,
    http::{header, HeaderMap, StatusCode},
    routing::{get, post},
    Form, Json, Router,
};
use reqwest::Url;
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc, time::Duration};
use umd_providers::{browser_http, Entry, ExternalPage, Manga, Provider, Site};
async fn source(site: &str, router: Router) -> Provider {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let base = Url::parse(&format!("http://fixture.example:{}/", addr.port())).unwrap();
    let client = browser_http::client_builder()
        .cookie_store(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .resolve("fixture.example", addr)
        .build()
        .unwrap();
    Provider::new(Site::parse(site).unwrap(), base, client, Duration::ZERO)
}

#[tokio::test]
async fn animetmo_crawls_recent_episodes_when_pretty_urls_return_404() {
    let base = Url::parse("https://animetmo.com/").unwrap();
    let mut provider = Provider::new(Site::AnimeTmo, base.clone(), reqwest::Client::new(), Duration::ZERO);
    provider.set_external_fetcher(Arc::new(|request| Box::pin(async move {
        let (status, html) = match request.url.path() {
            "/" => (200, r#"<div id="tab-populares">
                <a href="/ver/recent/2">Episodio 2</a>
                <a href="/index.php/ver/recent/1">Episodio 1</a>
                <a href="https://different.example/ver/old/1">Otro dominio</a>
                </div><a href="/ver/old/1">Popular</a>"#),
            "/wp-content/uploads/az-catalog.json" => (200, r#"[
                {"id":1,"slug":"old","title":"Old"},
                {"id":2,"slug":"recent","title":"Recent"}
            ]"#),
            "/anime/recent/" => (404, ""),
            "/index.php/anime/recent/" => (200, r#"
                <h1 class="element-title">Recent</h1>
                <a class="az-ep-card" href="/ver/recent/2">Episodio 2</a>
                <a class="az-ep-card" href="/index.php/ver/recent/1">Episodio 1</a>
                <a class="az-ep-card" href="/ver/old/9">Otro título</a>"#),
            "/index.php/ver/recent/2/" => (200, r#"
                <button class="az-srv-btn" data-url="https://video.example/embed/42">Servidor</button>"#),
            unexpected => panic!("Unexpected AnimeTMO request {unexpected}"),
        };
        Ok(ExternalPage {
            bytes: html.as_bytes().to_vec(), final_url: request.url, status, retry_after: None,
        })
    })));

    let updates = provider.updates().await.unwrap();
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].external_id, "2/recent");
    let detail = provider.detail(&updates[0]).await.unwrap();
    let episodes = detail.metadata["units"].as_array().unwrap();
    assert_eq!(episodes.len(), 2);
    assert_eq!(episodes[0]["displayNumber"], "1");
    assert_eq!(episodes[1]["displayNumber"], "2");
    let players = provider.anime_streams(&updates[0].external_id, "2").await.unwrap();
    assert_eq!(players[0]["url"], "https://video.example/embed/42");
    let page = provider.inspect_page(&base.join("index.php/ver/recent/2").unwrap(), "").await.unwrap();
    assert_eq!(page.title.unwrap().external_id, updates[0].external_id);
}

#[tokio::test]
async fn manhwaweb_lists_version_only_chapters_and_reads_both_api_formats() {
    let base = Url::parse("https://manhwaweb.com/").unwrap();
    let mut provider = Provider::new(Site::Manhwa, base, reqwest::Client::new(), Duration::ZERO);
    provider.set_external_fetcher(Arc::new(|request| Box::pin(async move {
        let (status, bytes) = match request.url.path() {
            "/" => (200, br#"<script src="/assets/index-test.js"></script>"#.to_vec()),
            "/assets/index-test.js" => (200, br#"const api="https://manhwaweb.com";fetch(`${api}/chapters/see_new/${slug}`);"#.to_vec()),
            "/manhwa/see/obra" => (200, json!({
                "name_esp":"Obra", "_tipo":"Manhwa", "chapters":[
                    {"chapter":1,"link":"/leer/legacy","create":1},
                    {"chapter":2,"link":"","versions":[
                        {"link":"/leer/old-edition","create":2},
                        {"link":"https://www.manhwaweb.com/leer/current","create":3},
                        {"link":"https://other.example/leer/unrelated","create":4}
                    ]}
                ]
            }).to_string().into_bytes()),
            "/chapters/see_new/legacy" => (404, Vec::new()),
            "/chapters/see/legacy" => (200, br#"{"chapter":{"img":["https://images.example/legacy.jpg"]}}"#.to_vec()),
            "/chapters/see_new/current" => (200, br#"{"img":["https://images.example/1.jpg","https://images.example/2.jpg"]}"#.to_vec()),
            unexpected => panic!("Unexpected ManhwaWeb request {unexpected}"),
        };
        Ok(ExternalPage { bytes, final_url:request.url, status, retry_after:None })
    })));
    let entry = Entry {
        external_id: "obra".into(),
        preview: json!({"name":"Obra"}),
    };
    let title = provider.detail(&entry).await.unwrap();
    assert_eq!(title.metadata["units"][0]["displayNumber"], "1");
    assert_eq!(title.metadata["units"][1]["displayNumber"], "2");
    assert_eq!(
        provider.manhwa_images("obra", "2").await.unwrap(),
        [
            "https://images.example/1.jpg",
            "https://images.example/2.jpg"
        ]
    );
    assert_eq!(
        provider.manhwa_images("obra", "1").await.unwrap(),
        ["https://images.example/legacy.jpg"]
    );
}

#[tokio::test]
async fn leercapitulo_search_uses_the_catalog_query_and_follows_pagination() {
    let router = Router::new()
        .route(
            "/manga/",
            get(|Query(args): Query<HashMap<String, String>>| async move {
                assert_eq!(args["q"], "One Piece");
                if args["page"] == "1" {
                    r#"<article class="lc-card">
                        <a class="lc-card-cover" href="/manga/abc/one-piece/">
                          <img src="https://www.leercapitulo.co/covers/one-piece.jpg" alt=""><span class="lc-card-badge">Manga</span>
                        </a>
                        <div class="lc-card-body"><a class="lc-card-name" href="/manga/abc/one-piece/">One Piece</a></div>
                      </article>
                        <a href="/manga/?q=One+Piece&amp;page=2">Siguiente</a>"#
                } else {
                    assert_eq!(args["page"], "2");
                    r#"<a href="/manga/def/one-piece-color/"><h3>One Piece Color</h3></a>"#
                }
            }),
        )
        .route(
            "/manga/abc/one-piece/",
            get(|| async {
                r#"<aside><a href="/manga/?genre=hentai">Hentai</a></aside>
                   <article class="lc-panel"><h1>One Piece</h1>
                     <a href="/manga/?genre=action">Action</a>
                   </article>"#
            }),
        );
    let mut provider = source("leercapitulo", router).await;
    let first = provider.search("One Piece", 1).await.unwrap();
    assert_eq!(first.items[0].external_id, "abc/one-piece");
    assert_eq!(first.items[0].preview["name"], "One Piece");
    assert_eq!(
        first.items[0].preview["thumbnailRef"],
        "https://www.leercapitulo.co/covers/one-piece.jpg"
    );
    assert_eq!(first.next.as_deref(), Some("2"));
    let title = provider.detail(&first.items[0]).await.unwrap();
    assert_eq!(title.metadata["genres"], json!(["Action"]));
    assert!(!title.adult());
    let second = provider.search("One Piece", 2).await.unwrap();
    assert_eq!(second.items[0].external_id, "def/one-piece-color");
    assert!(second.next.is_none());
}

#[tokio::test]
async fn zonatmo_extracts_same_named_novel_and_manhwa_as_distinct_editions() {
    let router = Router::new()
        .route("/biblioteca", get(|| async {
            r#"<a href="/library/novel/191/obra"><h4>Obra</h4></a>
                <a href="/library/manhwa/23158/obra"><h4>Obra</h4><span class="book-type">MANHWA</span></a>"#
        }))
        .route("/library/novel/191/obra/", get(|| async {
            r#"<h1 class="element-title">Obra</h1><h1 class="book-type">NOVEL</h1>
                <li class="upload-link" data-chapter-number="185"><a href="/view_uploads/185">Leer</a></li>"#
        }))
        .route("/library/manhwa/23158/obra/", get(|| async {
            r#"<h1 class="element-title">Obra</h1><h1 class="book-type">MANHWA</h1>
                <li class="upload-link" data-chapter-number="97"><a href="/view_uploads/97">Leer</a></li>"#
        }));
    let mut provider = source("zonatmo", router).await;
    let rows = provider.search("Obra", 1).await.unwrap().items;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].preview["subtype"], "novel");
    assert_eq!(rows[1].preview["subtype"], "manga");
    let novel = provider.detail(&rows[0]).await.unwrap();
    let manhwa = provider.detail(&rows[1]).await.unwrap();
    assert_ne!(novel.id().unwrap(), manhwa.id().unwrap());
    assert_eq!(novel.metadata["units"][0]["displayNumber"], "185");
    assert_eq!(manhwa.metadata["units"][0]["displayNumber"], "97");
    let error = provider
        .manga_images(Manga::Zona, &rows[0].external_id, "185")
        .await
        .unwrap_err();
    assert_eq!(error.kind, "unsupported");
}

#[tokio::test]
async fn uchuujin_classifies_untyped_cards_from_the_detail_type() {
    let router = Router::new()
        .route("/", get(|| async { r#"<a href="/manga/obra"><h4>Obra</h4></a>"# }))
        .route("/manga/obra/", get(|| async {
            r#"<h1 class="entry-title">Obra</h1><div class="imptdt"><strong>Tipo:</strong> Novela ligera</div>"#
        }));
    let mut provider = source("uchuujinmangas", router).await;
    let search = provider.search("Obra", 1).await.unwrap();
    let entry = &search.items[0];
    assert!(entry.preview["subtype"].is_null());
    let item = provider.detail(entry).await.unwrap();
    assert_eq!(item.subtype, "light_novel");
    assert_eq!(item.metadata["categories"], json!(["Novela ligera"]));
}

#[tokio::test]
async fn provider_sends_browser_headers_and_accepts_the_requested_format() {
    fn assert_browser_headers(headers: &HeaderMap) {
        let agent = headers[header::USER_AGENT].to_str().unwrap();
        assert!(agent.starts_with("Mozilla/5.0 (Windows NT 10.0; Win64; x64)"));
        assert!(agent.contains("Chrome/"));
        assert!(agent.ends_with(" Safari/537.36"));
        assert_eq!(headers[header::ACCEPT_LANGUAGE], "es-ES,es;q=0.9,en;q=0.7");
    }

    let router = Router::new().route(
        "/directorio",
        get(|headers: HeaderMap| async move {
            assert_browser_headers(&headers);
            assert_eq!(headers[header::ACCEPT], browser_http::PAGE_ACCEPT);
            r#"<script>var animes = {"data":[{"slug":"example","title":"Serie"}],"last_page":1};</script>"#
        }),
    );
    let mut html = source("jkanime", router).await;
    assert_eq!(html.page(None).await.unwrap().items.len(), 1);

    let router = Router::new().route(
        "/api/discover",
        get(|headers: HeaderMap| async move {
            assert_browser_headers(&headers);
            assert_eq!(headers[header::ACCEPT], "application/json");
            StatusCode::TOO_MANY_REQUESTS
        }),
    );
    let mut api = source("framextv", router).await;
    assert_eq!(api.page(None).await.err().unwrap().kind, "throttled");
}

#[tokio::test]
async fn jk_metadata_search_applies_native_genre_and_year_without_a_title() {
    let router = Router::new().route("/directorio", get(|Query(args): Query<HashMap<String, String>>| async move {
        if args.is_empty() {
            return r#"<select name="genero"><option value="accion-12">Acción</option></select>"#;
        }
        assert_eq!(args["genero"], "accion-12");
        assert_eq!(args["fecha"], "2024");
        assert_eq!(args["p"], "1");
        r#"<script>var animes = {"data":[{"slug":"example","title":"Serie"}],"last_page":2};</script>"#
    }));
    let mut provider = source("jkanime", router).await;
    let page = provider.search_metadata("", Some("action"), Some(2024), None).await.unwrap();
    assert_eq!(page.next.as_deref(), Some("2"));
    assert_eq!(page.items[0].preview["releaseYear"], 2024);
    assert_eq!(page.items[0].preview["genres"], json!(["action"]));
}

#[tokio::test]
async fn cinema_genre_search_keeps_the_filter_and_checks_the_card_year() {
    let router = Router::new()
        .route("/", get(|| async { r#"<a href="/genero/accion">Acción</a>"# }))
        .route("/genero/accion", get(|| async {
            r#"<a href="/pelicula/first"><h2>Example</h2><span class="year">2024</span></a>
               <a href="/pelicula/second"><h2>Example</h2><span class="year">2023</span></a>
               <a href="/pelicula/other"><h2>Other</h2><span class="year">2024</span></a>
               <a href="/genero/accion/page/2">Más</a>"#
        }));
    let mut provider = source("pelisplus", router).await;
    let page = provider.search_metadata("Example", Some("action"), Some(2024), None).await.unwrap();
    assert_eq!(page.next.as_deref(), Some("2"));
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].external_id, "pelicula/first");
}

#[tokio::test]
async fn directory_keeps_legacy_cursor_and_recovers_session_for_all_episodes() {
    let router=Router::new()
        .route("/directorio",get(||async{r#"<script>var animes = {"data":[{"slug":"example","title":"Serie"}],"last_page":3};</script>"#}))
        .route("/example/",get(||async{r#"<h1>Serie</h1><span data-anime="42"></span>"#}))
        .route("/",get(||async{([("set-cookie","session=local; Path=/")],r#"<meta name="csrf-token" content="fixture">"#)}))
        .route("/ajax/episodes/42/{page}",post(|axum::extract::Path(n):axum::extract::Path<u32>,h:axum::http::HeaderMap,Form(form):Form<HashMap<String,String>>|async move{
            assert_eq!(form["_token"],"fixture");assert_eq!(h["cookie"],"session=local");
            Json(json!({"data":[{"number":n,"title":"Episodio"}],"last_page":2}))
        }));
    let mut src = source("jkanime", router).await;
    let page = src.page(Some("2")).await.unwrap();
    assert_eq!(page.next.as_deref(), Some("3"));
    assert_eq!(page.items[0].external_id, "example");
    let item = src.detail(&page.items[0]).await.unwrap();
    assert_eq!(item.metadata["units"][1]["displayNumber"], "2");
}

#[tokio::test]
async fn doramas_series_resumes_into_movies_and_resolves_a_season() {
    let router=Router::new()
        .route("/api/gql",post(|Json(q):Json<Value>|async move{
            let data=match q["operationName"].as_str().unwrap(){
                "listDoramas"=>json!({"paginationDorama":{"items":[{"_id":"abc","slug":"serie","name_es":"Serie"}],"pageInfo":{"hasNextPage":false}}}),
                "latestTitles"=>json!({"series":{"items":[{"slug":"serie","name":"Serie"}]},"movies":{"items":[{"slug":"filme","name":"Filme"}]}}),
                "listSeasons"=>{assert_eq!(q["variables"]["serie_id"],"abc");json!({"listSeasons":[{"season_number":2},{"season_number":3}]})},
                "seasonEpisodes"=>{
                    assert_eq!(q["variables"],json!({"serie_id":"abc","n0":2,"n1":3}));
                    assert!(q["query"].as_str().unwrap().contains("s1:listEpisodes"));
                    json!({"s0":[{"episode_number":4,"slug":"s2e4","name":"Final"}],"s1":[{"episode_number":1,"slug":"s3e1","name":"Regreso"}]})
                },
                other=>panic!("unexpected operation {other}")
            };Json(json!({"data":data}))
        }))
        .route("/doramas-online/serie",get(||async{r#"<h1>Serie</h1><script type="application/json">{"serie_id":"abc"}</script>"#}))
        .route("/episodios/s2e4",get(||async{r#"<video src="https://media.example/show.mp4"></video>"#}));
    let mut src = source("doramasflix", router).await;
    assert_eq!(src.updates().await.unwrap().len(), 2);
    let page = src.page(None).await.unwrap();
    assert_eq!(page.next.as_deref(), Some("movies:1"));
    let mut entry = page.items.into_iter().next().unwrap();
    entry
        .preview
        .as_object_mut()
        .unwrap()
        .remove("providerSeriesId");
    let item = src.detail(&entry).await.unwrap();
    assert_eq!(
        item.metadata["seasons"][0]["units"][0]["displayNumber"],
        "4"
    );
    assert_eq!(
        item.metadata["seasons"][1]["units"][0]["displayNumber"],
        "1"
    );
    assert_eq!(
        src.doramas_streams(&entry.external_id, Some(2), "4")
            .await
            .unwrap()[0]["url"],
        "https://media.example/show.mp4"
    );
}

#[tokio::test]
async fn retry_after_and_access_denials_reach_crawler() {
    let router = Router::new().route(
        "/api/discover",
        get(|Query(q): Query<HashMap<String, String>>| async move {
            if q["page"] == "2" {
                (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "38")])
            } else {
                (StatusCode::FORBIDDEN, [("retry-after", "0")])
            }
        }),
    );
    let mut src = source("framextv", router).await;
    let e = src.page(Some("movie:2")).await.err().unwrap();
    assert_eq!((e.kind, e.retry), ("throttled", 38));
    assert_eq!(
        src.page(None).await.err().unwrap().kind,
        "challenge_or_access_denied"
    );
}

#[tokio::test]
async fn framex_carries_dash_subtitles_and_an_explicit_site_player() {
    let router=Router::new().route("/api/stream",get(||async{
        Json(json!({"success":true,"sources":[{"type":"dash","url":"https://media.example/asset.mpd"}],"subtitles":[{"lang":"es","url":"https://media.example/es.vtt","isDefault":true}]}))
    }));
    let mut src = source("framextv", router).await;
    let options = src.framex_streams("movie/13", None, 1).await.unwrap();
    assert_eq!(options[0]["dash"], true);
    assert_eq!(options[0]["tracks"][0]["language"], "es");
    assert_eq!(options.last().unwrap()["external"], true);
    assert!(src.framex_streams("tv/13", Some(0), 1).await.is_ok());
    assert!(src.framex_streams("tv/13", Some(0), 0).await.is_err());
    assert!(src.framex_streams("tv/13", None, 1).await.is_err());
}

#[tokio::test]
async fn framex_switches_sections_at_the_upstream_page_limit() {
    let router = Router::new().route("/api/discover", get(|Query(q): Query<HashMap<String, String>>| async move {
        assert_eq!(q["page"], "500");
        Json(json!({"success":true,"totalPages":1001,"results":[{"type":q["type"],"id":12,"title":"Fixture"}]}))
    }));
    let mut provider = source("framextv", router).await;
    assert_eq!(provider.page(Some("movie:500")).await.unwrap().next.as_deref(), Some("tv:1"));
    assert!(provider.page(Some("tv:500")).await.unwrap().next.is_none());
    assert!(provider.page(Some("movie:501")).await.is_err());
}

#[tokio::test]
async fn tioplus_recognizes_a_parked_domain_as_unavailable() {
    let router = Router::new().route("/peliculas", get(|| async {
        r#"<title>Recursos e información</title><img src="https://img.sedoparking.com/images/js_preloader.gif">"#
    }));
    let mut provider = source("pelisplus-to", router).await;
    let error = provider.page(None).await.err().unwrap();
    assert_eq!((error.kind, error.retry), ("provider_unavailable", 86400));
}

#[tokio::test]
async fn tioplus_movie_directory_hands_over_to_series_and_returns_a_playable_source() {
    let router = Router::new()
        .route(
            "/peliculas",
            get(|| async { r#"<a href="/pelicula/ejemplo"><img alt="Ejemplo"></a>"# }),
        )
        .route(
            "/pelicula/ejemplo",
            get(|| async {
                r#"<h1>Ejemplo</h1><video src="https://media.example/ejemplo.mp4"></video>"#
            }),
        );
    let mut src = source("pelisplus-to", router).await;
    let page = src.page(None).await.unwrap();
    assert_eq!(page.next.as_deref(), Some("series:1"));
    let entry = &page.items[0];
    assert_eq!(src.detail(entry).await.unwrap().name, "Ejemplo");
    assert_eq!(
        src.cinema_streams(&entry.external_id, None, "1")
            .await
            .unwrap()[0]["url"],
        "https://media.example/ejemplo.mp4"
    );
}
