use super::*;

pub const FRAMEX_WEB_BASE: &str = "https://framextv.app/";
pub(super) const FRAMEX_API_BASES: [&str; 2] = [
    "https://api.framextv.app/",
    "https://api.framextv.pro/",
];

pub(super) fn is_framex_website_host(host: &str) -> bool {
    matches!(
        host,
        "framextv.app"
            | "framextv.pro"
            | "framextv.fun"
            | "framextv.cc"
            | "framextv.tech"
            | "framextv.xyz"
    )
}

pub(super) fn is_framex_api_host(host: &str) -> bool {
    host.strip_prefix("api.").is_some_and(is_framex_website_host)
}

fn is_framex_website(url: &Url) -> bool {
    url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.host_str().is_some_and(|host| is_framex_website_host(host.strip_prefix("www.").unwrap_or(host)))
}

pub fn is_framex_website_root(url: &Url) -> bool {
    url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none()
        && is_framex_website(url)
}

pub fn canonical_framex_website_url(url: &Url) -> Option<Url> {
    if !is_framex_website(url) {
        return None;
    }
    let mut canonical = url.clone();
    canonical
        .set_host(Url::parse(FRAMEX_WEB_BASE).ok()?.host_str())
        .ok()?;
    Some(canonical)
}

pub fn canonical_framex_embed_url(url: &Url) -> Option<Url> {
    embed_episode(url)?;
    canonical_framex_website_url(url)
}

fn embed_episode(url: &Url) -> Option<(u32, Option<u32>, u32)> {
    let parts: Vec<_> = url.path_segments()?.collect();
    match parts.as_slice() {
        ["embed", "movie", id] | ["embed", id] => {
            let (_, id) = identity(&format!("movie/{id}")).ok()?;
            Some((id, None, 1))
        }
        ["embed", "tv", id, season, episode] | ["embed", id, season, episode] => {
            let (_, id) = identity(&format!("tv/{id}")).ok()?;
            let season = Some(season.parse().ok()?);
            let episode = episode.parse().ok()?;
            framex_stream_suffix("tv", season, episode).ok()?;
            Some((id, season, episode))
        }
        _ => None,
    }
}

const FRAMEX_FALLBACK_SERVERS: [&str; 16] = [
    "polaris", "echo", "alpha", "light", "chorus", "apex", "sirius", "solis", "nerd",
    "drift", "zenith", "cobalt", "zephyr", "vega", "vexa", "cygnus",
];

fn valid_server(server: &str) -> bool {
    !server.is_empty() && server.len() <= 32 && server.bytes().all(|b| {
        b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_')
    })
}

fn server_label(server: &str) -> String {
    let mut chars = server.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => "FramexTV".into(),
    }
}

pub fn canonical_framex_id(external: &str) -> Option<String> {
    let (kind, id) = identity(external).ok()?;
    Some(format!("{kind}/{id}"))
}

