use super::*;
use dom_query::Document;
use std::collections::{BTreeMap, HashSet};

// URLs are read from the same public sitemaps the website advertises in robots.txt.
// Associate an episode only when the complete series slug and both coordinates match.
pub(super) type Episodes = BTreeMap<String, BTreeMap<u32, BTreeMap<String, Option<Box<str>>>>>;

const MAX_EPISODE_SITEMAPS: usize = 16;
const MAX_SITEMAP_BYTES: usize = 8 << 20;
const MAX_TOTAL_SITEMAP_BYTES: usize = 64 << 20;

pub(crate) fn unescape_xml(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_owned();
    }
    raw.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

pub(crate) fn parse_episode_coords(route: &str) -> Option<(&str, u32, String)> {
    let (slug, coords) = route.rsplit_once('-')?;
    let (s, n) = coords.split_once('x').or_else(|| coords.split_once('X'))?;
    let season = s.parse::<u32>().ok()?;
    let canon = canonical_number(n);
    if canon.is_empty()
        || canon.len() > 16
        || !canon.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        || !canon
            .parse::<f64>()
            .is_ok_and(|v| v.is_finite() && (0.0..=100_000.0).contains(&v))
    {
        return None;
    }
    if !segment(slug, 512) {
        return None;
    }
    Some((slug, season, canon))
}

pub(crate) fn locations<'a>(base: &Url, xml: &'a str) -> impl Iterator<Item = Url> + 'a {
    let origin = base.origin();
    xml.split("<loc>").skip(1).filter_map(move |s| {
        let text = unescape_xml(s.split_once("</loc>")?.0.trim());
        Url::parse(&text)
            .ok()
            .filter(|u| u.origin() == origin && u.query().is_none() && u.fragment().is_none())
    })
}

pub(super) fn preview(path: &str, name: &str, thumb: Option<String>) -> Option<Entry> {
    let (section, slug) = path.split_once('/')?;
    if !segment(slug, 512) || name.trim().is_empty() {
        return None;
    }
    let sub = match section {
        "doramas-online" => "series",
        "peliculas-online" => "movie",
        _ => return None,
    };
    Some(Entry {
        external_id: path.into(),
        preview: json!({
            "name": name.trim(),
            "mediaType": "movie",
            "subtype": sub,
            "thumbnailRef": thumb
        }),
    })
}

pub(super) fn cards(base: &Url, html: &str) -> Vec<Entry> {
    let doc = Document::from(html);
    let read_card = |a: dom_query::Selection<'_>| {
        let url = base
            .join(&a.attr("href")?)
            .ok()
            .filter(|u| u.origin() == base.origin())?;
        let path = url.path().trim_matches('/');
        let img = a.select("img").first();
        let name = img
            .attr("alt")
            .or_else(|| a.attr("title"))
            .map(|s| s.to_string())
            .unwrap_or_else(|| a.text().trim().to_string());
        let raw_thumb = img
            .attr("data-src")
            .or_else(|| img.attr("src"))
            .map(|s| s.to_string());
        let thumb = artwork_url(base, raw_thumb.as_deref());
        preview(path, &name, thumb)
    };
    let main = dedup(doc.select("main a[href]").iter().filter_map(read_card));
    if !main.is_empty() {
        return main;
    }
    dedup(doc.select("a[href]").iter().filter_map(read_card))
}

