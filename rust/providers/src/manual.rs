use super::*;
use dom_query::Document;

#[derive(Clone, Debug, Default)]
pub struct ScrapedPage {
    /// Set when the visited URL itself is a title detail (or episode) page.
    pub title: Option<Entry>,
    /// Title cards discovered on a directory, search, category, or home page.
    pub listed: Vec<Entry>,
}

impl ScrapedPage {
    pub fn is_empty(&self) -> bool {
        self.title.is_none() && self.listed.is_empty()
    }
}

impl Site {
    pub fn id(self) -> &'static str {
        match self {
            Self::Jk => "jkanime",
            Self::Doramas => "doramasflix",
            Self::Manhwa => "manhwaweb",
            Self::Olympus => "olympusxyz",
            Self::AnimeTmo => "animetmo",
            Self::Framex => "framextv",
            Self::Cinema(Cinema::PelisPlus) => "pelisplus",
            Self::Cinema(Cinema::TioPlus) => "pelisplus-to",
            Self::Cinema(Cinema::Pelisflix) => "pelisflix-hd",
            Self::Cinema(Cinema::Poseidon) => "poseidon-hd2",
            Self::Cinema(Cinema::Seriesflix) => "seriesflix",
            Self::AnimeAv1 => "animeav1",
            Self::Manga(Manga::Leer) => "leercapitulo",
            Self::Manga(Manga::Zona) => "zonatmo",
            Self::Manga(Manga::Uchuujin) => "uchuujinmangas",
        }
    }

    pub fn from_host(host: &str) -> Option<Self> {
        let lower = host.trim().to_ascii_lowercase();
        let bare = lower.strip_prefix("www.").unwrap_or(&lower);
        match bare {
            "jkanime.net" => Some(Self::Jk),
            "doramasflix.in" => Some(Self::Doramas),
            "manhwaweb.com" => Some(Self::Manhwa),
            "olympusxyz.com" => Some(Self::Olympus),
            "animetmo.com" => Some(Self::AnimeTmo),
            "framextv.xyz" | "framextv.tech" | "framextv.cc" | "api.framextv.tech"
            | "api.framextv.xyz" | "api.framextv.cc" => Some(Self::Framex),
            "pelisplus.autos" => Some(Self::Cinema(Cinema::PelisPlus)),
            "tioplus.app" | "pelisplus.to" => Some(Self::Cinema(Cinema::TioPlus)),
            "pelisflixhd.love" => Some(Self::Cinema(Cinema::Pelisflix)),
            "poseidonhd2.co" => Some(Self::Cinema(Cinema::Poseidon)),
            "seriesflixhd.cfd" | "seriesflixhd.boats" | "seriesflixhd.pw" => {
                Some(Self::Cinema(Cinema::Seriesflix))
            }
            "animeav1.com" => Some(Self::AnimeAv1),
            "leercapitulo.co" => Some(Self::Manga(Manga::Leer)),
            "zonatmo.org" | "zonatmo.com" => Some(Self::Manga(Manga::Zona)),
            "uchuujinmangas.com" => Some(Self::Manga(Manga::Uchuujin)),
            _ => None,
        }
    }
}

const JK_RESERVED: &[&str] = &[
    "directorio",
    "horario",
    "top",
    "buscar",
    "genero",
    "letra",
    "animes",
    "peliculas",
    "ovas",
    "especiales",
    "estrenos",
    "ultimos",
    "en-emision",
    "usuario",
    "login",
    "register",
    "ajax",
    "cdn-cgi",
    "noticias",
    "calendario",
];