fn identity(id: &str) -> Result<(&str, u32)> {
    let (kind, n) = id
        .split_once('/')
        .or_else(|| id.split_once(':'))
        .ok_or_else(invalid)?;
    let n = n
        .parse::<u32>()
        .ok()
        .filter(|n| (1..=100_000_000).contains(n))
        .ok_or_else(invalid)?;
    if !matches!(kind, "tv" | "movie") {
        return Err(invalid());
    }
    Ok((kind, n))
}
fn framex_artwork(base: &Url, raw: Option<&str>, size: &str) -> Option<String> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    if raw.starts_with('/') && !raw.starts_with("//") {
        let full = format!("https://image.tmdb.org/t/p/{size}{raw}");
        artwork_url(base, Some(&full))
    } else {
        artwork_url(base, Some(raw))
    }
}
pub(super) fn framex_stream_suffix(
    kind: &str,
    season: Option<u32>,
    episode: u32,
) -> Result<String> {
    match (kind, season, episode) {
        ("tv", Some(s), e) if e > 0 => Ok(format!("&season={s}&episode={e}")),
        ("movie", None, 1) => Ok(String::new()),
        _ => Err(invalid()),
    }
}
fn map(base: &Url, v: &Value) -> Option<Entry> {
    let id = integer(&v["id"]).filter(|n| (1..=100_000_000).contains(n))?;
    let kind = v["type"].as_str()?;
    let subtype = match kind {
        "tv" => "series",
        "movie" => "movie",
        _ => return None,
    };
    let name = string(&v["title"])?;
    let thumbnail = framex_artwork(
        base,
        v["poster"]
            .as_str()
            .or_else(|| v["poster_path"].as_str())
            .or_else(|| v["image"].as_str()),
        "w500",
    );
    let backdrop = framex_artwork(
        base,
        v["backdrop"]
            .as_str()
            .or_else(|| v["backdrop_path"].as_str()),
        "w1280",
    );
    let mut seen = HashSet::new();
    let genres: Vec<_> = v["genres"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|g| string(g).or_else(|| string(&g["name"])))
        .filter(|g| seen.insert(umd_core::normalize(g)))
        .collect();
    seen.clear();
    let cast: Vec<_> = v["cast"]
        .as_array()
        .into_iter()
        .flatten()
        .take(100)
        .filter_map(|c| {
            let name = string(&c["name"])?;
            seen.insert(umd_core::normalize(&name)).then_some((
                name,
                &c["character"],
                framex_artwork(
                    base,
                    c["profile"]
                        .as_str()
                        .or_else(|| c["profile_path"].as_str()),
                    "w185",
                ),
            ))
        })
        .enumerate()
        .map(|(i, (n, c, thumb))| {
            json!({"name":n,"kind":"person","thumbnailRef":thumb,"credits":[{"role":"actor","characterName":c,"sortOrder":i}]})
        })
        .collect();
    Some(Entry {
        external_id: format!("{kind}/{id}"),
        preview: json!({"name":name,"subtype":subtype,"mediaType":"movie","description":v["overview"],"originalName":string(&v["original_title"]).or_else(||string(&v["original_name"])),"thumbnailRef":thumbnail,"backdropRef":backdrop,"releaseYear":integer(&v["year"]).filter(|y|(1800..=2200).contains(y)),"releaseDate":date(&v["release_date"]),"runtimeSeconds":integer(&v["runtime"]).filter(|n|(1..10000).contains(n)).map(|n|n*60),"genres":genres,"contributors":cast}),
    })
}
impl Provider {
    async fn framex_json(&mut self, path: &str) -> Result<Value> {
        let initial = FRAMEX_API_BASES.iter().position(|base| *base == self.base.as_str());
        let count = if initial.is_some() { FRAMEX_API_BASES.len() } else { 1 };
        let mut last = Failure::new("network");
        for i in 0..count {
            if i > 0 {
                let base = FRAMEX_API_BASES[(initial.unwrap() + i) % FRAMEX_API_BASES.len()];
                let url = Url::parse(base).map_err(|_| invalid())?;
                match pinned(&url, self.cookies.as_ref()).await {
                    Ok(c) => {
                        self.base = url;
                        self.client = c;
                    }
                    Err(e) => {
                        last = e;
                        continue;
                    }
                }
            }
            match self.json(path, 4).await {
                Ok(v) if v["success"] == true => return Ok(v),
                Ok(_) => return Err(invalid()),
                Err(e) if e.kind == "network" && e.status.is_none_or(|s| s >= 500) => last = e,
                Err(e) => return Err(e),
            }
        }
        Err(last)
    }
    pub(super) async fn framex_search(&mut self, q: &str, page: u32) -> Result<Page> {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("q", q)
            .finish();
        let v = self
            .framex_json(&format!("api/search?{query}&type=multi&page={page}"))
            .await?;
        Ok(Page {
            items: dedup(
                rows(&v["results"])?
                    .iter()
                    .filter_map(|r| map(&self.base, r)),
            ),
            next: (i64::from(page) < integer(&v["totalPages"]).unwrap_or(1))
                .then(|| (page + 1).to_string()),
        })
    }
    pub(super) async fn framex_page(&mut self, cursor: Option<&str>) -> Result<Page> {
        // The upstream advertises more pages than it serves through TMDb.
        const DISCOVER_PAGE_LIMIT: u32 = 500;
        let (kind, n) = cursor
            .unwrap_or("movie:1")
            .split_once(':')
            .ok_or_else(invalid)?;
        let page = n
            .parse::<u32>()
            .ok()
            .filter(|v| (1..=DISCOVER_PAGE_LIMIT).contains(v))
            .ok_or_else(invalid)?;
        if !matches!(kind, "movie" | "tv") {
            return Err(invalid());
        }
        let v = self
            .framex_json(&format!("api/discover?type={kind}&page={page}"))
            .await?;
        let total = integer(&v["totalPages"])
            .filter(|v| (1..=100000).contains(v))
            .ok_or_else(invalid)?;
        let next = if i64::from(page) < total.min(i64::from(DISCOVER_PAGE_LIMIT)) {
            Some(format!("{kind}:{}", page + 1))
        } else {
            (kind == "movie").then(|| "tv:1".into())
        };
        Page::directory(
            dedup(
                rows(&v["results"])?
                    .iter()
                    .filter_map(|r| map(&self.base, r)),
            ),
            next,
        )
    }
    pub(super) async fn framex_updates(&mut self) -> Result<Vec<Entry>> {
        let v = self.framex_json("api/home").await?;
        let mut items: Vec<_> = map(&self.base, &v["hero"]).into_iter().collect();
        for rail in v["rails"]
            .as_object()
            .into_iter()
            .flat_map(|r| r.values())
            .take(30)
        {
            items.extend(
                rail["results"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|r| map(&self.base, r)),
            )
        }
        Ok(dedup(items).into_iter().take(100).collect())
    }
    pub(super) async fn framex_detail(&mut self, e: &Entry) -> Result<Value> {
        let (kind, id) = identity(&e.external_id)?;
        let v = self
            .framex_json(&format!("api/details?id={id}&type={kind}"))
            .await?;
        let mapped = map(&self.base, &v)
            .filter(|m| identity(&m.external_id).is_ok_and(|actual| actual == (kind, id)))
            .ok_or_else(invalid)?;
        let mut item = mapped.preview;
        if kind == "movie" {
            item["units"] = json!([episode(1, 0, item["name"].as_str())]);
            return Ok(item);
        }
        let seasons = rows(&v["seasons"])?;
        if seasons.len() > 100 {
            return Err(invalid());
        }
        let mut seen = HashSet::new();
        let seasons: Vec<_> = seasons
            .iter()
            .filter_map(|season| {
                let number = integer(&season["season_number"])
                    .or_else(|| integer(&season["number"]))
                    .filter(|n| *n >= 0 && seen.insert(*n))?;
                Some((number, season))
            })
            .collect();
        let mut output = Vec::new();
        let mut count = 0;
        for batch in seasons.chunks(3) {
            let values = self
                .request_batch(
                    batch
                        .iter()
                        .map(|(n, _)| format!("api/season?id={id}&season={n}"))
                        .collect(),
                    |mut worker, path: String| async move {
                        let value = worker.framex_json(&path).await?;
                        Ok((value, worker.base))
                    },
                )
                .await?;
            for (&(n, season), (v, base)) in batch.iter().zip(values) {
                if integer(&v["season_number"]).or_else(|| integer(&v["number"])) != Some(n) {
                    if n == 0 {
                        continue;
                    }
                    return Err(invalid());
                }
                let episodes = rows(&v["episodes"])?;
                count += episodes.len();
                if count > 20000 {
                    return Err(invalid());
                }
                let mut units = Vec::new();
                let mut seen = HashSet::new();
                for (i, row) in episodes.iter().enumerate() {
                    let number = integer(&row["episode_number"])
                        .or_else(|| integer(&row["number"]))
                        .filter(|n| *n > 0)
                        .ok_or_else(invalid)?;
                    if integer(&row["season_number"]).is_some_and(|actual| actual != n) {
                        return Err(invalid());
                    }
                    if seen.insert(number) {
                        let mut unit = episode(number, i, row["name"].as_str());
                        unit["releaseDate"] = json!(date(&row["air_date"]));
                        unit["thumbnailRef"] = json!(framex_artwork(
                            &base,
                            row["still"].as_str().or_else(|| row["still_path"].as_str()),
                            "w500",
                        ));
                        units.push(unit);
                    }
                }
                let mut entry = json!({"number":n,"sortOrder":n,"units":units});
                if let Some(display_name) = string(&v["name"]).or_else(|| string(&season["name"])) {
                    entry["displayName"] = json!(display_name);
                }
                output.push(entry);
            }
        }
        item["seasons"] = json!(output);
        Ok(item)
    }
    pub async fn framex_streams(
        &mut self,
        external: &str,
        season: Option<u32>,
        episode: u32,
    ) -> Result<Vec<Value>> {
        if self.site != Site::Framex {
            return Err(invalid());
        }
        let (kind, id) = identity(external)?;
        let suffix = framex_stream_suffix(kind, season, episode)?;
        let embed = match season {
            Some(s) => format!("embed/tv/{id}/{s}/{episode}"),
            None => format!("embed/movie/{id}"),
        };
        let site = if is_framex_website_root(&self.base)
            || self.base.host_str().is_some_and(is_framex_api_host)
        {
            Url::parse(FRAMEX_WEB_BASE).map_err(|_| invalid())?
        } else {
            self.base.clone()
        };
        let player = site.join(&embed).map_err(|_| invalid())?;
        let web = super::site_player(player.clone());
        let v = match self
            .framex_json(&format!("api/stream?type={kind}&id={id}{suffix}"))
            .await
        {
            Ok(v) => v,
            Err(e) if e.kind == "challenge_or_access_denied" => {
                return Ok(vec![web]);
            }
            Err(e) if matches!(e.kind, "parse_or_storage_error" | "not_found") => Value::Null,
            Err(e) => return Err(e),
        };
        let body = stream_body(&v);
        let common = self.framex_subtitles(body, kind, id, &suffix).await;
        let mut options = stream_options(body, &common);
        if is_framex_website(&player) {
            let current = body["provider"].as_str().or_else(|| v["provider"].as_str());
            let alternates = body["alternates"].as_array().or_else(|| v["alternates"].as_array());
            let mut seen = HashSet::new();
            let advertised = alternates
                .into_iter()
                .flatten()
                .take(64)
                .filter_map(Value::as_str);
            for server in advertised
                .chain(FRAMEX_FALLBACK_SERVERS.into_iter())
                .filter(|server| {
                    valid_server(server)
                        && !current.is_some_and(|c| c.eq_ignore_ascii_case(server))
                        && seen.insert(*server)
                })
                .take(12)
            {
                let mut url = player.clone();
                url.query_pairs_mut().append_pair("server", server);
                options.push(json!({
                    "url": url.to_string(),
                    "label": server_label(server),
                    "embed": true,
                    "tracks": common
                }));
            }
        }
        options.push(web);
        Ok(options)
    }