impl Provider {
    pub(super) fn public_doramas(&self) -> bool {
        self.base.host_str() == Some("doramasflix.in")
            && std::env::var("UMD_DORAMASFLIX_PLATFORM_KEY").map_or(true, |s| s.trim().is_empty())
    }
    pub(super) async fn public_doramas_page(&mut self, section: &str, page: u32) -> Result<Page> {
        let (file, prefix) = match section {
            "series" => ("doramas", "doramas-online/"),
            "movies" => ("movies", "peliculas-online/"),
            _ => return Err(invalid()),
        };
        if !self.doramas_dirs.contains_key(section) {
            let xml = String::from_utf8(
                self.bytes(
                    &format!("sitemaps/{file}.xml"),
                    "application/xml",
                    MAX_SITEMAP_BYTES,
                )
                .await?,
            )
            .map_err(|_| invalid())?;
            let items = dedup(locations(&self.base, &xml).filter_map(|url| {
                let path = url.path().trim_matches('/');
                let slug = path.strip_prefix(prefix)?;
                preview(path, &slug.replace('-', " "), None)
            }));
            if items.is_empty() {
                return Err(invalid());
            }
            self.doramas_dirs.insert(section.into(), items);
        }
        let items = &self.doramas_dirs[section];
        let offset = (page as usize - 1) * 50;
        let slice = items.get(offset..).ok_or_else(invalid)?;
        let next = if slice.len() > 50 {
            Some(format!("{section}:{}", page + 1))
        } else {
            (section == "series").then(|| "movies:1".into())
        };
        Page::directory(slice.iter().take(50).cloned().collect(), next)
    }
    pub(super) async fn public_doramas_cards(&mut self, route: &str) -> Result<Vec<Entry>> {
        let html = self.html(route).await?;
        Ok(cards(&self.base, &html))
    }
    async fn public_episodes(&mut self) -> Result<&Episodes> {
        if self.doramas_eps.is_none() {
            let index = String::from_utf8(
                self.bytes("sitemap.xml", "application/xml", 1 << 20)
                    .await?,
            )
            .map_err(|_| invalid())?;
            let maps: Vec<_> = locations(&self.base, &index)
                .filter(|u| {
                    u.path()
                        .strip_prefix("/sitemaps/episodes-")
                        .and_then(|p| p.strip_suffix(".xml"))
                        .is_some_and(|n| n.parse::<u32>().is_ok())
                })
                .take(MAX_EPISODE_SITEMAPS)
                .collect();
            if maps.is_empty() {
                return Err(invalid());
            }
            let mut series = Episodes::new();
            let mut count = 0usize;
            let mut total_bytes = 0usize;
            for map in maps {
                let remaining = MAX_TOTAL_SITEMAP_BYTES.saturating_sub(total_bytes);
                if remaining == 0 {
                    break;
                }
                let limit = remaining.min(MAX_SITEMAP_BYTES);
                let raw = self.bytes(map.as_str(), "application/xml", limit).await?;
                total_bytes += raw.len();
                let xml = String::from_utf8(raw).map_err(|_| invalid())?;
                for url in locations(&self.base, &xml) {
                    let Some(route) = url.path().strip_prefix("/episodios/") else {
                        continue;
                    };
                    let Some((slug, s, n)) = parse_episode_coords(route) else {
                        continue;
                    };
                    count += 1;
                    if count > 500000 {
                        return Err(invalid());
                    }
                    let custom_route = (route != format!("{slug}-{s}x{n}")).then(|| route.into());
                    series
                        .entry(slug.into())
                        .or_default()
                        .entry(s)
                        .or_default()
                        .insert(n, custom_route);
                }
            }
            if series.is_empty() {
                return Err(invalid());
            }
            self.doramas_eps = Some(series);
        }
        self.doramas_eps.as_ref().ok_or_else(invalid)
    }
    pub(super) async fn public_seasons(&mut self, slug: &str) -> Result<Vec<Value>> {
        Ok(self
            .public_episodes()
            .await?
            .get(slug)
            .into_iter()
            .flat_map(|seasons| seasons.iter())
            .map(|(s, rows)| {
                let mut nums: Vec<&String> = rows.keys().collect();
                nums.sort_by(|a, b| {
                    let num = |v: &str| {
                        v.parse::<f64>()
                            .ok()
                            .filter(|x| x.is_finite())
                            .unwrap_or(f64::INFINITY)
                    };
                    num(a).total_cmp(&num(b)).then_with(|| a.cmp(b))
                });
                let units: Vec<_> = nums
                    .into_iter()
                    .enumerate()
                    .map(|(i, n)| episode(n, i, None))
                    .collect();
                json!({"number":s,"sortOrder":s,"displayName":format!("Temporada {s}"),"units":units})
            })
            .collect())
    }
    pub(super) async fn public_dorama_episode(
        &mut self,
        slug: &str,
        season: u32,
        n: &str,
    ) -> Result<Vec<Value>> {
        let key = canonical_number(n);
        if key.is_empty() {
            return Err(invalid());
        }
        let route = self
            .public_episodes()
            .await?
            .get(slug)
            .and_then(|s| s.get(&season))
            .and_then(|e| e.get(&key))
            .ok_or_else(invalid)?
            .as_deref()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{slug}-{season}x{key}"));
        self.public_video(&format!("episodios/{route}")).await
    }
}