fn clean_text(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn page_title(doc: &Document, fallback: &str) -> String {
    for sel in ["h1.element-title", ".anime_info h1", ".anime_info h3", "h1"] {
        let text = clean_text(&doc.select(sel).first().text());
        if !text.is_empty() {
            return text;
        }
    }
    if let Some(og) = doc
        .select("meta[property='og:title']")
        .attr("content")
        .map(|s| clean_text(&s))
        .filter(|s| !s.is_empty())
    {
        return og;
    }
    let title = clean_text(&doc.select("title").first().text());
    if !title.is_empty() {
        return title;
    }
    fallback.replace('-', " ")
}

fn page_thumb(base: &Url, doc: &Document) -> Option<String> {
    let raw = doc
        .select("meta[property='og:image']")
        .attr("content")
        .map(|s| s.to_string());
    artwork_url(base, raw.as_deref())
}

fn link_label(a: &dom_query::Selection<'_>, fallback: &str) -> String {
    let heading = clean_text(&a.select("h1,h2,h3,h4,h5,.title,.card-title,.tt").first().text());
    if !heading.is_empty() {
        return heading;
    }
    if let Some(alt) = a
        .select("img")
        .attr("alt")
        .map(|s| clean_text(&s))
        .filter(|s| !s.is_empty())
    {
        return alt;
    }
    if let Some(title) = a
        .attr("title")
        .map(|s| clean_text(&s))
        .filter(|s| !s.is_empty())
    {
        return title;
    }
    let text = clean_text(&a.text());
    if !text.is_empty() {
        return text;
    }
    fallback.replace('-', " ")
}

fn link_thumb(base: &Url, a: &dom_query::Selection<'_>) -> Option<String> {
    let img = a.select("img").first();
    let raw = img
        .attr("data-src")
        .or_else(|| img.attr("src"))
        .map(|s| s.to_string());
    artwork_url(base, raw.as_deref())
}

fn framex_id_from_url(url: &Url) -> Option<String> {
    if Site::from_host(url.host_str()?) != Some(Site::Framex) {
        return None;
    }
    let mut parts = url.path().trim_matches('/').split('/');
    let mut route = parts.next()?;
    if route == "embed" {
        route = parts.next()?;
    }
    let kind = match route {
        "movie" | "pelicula" => Some("movie"),
        "tv" | "serie" | "series" => Some("tv"),
        _ => None,
    };
    if let Some((kind, id)) = kind.zip(parts.next()) {
        if let Some(external) = canonical_framex_id(&format!("{kind}/{id}")) {
            return Some(external);
        }
    }
    let mut id = None;
    let mut kind = None;
    for (k, v) in url.query_pairs() {
        if k == "id" {
            id = Some(v.into_owned());
        } else if k == "type" && matches!(v.as_ref(), "movie" | "tv") {
            kind = Some(v.into_owned());
        }
    }
    match (kind, id) {
        (Some(k), Some(n)) => canonical_framex_id(&format!("{k}/{n}")),
        _ => None,
    }
}

pub(crate) fn inspect_html(site: Site, base: &Url, url: &Url, html: &str) -> ScrapedPage {
    let doc = Document::from(html);
    let mut out = ScrapedPage::default();

    match site {
        Site::Manga(manga) => {
            if let Some(id) = manga.id(url.path()) {
                let name = page_title(&doc, id);
                let thumb = page_thumb(base, &doc);
                out.title = Some(manga.entry(id, &name, thumb, None));
            }
            out.listed = manga.titles(base, &doc);
        }
        Site::Cinema(cinema) => {
            let path = url.path().trim_start_matches('/');
            if let Some(sub) = cinema::kind(path) {
                let external = if cinema == Cinema::PelisPlus {
                    path.trim_end_matches('/')
                } else {
                    path
                };
                let name = cinema::clean_card_title(&page_title(&doc, external));
                let thumb = page_thumb(base, &doc);
                out.title = Some(Entry {
                    external_id: external.to_owned(),
                    preview: json!({
                        "mediaType": "movie",
                        "subtype": sub,
                        "name": name,
                        "originalLanguage": "es",
                        "thumbnailRef": thumb
                    }),
                });
            }
            let links = cinema::links(base, &doc);
            out.listed = cinema::cards(&links, cinema);
        }
        Site::Jk => {
            let parts: Vec<_> = url
                .path()
                .trim_matches('/')
                .split('/')
                .filter(|s| !s.is_empty())
                .collect();
            let detail_slug = match parts.as_slice() {
                [slug]
                    if segment(slug, 300)
                        && !JK_RESERVED.contains(&slug.to_ascii_lowercase().as_str())
                        && (!doc.select(".anime_info, .anime__details__widget, #episodes-content").is_empty()) =>
                {
                    Some(*slug)
                }
                [slug, ep]
                    if segment(slug, 300)
                        && !JK_RESERVED.contains(&slug.to_ascii_lowercase().as_str())
                        && jk::parse_jk_episode(ep).is_some() =>
                {
                    Some(*slug)
                }
                _ => None,
            };
            if let Some(slug) = detail_slug {
                let name = page_title(&doc, slug);
                let thumb = page_thumb(base, &doc);
                out.title = jk::card(base, &json!({"slug": slug, "title": name, "image": thumb}));
            }
            let mut listed = jk::links(base, &doc, false);
            if listed.is_empty() {
                listed = jk::links(base, &doc, true);
            }
            out.listed = listed;
        }
        Site::AnimeAv1 => {
            if let Some(slug) = url.path().trim_matches('/').strip_prefix("media/") {
                if av1::slug(slug) {
                    let name = page_title(&doc, slug);
                    let thumb = page_thumb(base, &doc);
                    out.title = Some(Entry {
                        external_id: slug.to_owned(),
                        preview: json!({
                            "name": name,
                            "mediaType": "movie",
                            "subtype": "anime_series",
                            "thumbnailRef": thumb,
                            "categories": ["Anime"]
                        }),
                    });
                }
            }
            out.listed = dedup(doc.select("a[href]").iter().filter_map(|a| {
                let href = base.join(&a.attr("href")?).ok()?;
                if href.origin() != base.origin() {
                    return None;
                }
                let slug = href.path().trim_matches('/').strip_prefix("media/")?;
                if !av1::slug(slug) {
                    return None;
                }
                let name = link_label(&a, slug);
                let thumb = link_thumb(base, &a);
                Some(Entry {
                    external_id: slug.to_owned(),
                    preview: json!({
                        "name": name,
                        "mediaType": "movie",
                        "subtype": "anime_series",
                        "thumbnailRef": thumb,
                        "categories": ["Anime"]
                    }),
                })
            }));
        }
        Site::Doramas => {
            let path = url.path().trim_matches('/');
            let name = page_title(&doc, path);
            let thumb = page_thumb(base, &doc);
            out.title = doramas_public::preview(path, &name, thumb);
            out.listed = doramas_public::cards(base, html);
        }
        Site::Manhwa => {
            if let Some(id) = url.path().trim_matches('/').strip_prefix("manhwa/") {
                if manhwa::identifier(id) {
                    let name = page_title(&doc, id);
                    let thumb = page_thumb(base, &doc);
                    out.title = Some(Entry {
                        external_id: id.to_owned(),
                        preview: json!({
                            "name": name,
                            "mediaType": "book",
                            "subtype": "manga",
                            "thumbnailRef": thumb,
                            "categories": ["Manga"]
                        }),
                    });
                }
            }
            out.listed = dedup(doc.select("a[href]").iter().filter_map(|a| {
                let href = base.join(&a.attr("href")?).ok()?;
                if href.origin() != base.origin() {
                    return None;
                }
                let id = href.path().trim_matches('/').strip_prefix("manhwa/")?;
                if !manhwa::identifier(id) {
                    return None;
                }
                let name = link_label(&a, id);
                let thumb = link_thumb(base, &a);
                Some(Entry {
                    external_id: id.to_owned(),
                    preview: json!({
                        "name": name,
                        "mediaType": "book",
                        "subtype": "manga",
                        "thumbnailRef": thumb,
                        "categories": ["Manga"]
                    }),
                })
            }));
        }
        Site::Olympus => {
            if let Some(slug) = url.path().trim_matches('/').strip_prefix("series/comic-") {
                if segment(slug, 240) {
                    let name = page_title(&doc, slug);
                    let thumb = page_thumb(base, &doc);
                    out.title = Some(indexed::book(slug, &name, thumb));
                }
            }
            out.listed = dedup(doc.select("a[href]").iter().filter_map(|a| {
                let href = base.join(&a.attr("href")?).ok()?;
                if href.origin() != base.origin() {
                    return None;
                }
                let slug = href
                    .path()
                    .trim_matches('/')
                    .strip_prefix("series/comic-")?;
                if !segment(slug, 240) {
                    return None;
                }
                let name = link_label(&a, slug);
                let thumb = link_thumb(base, &a);
                Some(indexed::book(slug, &name, thumb))
            }));
        }
        Site::Framex => {
            if let Some(ext_id) = framex_id_from_url(url) {
                let sub = if ext_id.starts_with("movie/") {
                    "movie"
                } else {
                    "series"
                };
                let name = page_title(&doc, &ext_id);
                let thumb = page_thumb(base, &doc);
                out.title = Some(Entry {
                    external_id: ext_id,
                    preview: json!({
                        "name": name,
                        "mediaType": "movie",
                        "subtype": sub,
                        "thumbnailRef": thumb
                    }),
                });
            }
            out.listed = dedup(doc.select("a[href]").iter().filter_map(|a| {
                let href = base.join(&a.attr("href")?).ok()?;
                let ext_id = framex_id_from_url(&href)?;
                let sub = if ext_id.starts_with("movie/") {
                    "movie"
                } else {
                    "series"
                };
                let name = link_label(&a, &ext_id);
                let thumb = link_thumb(base, &a);
                Some(Entry {
                    external_id: ext_id,
                    preview: json!({
                        "name": name,
                        "mediaType": "movie",
                        "subtype": sub,
                        "thumbnailRef": thumb
                    }),
                })
            }));
        }
        Site::AnimeTmo => {}
    }

    if let Some(ref title) = out.title {
        out.listed.retain(|e| e.external_id != title.external_id);
    }
    out
}

impl Provider {
    pub async fn inspect_page(&mut self, url: &Url, html: &str) -> Result<ScrapedPage> {
        if self.site != Site::AnimeTmo {
            return Ok(inspect_html(self.site, &self.base, url, html));
        }
        let slug_from_path = |path: &str| -> Option<String> {
            let parts: Vec<_> = path.trim_matches('/').split('/').collect();
            match parts.as_slice() {
                ["anime", slug] | ["ver", slug, _] if segment(slug, 200) => {
                    Some((*slug).to_owned())
                }
                _ => None,
            }
        };
        let current_slug = slug_from_path(url.path());
        let page_slugs = {
            let doc = Document::from(html);
            let mut slugs = Vec::new();
            let mut seen = HashSet::new();
            for a in doc.select("a[href]").iter() {
                let Some(href) = a.attr("href").and_then(|s| self.base.join(&s).ok()) else {
                    continue;
                };
                if href.origin() != self.base.origin() {
                    continue;
                }
                if let Some(slug) = slug_from_path(href.path()) {
                    if seen.insert(slug.clone()) {
                        slugs.push(slug);
                    }
                }
            }
            slugs
        };
        if current_slug.is_none() && page_slugs.is_empty() {
            return Ok(ScrapedPage::default());
        }
        let entries = self.index().await?;
        let lookup = |slug: &str| -> Option<Entry> {
            entries
                .iter()
                .find(|c| {
                    c.external_id
                        .split_once('/')
                        .is_some_and(|(_, s)| s.eq_ignore_ascii_case(slug))
                })
                .map(indexed::CompactEntry::entry)
        };
        let mut out = ScrapedPage::default();
        if let Some(slug) = current_slug {
            out.title = lookup(&slug);
        }
        out.listed = dedup(page_slugs.iter().filter_map(|slug| lookup(slug)));
        if let Some(ref title) = out.title {
            out.listed.retain(|e| e.external_id != title.external_id);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_sites_from_canonical_and_mirror_hosts() {
        assert_eq!(Site::from_host("zonatmo.org"), Some(Site::Manga(Manga::Zona)));
        assert_eq!(Site::from_host("www.zonatmo.com"), Some(Site::Manga(Manga::Zona)));
        assert_eq!(Site::from_host("www.leercapitulo.co"), Some(Site::Manga(Manga::Leer)));
        assert_eq!(Site::from_host("jkanime.net"), Some(Site::Jk));
        assert_eq!(Site::from_host("animeav1.com"), Some(Site::AnimeAv1));
        assert_eq!(Site::from_host("framextv.xyz"), Some(Site::Framex));
        assert_eq!(Site::from_host("example.com"), None);
    }

    #[test]
    fn framex_webview_uses_the_same_ids_as_the_api() {
        let base = Url::parse(FRAMEX_WEB_BASE).unwrap();
        let url = base.join("embed/movie/550").unwrap();
        let page = inspect_html(
            Site::Framex,
            &base,
            &url,
            "<h1>Movie</h1><a href='/tv/1399'>Series</a><a href='https://other.example/movie/9'>External</a>",
        );
        let title = page.title.unwrap();
        assert_eq!(title.external_id, "movie/550");
        assert_eq!(title.preview["subtype"], "movie");
        assert_eq!(page.listed.len(), 1);
        assert_eq!(page.listed[0].external_id, "tv/1399");
    }

    #[test]
    fn inspects_zona_listing_and_detail_pages() {
        let base = Url::parse("https://zonatmo.org/").unwrap();
        let list_url = Url::parse("https://zonatmo.org/library?page=3").unwrap();
        let list_html = r#"
            <html><body>
              <a href="/library/manga/12345/one-piece"><h4>One Piece</h4></a>
              <a href="/library/manhwa/67890/solo-leveling"><h4>Solo Leveling</h4></a>
            </body></html>"#;
        let page = inspect_html(Site::Manga(Manga::Zona), &base, &list_url, list_html);
        assert!(page.title.is_none());
        assert_eq!(page.listed.len(), 2);
        assert_eq!(page.listed[0].external_id, "manga/12345/one-piece");

        let detail_url = Url::parse("https://zonatmo.org/library/manga/12345/one-piece").unwrap();
        let detail_html = r#"<html><body><h1 class="element-title">One Piece</h1></body></html>"#;
        let detail = inspect_html(Site::Manga(Manga::Zona), &base, &detail_url, detail_html);
        assert_eq!(
            detail.title.as_ref().map(|e| e.external_id.as_str()),
            Some("manga/12345/one-piece")
        );
    }

    #[test]
    fn inspects_jkanime_detail_and_episode_urls() {
        let base = Url::parse("https://jkanime.net/").unwrap();
        let detail_url = Url::parse("https://jkanime.net/naruto/").unwrap();
        let detail_html = r#"<html><body><div class="anime_info"><h1>Naruto</h1></div></body></html>"#;
        let detail = inspect_html(Site::Jk, &base, &detail_url, detail_html);
        assert_eq!(detail.title.as_ref().map(|e| e.external_id.as_str()), Some("naruto"));

        let dir_url = Url::parse("https://jkanime.net/directorio?p=4").unwrap();
        let dir_html = r#"<html><body>
            <a href="https://jkanime.net/bleach/"><div class="d-thumb"></div><h5 class="card-title">Bleach</h5></a>
        </body></html>"#;
        let dir = inspect_html(Site::Jk, &base, &dir_url, dir_html);
        assert!(dir.title.is_none());
        assert_eq!(dir.listed.len(), 1);
        assert_eq!(dir.listed[0].external_id, "bleach");
    }

    #[test]
    fn inspects_animeav1_spa_listing_and_detail() {
        let base = Url::parse("https://animeav1.com/").unwrap();
        let url = Url::parse("https://animeav1.com/catalogo?page=2").unwrap();
        let html = r#"<html><body>
            <a href="/media/frieren"><h3>Frieren</h3></a>
            <a href="/media/dandadan"><h3>Dandadan</h3></a>
        </body></html>"#;
        let page = inspect_html(Site::AnimeAv1, &base, &url, html);
        assert!(page.title.is_none());
        assert_eq!(page.listed.len(), 2);
        assert_eq!(page.listed[0].external_id, "frieren");
    }
}