    pub async fn framex_alternate_stream(&mut self, player: &Url) -> Result<Option<Value>> {
        if self.site != Site::Framex || !is_framex_website(player) {
            return Err(invalid());
        }
        let mut servers = player.query_pairs().filter(|(key, _)| key == "server");
        let Some((_, server)) = servers.next() else {
            return Ok(None);
        };
        if !valid_server(&server) || servers.next().is_some() {
            return Err(invalid());
        }
        let (id, season, episode) = embed_episode(player).ok_or_else(invalid)?;
        let kind = if season.is_some() { "tv" } else { "movie" };
        let suffix = framex_stream_suffix(kind, season, episode)?;
        let response = self
            .framex_json(&format!("api/stream?type={kind}&id={id}{suffix}&provider={server}"))
            .await?;
        let body = stream_body(&response);
        let selected = body["provider"].as_str().or_else(|| response["provider"].as_str());
        if !selected.is_some_and(|s| s.eq_ignore_ascii_case(&server)) {
            return Ok(None);
        }
        let common = self.framex_subtitles(body, kind, id, &suffix).await;
        Ok(stream_options(body, &common).into_iter().next())
    }

    async fn framex_subtitles(&mut self, body: &Value, kind: &str, id: u32, suffix: &str) -> Vec<Value> {
        let mut combined = Vec::new();
        if let Ok(tracks) = self
            .framex_json(&format!("api/subtitles?type={kind}&id={id}{suffix}"))
            .await
        {
            combined.extend(subtitles(&tracks));
        }
        combined.extend(subtitles(body));
        preferred_subtitles(combined)
    }
}