pub(super) fn flight_video_links(base: &Url, html: &str) -> Vec<Value> {
    let doc = Document::from(html);
    let mut flight = String::new();
    for script in doc.select("script:not([src])").iter() {
        let raw = script.text();
        let Some(payload) = raw
            .trim()
            .trim_end_matches(';')
            .strip_prefix("self.__next_f.push(")
            .and_then(|s| s.strip_suffix(')'))
        else {
            continue;
        };
        if let Ok((1, chunk)) = serde_json::from_str::<(u8, String)>(payload) {
            flight.push_str(&chunk);
        }
    }
    let records: Vec<_> = flight
        .lines()
        .filter_map(|line| {
            let (id, row) = line.split_once(':')?;
            if id.is_empty()
                || !id.bytes().all(|b| b.is_ascii_hexdigit())
                || !["\"initialLinks\"", "\"listServers\"", "\"listLanguages\""]
                    .iter()
                    .any(|key| row.contains(key))
            {
                return None;
            }
            let mut value: Value = serde_json::from_str(row).ok()?;
            let frame = value.as_array_mut()?;
            if frame.first()?.as_str() != Some("$") {
                return None;
            }
            let props = frame.get_mut(3)?;
            props.is_object().then(|| props.take())
        })
        .collect();
    let names = |key: &str| -> BTreeMap<String, &str> {
        records
            .iter()
            .flat_map(|props| props["data"][key].as_array().into_iter().flatten())
            .filter_map(|row| Some((string(&row["code_flix"])?, row["name"].as_str()?)))
            .collect()
    };
    let servers = names("listServers");
    let languages = names("listLanguages");
    let mut seen = HashSet::new();
    let address = |raw: &str| {
        let raw = raw.trim();
        (raw.starts_with("https://") || raw.starts_with('/')).then_some(())?;
        base.join(raw)
            .ok()
            .filter(|u| u.scheme() == "https" && umd_core::public_url::web_url(u))
    };
    records.iter().flat_map(|props| props["initialLinks"].as_array().into_iter().flatten())
        .filter_map(|link| {
            let url = address(link["link"].as_str()?)?;
            if !seen.insert(url.clone()) {
                return None;
            }
            let name = string(&link["server"]).and_then(|id| servers.get(&id).copied()).unwrap_or("Servidor");
            let label = match string(&link["lang"]).and_then(|id| languages.get(&id).copied()) {
                Some(language) => format!("{name} · {language}"),
                None => name.into(),
            };
            let tracks: Vec<_> = link["subtitles"].as_array().into_iter().flatten().take(32).filter_map(|sub| {
                let url = address(sub["origin"].as_str()?)?;
                Some(json!({"url":url.as_str(), "language":sub["language_code"], "label":sub["label"]}))
            }).collect();
            let hls = url.path().ends_with(".m3u8");
            Some(json!({"url":url.as_str(), "embed":!hls && !url.path().ends_with(".mp4"), "hls":hls,
                "label":label, "tracks":tracks}))
        }).take(100).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_recent_cards_when_main_contains_only_navigation_and_episodes() {
        let base = Url::parse("https://doramasflix.in/").unwrap();
        let html = r#"
            <main><a href="/buscar">Buscar</a><a href="/episodios/serie-1x1">Episodio</a></main>
            <section><article><a href="/doramas-online/serie"><img alt="Serie"></a></article></section>
        "#;
        let entries = cards(&base, html);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].external_id, "doramas-online/serie");
        assert_eq!(entries[0].preview["name"], "Serie");
    }

    #[test]
    fn reads_server_links_from_split_flight_records() {
        let data = json!(["$", "$L1", null, {"data":{
            "listLanguages":[{"code_flix":"38","name":"Latino"}],
            "listServers":[{"code_flix":"1230","name":"Voe"}]
        }}]);
        let episode = json!(["$", "$L2", null, {"initialLinks":[
            {"server":"1230","lang":"38","link":"https://embedshortener.co/e/test"},
            {"server":"1230","lang":"38","link":"https://embedshortener.co/e/test"},
            {"link":"https://127.0.0.1/e/invalid"},
            {"link":"$L8"}
        ]}]);
        let first = format!("a:{data}\nb:");
        let second = format!("{episode}\n");
        let html = format!("<script>self.__next_f.push({})</script><script>self.__next_f.push({})</script>",
            json!([1,first]), json!([1,second]));
        let base = Url::parse("https://doramasflix.in/episodios/test-1x1").unwrap();
        let sources = flight_video_links(&base, &html);
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0]["url"], "https://embedshortener.co/e/test");
        assert_eq!(sources[0]["label"], "Voe · Latino");
        assert_eq!(sources[0]["embed"], true);
    }
}
