use umd_providers::{Provider, Site};

#[tokio::test]
#[ignore = "consulta los catálogos públicos de los proveedores"]
async fn public_catalog_and_title() {
    let ids=std::env::var("UMD_TEST_PROVIDERS").unwrap_or_else(|_|"manhwaweb,jkanime,doramasflix,leercapitulo,zonatmo,uchuujinmangas,animeav1,olympusxyz,animetmo,framextv,pelisplus,pelisplus-to,pelisflix-hd,poseidon-hd2,seriesflix".into());
    let mut jobs = tokio::task::JoinSet::new();
    for id in ids.split(',').map(str::to_owned) {
        jobs.spawn(async move {
            let run = async {
                let mut source = Provider::open(Site::parse(&id).unwrap()).await?;
                let page = match source.page(None).await {
                    Err(error) if id == "pelisplus-to" && error.kind == "provider_unavailable" => {
                        println!("{id}: dominio estacionado");
                        return Ok(());
                    }
                    result => result?,
                };
                assert!(!page.items.is_empty());
                println!("{id}: directorio con {} entradas", page.items.len());
                let item = source.detail(&page.items[0]).await?;
                item.validate().unwrap();
                let count = |v: &serde_json::Value| v.as_array().map_or(0, Vec::len);
                let units = item.metadata.get("units").map_or(0, count)
                    + item
                        .metadata
                        .get("seasons")
                        .and_then(|v| v.as_array())
                        .into_iter()
                        .flatten()
                        .map(|s| count(&s["units"]))
                        .sum::<usize>();
                println!(
                    "{id}: {} títulos, ficha válida, {units} unidades",
                    page.items.len()
                );
                Ok::<(), umd_providers::Failure>(())
            };
            let result = tokio::time::timeout(std::time::Duration::from_secs(120), run).await;
            (id, result)
        });
    }
    let mut failed = vec![];
    while let Some(result) = jobs.join_next().await {
        let (id, result) = result.unwrap();
        if !matches!(result, Ok(Ok(()))) {
            failed.push((id, result))
        }
    }
    assert!(failed.is_empty(), "{failed:?}");
}

#[tokio::test]
#[ignore = "consulta AnimeTMO y verifica los títulos que fallaban en el crawler"]
async fn animetmo_recent_updates_and_previous_failures() {
    let mut source = Provider::open(Site::AnimeTmo).await.unwrap();
    let page = source.page(None).await.unwrap();
    for id in ["10011/bloodivores", "10025/bubuki-buranki-hoshi-no-kyojin", "10039/battery"] {
        let entry = page.items.iter().find(|entry| entry.external_id == id).unwrap();
        let item = source.detail(entry).await.unwrap();
        let units = item.metadata["units"].as_array().unwrap();
        assert!(!units.is_empty(), "{id}");
        println!("{id}: {} episodios", units.len());
    }
    let latest = source.updates().await.unwrap();
    assert!(!latest.is_empty());
    println!("AnimeTMO: {} títulos con episodios recientes en portada", latest.len());

    let streams = source.anime_streams("65491/seitokai-ni-mo-ana-wa-aru", "10").await.unwrap();
    assert!(!streams.is_empty());
    println!("AnimeTMO: {} opciones de video para un episodio", streams.len());
}

#[tokio::test]
#[ignore = "consulta películas y episodios públicos de Poseidon HD2"]
async fn poseidon_movie_and_episode_list_playback_sources() {
    let mut source = Provider::open(Site::parse("poseidon-hd2").unwrap()).await.unwrap();
    for (route, season, number) in [
        ("pelicula/454639/amos-del-universo", None, "1"),
        ("serie/103540/percy-jackson-y-los-dioses-del-olimpo", Some(3), "4"),
    ] {
        let streams = source.cinema_streams(route, season, number).await.unwrap();
        let embeds: Vec<_> = streams.iter().filter(|stream| stream["embed"] == true).collect();
        assert!(!embeds.is_empty(), "sin opciones de video para {route}");
        assert!(embeds.iter().all(|stream| {
            stream["url"].as_str().is_some_and(|url| !url.contains("/download.php"))
        }));
        println!("{route}: {} opciones de video", embeds.len());
    }
}

#[tokio::test]
#[ignore = "consulta un episodio público de DoramasFlix"]
async fn doramas_episode_lists_declared_players() {
    let mut source = Provider::open(Site::Doramas).await.unwrap();
    let streams = source.doramas_streams("doramas-online/love-in-disguise", Some(1), "1").await.unwrap();
    assert!(streams.iter().any(|stream| stream["embed"] == true));
    assert_eq!(streams.last().unwrap()["external"], true);
    println!("DoramasFlix: {} enlaces de video y reproductor del sitio", streams.len() - 1);
}