fn stream_body(value: &Value) -> &Value {
    value.get("detail").filter(|v| v.is_object()).unwrap_or(value)
}

fn is_decoy_bumper(url: &Url) -> bool {
    url.path().eq_ignore_ascii_case("/bumper.m3u8")
        && url.host_str().is_some_and(|host| {
            let bare = host.strip_prefix("www.").unwrap_or(host);
            is_framex_website_host(bare)
                || bare
                    .split_once('.')
                    .is_some_and(|(_, root)| is_framex_website_host(root))
        })
}

fn stream_options(body: &Value, common: &[Value]) -> Vec<Value> {
    let mut options = Vec::new();
    let mut seen = HashSet::new();
    for row in body["sources"].as_array().into_iter().flatten().take(100) {
        let Some(url) = row["url"]
            .as_str()
            .and_then(|s| Url::parse(s).ok())
            .filter(|u| {
                u.scheme() == "https" && umd_core::public_url::web_url(u) && !is_decoy_bumper(u)
            })
        else {
            continue;
        };
        let hls = matches!(row["type"].as_str(), Some("hls" | "m3u8"))
            || url.path().ends_with(".m3u8");
        let dash = matches!(row["type"].as_str(), Some("dash" | "mpd"))
            || url.path().ends_with(".mpd");
        if (!dash && !hls && row["type"] != "mp4" && !url.path().ends_with(".mp4"))
            || !seen.insert(url.clone())
        {
            continue;
        }
        let tracks = preferred_subtitles(subtitles(row).into_iter().chain(common.iter().cloned()));
        options.push(json!({
            "url": url.to_string(),
            "dash": dash,
            "tracks": tracks,
            "hls": hls,
            "referer": FRAMEX_WEB_BASE,
            "label": format!(
                "{} · {}",
                row["server"].as_str().unwrap_or("FramexTV"),
                row["quality"].as_str().unwrap_or("Auto")
            )
        }));
    }
    options
}

fn normalize_subtitle_language(raw: &str) -> String {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return "und".into();
    }
    match trimmed.as_str() {
        "eng" | "english" | "ingles" | "inglés" => "en".into(),
        "spa" | "spanish" | "espanol" | "español" | "castellano" => "es".into(),
        "latin" | "latino" | "spanish (latin america)" | "latin american spanish" => "es-419".into(),
        "european spanish" | "spanish (spain)" => "es-es".into(),
        "por" | "portuguese" | "portugues" | "português" => "pt".into(),
        "pob" | "brazilian portuguese" | "portuguese (brazil)" | "brazilian" => "pt-br".into(),
        "fre" | "fra" | "french" | "frances" | "francés" => "fr".into(),
        "ger" | "deu" | "german" | "aleman" | "alemán" => "de".into(),
        "ita" | "italian" | "italiano" => "it".into(),
        "jpn" | "japanese" | "japones" | "japonés" => "ja".into(),
        "kor" | "korean" | "coreano" => "ko".into(),
        "zho" | "chi" | "chinese" | "chino" | "mandarin" => "zh".into(),
        "ara" | "arabic" | "arabe" | "árabe" => "ar".into(),
        "rus" | "russian" | "ruso" => "ru".into(),
        "pol" | "polish" | "polaco" => "pl".into(),
        "tur" | "turkish" | "turco" => "tr".into(),
        "dut" | "nld" | "dutch" | "holandes" | "holandés" => "nl".into(),
        "ind" | "indonesian" | "indonesio" => "id".into(),
        "vie" | "vietnamese" | "vietnamita" => "vi".into(),
        "tha" | "thai" | "tailandes" | "tailandés" => "th".into(),
        "hin" | "hindi" => "hi".into(),
        "ben" | "bengali" => "bn".into(),
        "fil" | "filipino" | "tagalog" => "tl".into(),
        "heb" | "hebrew" | "hebreo" => "he".into(),
        "gre" | "ell" | "greek" | "griego" => "el".into(),
        "ces" | "cze" | "czech" | "checo" => "cs".into(),
        "ron" | "rum" | "romanian" | "rumano" => "ro".into(),
        "swe" | "swedish" | "sueco" => "sv".into(),
        "dan" | "danish" | "danes" | "danés" => "da".into(),
        "fin" | "finnish" | "fines" | "finés" => "fi".into(),
        "nor" | "norwegian" | "noruego" => "no".into(),
        "hun" | "hungarian" | "hungaro" | "húngaro" => "hu".into(),
        "ukr" | "ukrainian" | "ucraniano" => "uk".into(),
        "cat" | "catalan" | "catalán" => "ca".into(),
        "fas" | "per" | "persian" | "farsi" | "persa" => "fa".into(),
        "msa" | "may" | "malay" => "ms".into(),
        "bul" | "bulgarian" => "bg".into(),
        "hrv" | "croatian" => "hr".into(),
        "srp" | "serbian" => "sr".into(),
        "slk" | "slo" | "slovak" => "sk".into(),
        "slv" | "slovenian" => "sl".into(),
        _ => trimmed,
    }
}

fn rewrite_subtitle_url(url: Url) -> Url {
    // lola.hybrows.workers.dev returns Cloudflare HTTP 451 (error 1026);
    // route its inner subtitle URL through FramexTV's proxy with the original origin/referer.
    if url.host_str() == Some("lola.hybrows.workers.dev") {
        let mut inner = None;
        let mut origin = None;
        let mut referer = None;
        for (k, v) in url.query_pairs() {
            match k.as_ref() {
                "url" if inner.is_none() => inner = Some(v.into_owned()),
                "origin" if origin.is_none() => origin = Some(v.into_owned()),
                "ref" | "referer" if referer.is_none() => referer = Some(v.into_owned()),
                _ => {}
            }
        }
        if let Some(inner_str) = inner {
            if Url::parse(&inner_str)
                .ok()
                .is_some_and(|u| u.scheme() == "https" && umd_core::public_url::web_url(&u))
            {
                if let Ok(mut proxied) = Url::parse("https://api.framextv.app/api/proxy") {
                    {
                        let mut qp = proxied.query_pairs_mut();
                        if let Some(o) = origin {
                            qp.append_pair("origin", &o);
                        }
                        if let Some(r) = referer {
                            qp.append_pair("referer", &r);
                        }
                        qp.append_pair("url", &inner_str);
                    }
                    return proxied;
                }
            }
        }
    }
    url
}

fn subtitles(v: &Value) -> Vec<Value> {
    v["subtitles"].as_array().into_iter().flatten().take(1000).filter_map(|row| {
        let url = Url::parse(row["url"].as_str()?).ok()
            .filter(|u| u.scheme() == "https" && umd_core::public_url::web_url(u))
            .map(rewrite_subtitle_url)?;
        let raw_lang = row["lang"].as_str().or(row["language"].as_str()).map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 80).unwrap_or("und");
        let language = normalize_subtitle_language(raw_lang);
        let label = row["label"].as_str().unwrap_or(&language).chars().take(200).collect::<String>();
        Some(json!({"url":url.to_string(),"language":language,"label":label,"default":row["isDefault"]==true}))
    }).collect()
}

fn preferred_subtitles(tracks: impl IntoIterator<Item = Value>) -> Vec<Value> {
    let mut urls = HashSet::new();
    let mut languages = HashSet::new();
    let (mut first, rest): (Vec<_>, Vec<_>) = tracks.into_iter()
        .filter(|track| urls.insert(track["url"].as_str().unwrap_or_default().to_owned()))
        .partition(|track| languages.insert(track["language"].as_str().unwrap_or_default().to_owned()));
    let language_host = |track: &Value| {
        let host = track["url"].as_str().and_then(|value| Url::parse(value).ok())
            .and_then(|url| url.host_str().map(str::to_owned)).unwrap_or_default();
        (track["language"].as_str().unwrap_or_default().to_owned(), host)
    };
    // Keep an option from another subtitle host ahead of repeat releases from the same host.
    let mut hosts: HashSet<_> = first.iter().map(language_host).collect();
    let (other_hosts, mut others): (Vec<_>, Vec<_>) = rest.into_iter()
        .partition(|track| hosts.insert(language_host(track)));
    others.sort_by_key(|track| track["default"] != true);
    first.extend(other_hosts.into_iter().chain(others).take(100usize.saturating_sub(first.len())));
    first.truncate(100);
    first
}

#[cfg(test)]
#[test]
fn late_languages_survive_duplicate_subtitles() {
    let mut tracks: Vec<_> = (0..112)
        .map(|i| json!({"lang":"eng","url":format!("https://subs.example/{i}.srt")}))
        .collect();
    tracks.push(json!({"lang":"spa","url":"https://subs.example/es.srt"}));
    tracks.push(json!({"lang":"en","url":"https://other.example/en.srt"}));
    let selected = preferred_subtitles(subtitles(&json!({"subtitles":tracks})));
    assert_eq!(selected.len(), 100);
    assert_eq!(selected[0]["language"], "en");
    assert_eq!(selected[1]["language"], "es");
    assert_eq!(selected[2]["url"], "https://other.example/en.srt");
}

#[cfg(test)]
#[tokio::test]
async fn old_framex_ids_load_details_and_use_the_current_embed_origin() {
    let base = Url::parse(Site::Framex.base()).unwrap();
    let mut provider = Provider::new(Site::Framex, base, Client::new(), Duration::ZERO);
    provider.set_external_fetcher(Arc::new(|req| {
        Box::pin(async move {
            let body = match req.url.path() {
                "/api/details" => json!({"success":true,"id":"550","type":"movie","title":"Fixture"}),
                "/api/stream" if req.url.query_pairs().any(|(key, value)| key == "provider" && value == "bowler") => json!({
                    "success":true,
                    "provider":"bowler",
                    "sources":[{"url":"https://video.example/bowler.m3u8","type":"hls"}],
                    "subtitles":[{"url":"https://subs.example/bowler-es.srt","lang":"spa"}]
                }),
                "/api/stream" => json!({
                    "success":true,
                    "provider":"vidly",
                    "alternates":["bowler","bowler","vidly","bad&provider=other"],
                    "sources":[{"url":"https://video.example/main.m3u8","type":"hls"}],
                    "subtitles":[{"url":"https://subs.example/es.srt","lang":"spa"}]
                }),
                "/api/subtitles" => json!({"success":true,"subtitles":[]}),
                path => panic!("unexpected request: {path}"),
            };
            assert!(req.url.query_pairs().any(|(key, value)| key == "id" && value == "550"));
            Ok(ExternalPage {
                bytes: serde_json::to_vec(&body).unwrap(),
                final_url: req.url,
                status: 200,
                retry_after: None,
            })
        })
    }));
    let entry = Entry { external_id: "movie:550".into(), preview: json!({}) };
    assert_eq!(provider.detail(&entry).await.unwrap().name, "Fixture");
    let choices = provider.framex_streams(&entry.external_id, None, 1).await.unwrap();
    assert_eq!(choices.len(), 14);
    assert_eq!(choices[0]["referer"], FRAMEX_WEB_BASE);
    assert_eq!(choices[0]["tracks"][0]["language"], "es");
    assert_eq!(choices[1]["url"], "https://framextv.app/embed/movie/550?server=bowler");
    assert_eq!(choices[1]["label"], "Bowler");
    assert_eq!(choices[2]["url"], "https://framextv.app/embed/movie/550?server=polaris");
    assert_eq!(choices.last().unwrap()["url"], "https://framextv.app/embed/movie/550");
    let alternate = Url::parse(choices[1]["url"].as_str().unwrap()).unwrap();
    let stream = provider.framex_alternate_stream(&alternate).await.unwrap().unwrap();
    assert_eq!(stream["url"], "https://video.example/bowler.m3u8");
    assert_eq!(stream["referer"], FRAMEX_WEB_BASE);
    assert_eq!(stream["tracks"][0]["url"], "https://subs.example/bowler-es.srt");
}

#[cfg(test)]
#[test]
fn upgrades_links_from_old_framex_sites_and_keeps_the_player_route() {
    for base in [
        FRAMEX_WEB_BASE,
        "https://framextv.fun/",
        "https://framextv.xyz/",
        "https://framextv.tech/",
        "https://framextv.cc/",
        "https://framextv.pro/",
    ] {
        let root = Url::parse(base).unwrap();
        assert!(is_framex_website_root(&root));
        let url = root.join("embed/tv/1399/2/3?locale=es#player").unwrap();
        assert_eq!(
            canonical_framex_website_url(&url).unwrap().as_str(),
            "https://framextv.app/embed/tv/1399/2/3?locale=es#player",
        );
        assert_eq!(canonical_framex_embed_url(&url), canonical_framex_website_url(&url));
    }
    for host in ["https://api.framextv.cc/", "https://framextv.xyz.example/"] {
        assert!(canonical_framex_website_url(&Url::parse(host).unwrap()).is_none());
    }
    for url in [
        "https://framextv.cc/embed/tv/1399/2/0",
        "https://framextv.cc/embed/movie/0",
        "https://framextv.cc/another/page",
        "https://api.framextv.cc/embed/movie/550",
    ] {
        assert!(canonical_framex_embed_url(&Url::parse(url).unwrap()).is_none());
    }
}

#[cfg(test)]
#[tokio::test]
async fn framex_falls_back_to_embed_when_stream_api_returns_403() {
    let base = Url::parse(Site::Framex.base()).unwrap();
    let mut provider = Provider::new(Site::Framex, base, Client::new(), Duration::ZERO);
    provider.set_external_fetcher(Arc::new(|req| {
        Box::pin(async move {
            Ok(ExternalPage {
                bytes: br#"{"success":false,"error":"forbidden"}"#.to_vec(),
                final_url: req.url,
                status: 403,
                retry_after: None,
            })
        })
    }));
    let choices = provider.framex_streams("movie/550", None, 1).await.unwrap();
    assert_eq!(choices.len(), 1);
    assert_eq!(choices[0]["url"], "https://framextv.app/embed/movie/550");
}

#[cfg(test)]
#[test]
fn subtitles_normalize_language_names_and_rewrite_lola_worker() {
    let body = json!({
        "subtitles": [
            {
                "lang": "Spanish",
                "label": "Spanish",
                "url": "https://lola.hybrows.workers.dev/?origin=https%3A%2F%2Fembed.cinevu.icu&ref=https%3A%2F%2Fembed.cinevu.icu%2F&url=https%3A%2F%2Fji5341.cinvun.workers.dev%2Fsub%3Fabc"
            },
            {
                "lang": "Brazilian Portuguese",
                "label": "Portuguese (BR)",
                "url": "https://subs5.strem.io/file/1"
            }
        ]
    });
    let parsed = subtitles(&body);
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0]["language"], "es");
    let rewritten = Url::parse(parsed[0]["url"].as_str().unwrap()).unwrap();
    assert_eq!(rewritten.host_str(), Some("api.framextv.app"));
    assert_eq!(rewritten.path(), "/api/proxy");
    assert!(rewritten.query_pairs().any(|(k, v)| k == "origin" && v == "https://embed.cinevu.icu"));
    assert!(rewritten.query_pairs().any(|(k, v)| k == "referer" && v == "https://embed.cinevu.icu/"));
    assert!(rewritten.query_pairs().any(|(k, v)| k == "url" && v == "https://ji5341.cinvun.workers.dev/sub?abc"));
    assert_eq!(parsed[1]["language"], "pt-br");
}

#[cfg(test)]
#[test]
fn stream_options_rejects_framex_decoy_bumper_stream() {
    let body = json!({
        "success": true,
        "provider": "vega",
        "sources": [
            {"url": "https://edge2.framextv.app/bumper.m3u8", "quality": "1080p", "type": "hls", "server": "Vega · Alpha"}
        ]
    });
    assert!(stream_options(&body, &[]).is_empty());
}

#[cfg(test)]
#[tokio::test]
#[ignore = "consulta el extractor público en vivo de FramexTV"]
async fn framex_live_stream_returns_playable_hls() {
    let mut provider = Provider::open(Site::Framex).await.unwrap();
    let movie = provider.framex_streams("movie/550", None, 1).await.unwrap();
    assert!(
        movie
            .iter()
            .any(|s| s["hls"] == true && !s["url"].as_str().unwrap_or_default().ends_with("/bumper.m3u8")),
        "expected direct non-bumper HLS source from FramexTV movie stream, got: {movie:?}"
    );
    let tv = provider.framex_streams("tv/1399", Some(1), 1).await.unwrap();
    assert!(
        tv.iter()
            .any(|s| s["hls"] == true && !s["url"].as_str().unwrap_or_default().ends_with("/bumper.m3u8")),
        "expected direct non-bumper HLS source from FramexTV tv stream, got: {tv:?}"
    );
}
