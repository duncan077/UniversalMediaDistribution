use crate::{Error, Result};
use rusqlite::{params, Connection};
use serde::Deserialize;
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use url::Url;
use uuid::Uuid;

pub const CATALOG_THUMBNAIL_PREFIX: &str = "/api/v1/catalog/thumbnails/";
pub const CATALOG_THUMBNAIL_IMAGES: &str = "thumbnailImages";
pub const MAX_PORTABLE_THUMBNAIL_BYTES: usize = 8 << 10;
pub const PORTABLE_THUMBNAIL_DIMENSIONS: (u32, u32) = (192, 288);

// These keys are present in libraries that saved a CDN URL before the provider
// artwork was rejected. Such URLs can still be served by browser or CDN cache.
fn cached_placeholder(path: &str) -> bool {
    let Some(file) = path
        .strip_prefix(CATALOG_THUMBNAIL_PREFIX)
        .and_then(|route| route.split_once('/').map(|(_, file)| file))
    else {
        return false;
    };
    matches!(
        file,
        "cc73e153e0b3c9947ce94499c9f634d37b5e47c5a0a1127052a4c0d1bc8ecf78.jpg"
            | "1317d88ddccc05118652e2a660eab62bb448bbe26bb91ab90370d35791cc7439.jpg"
            | "eb2f6dd28a8d3ea593a4d5bb130007fbc58a977ec51916acfa847d46ee65397f.jpg"
            | "b43b16bc199761230dca782c252d7ebed8b95cb2a3f860acc891533eb6a3cc9b.jpg"
    )
}

pub(crate) fn placeholder_artwork_field(key: &str, value: &serde_json::Value) -> bool {
    matches!(key, "thumbnailRef" | "backdropRef") && value.as_str().is_some_and(placeholder_ref)
}

fn placeholder_ref(raw: &str) -> bool {
    let raw = raw.trim();
    if let Ok(url) = Url::parse(raw) {
        return is_provider_artwork_placeholder(&url);
    }
    cached_placeholder(raw.split(['?', '#']).next().unwrap_or(raw))
}

pub fn is_provider_artwork_placeholder(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.strip_prefix("www.").unwrap_or(host);
    let path = url.path();
    if cached_placeholder(path) {
        return true;
    }
    if matches!(
        host.strip_prefix("s.").unwrap_or(host),
        "seriesflixhd.cfd" | "seriesflixhd.boats" | "seriesflixhd.pw"
    ) {
        return path.eq_ignore_ascii_case("/series/imgs/seriesflixl.png");
    }
    if host == "animetmo.com" {
        return path
            .rsplit('/')
            .next()
            .is_some_and(|name| name.eq_ignore_ascii_case("animetmo-banner.jpg"));
    }
    if matches!(host, "pelisflixhd.love" | "s.pelisflixhd.love") {
        return path.eq_ignore_ascii_case("/plusdes/image/cover.jpg");
    }
    matches!(host, "zonatmo.org" | "zonatmo.com" | "otakuteca.com")
        && path == "/storage/proxy/64679284f7b1c1e6af53c4e43b1ddd6b.jpg"
}

pub(crate) fn remove_stored_placeholders(db: &Connection) -> Result<()> {
    let marker = "catalog_artwork_placeholders_removed_v1";
    if db
        .prepare_cached("SELECT 1 FROM rust_settings WHERE key=?1")?
        .exists([marker])?
    {
        return Ok(());
    }
    let mut repairs = Vec::new();
    {
        let mut lookup = db.prepare("SELECT id, summary->>'thumbnailRef', summary->>'backdropRef' FROM rust_catalog_summary")?;
        let mut rows = lookup.query([])?;
        while let Some(row) = rows.next()? {
            let thumbnail = row.get_ref(1)?.as_str().is_ok_and(placeholder_ref);
            let backdrop = row.get_ref(2)?.as_str().is_ok_and(placeholder_ref);
            if thumbnail || backdrop {
                repairs.push((row.get::<_, String>(0)?, thumbnail, backdrop));
            }
        }
    }
    if !repairs.is_empty() {
        let mut item =
            db.prepare("UPDATE rust_catalog SET payload=json_remove(payload,?2) WHERE id=?1")?;
        let mut summary = db.prepare(
            "UPDATE rust_catalog_summary SET summary=json_remove(summary,?2) WHERE id=?1",
        )?;
        for (id, thumbnail, backdrop) in repairs {
            for (field, remove) in [("$.thumbnailRef", thumbnail), ("$.backdropRef", backdrop)] {
                if remove {
                    item.execute(params![id, field])?;
                    summary.execute(params![id, field])?;
                }
            }
        }
        db.execute(
            "UPDATE rust_state SET revision=revision+1,updated_at=?1 WHERE singleton=1",
            [crate::now()],
        )?;
    }
    db.execute(
        "INSERT INTO rust_settings(key,value) VALUES(?1,'1')",
        [marker],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn old_provider_placeholders_are_not_published_as_catalog_thumbnails() {
        let urls = CatalogThumbnailUrls::new("https://catalog.example.org").unwrap();
        for source in [
            "https://s.seriesflixhd.cfd/series/imgs/seriesflixl.png",
            "https://animetmo.com/wp-content/uploads/2026/11/animeTMO-Banner.jpg",
            "https://s.pelisflixhd.love/plusdes/image/cover.jpg",
            "https://zonatmo.org/storage/proxy/64679284f7b1c1e6af53c4e43b1ddd6b.jpg?v=2",
            "https://umd.example.org/api/v1/catalog/thumbnails/00000000-0000-0000-0000-000000000001/cc73e153e0b3c9947ce94499c9f634d37b5e47c5a0a1127052a4c0d1bc8ecf78.jpg",
            "/api/v1/catalog/thumbnails/00000000-0000-0000-0000-000000000001/cc73e153e0b3c9947ce94499c9f634d37b5e47c5a0a1127052a4c0d1bc8ecf78.jpg",
        ] {
            let body =
                serde_json::to_vec(&json!({"syncId":Uuid::nil(),"thumbnailRef":source})).unwrap();
            let result: serde_json::Value =
                serde_json::from_slice(&urls.rewrite(&body).unwrap()).unwrap();
            assert!(result["thumbnailRef"].is_null());
            assert!(CatalogThumbnailUrls::source(source).is_none());
        }
        assert!(CatalogThumbnailUrls::source(
            "https://s.seriesflixhd.cfd/p/v2/w0/real-poster.webp"
        )
        .is_some());
    }

    #[test]
    fn old_libraries_drop_stored_provider_logos_and_keep_real_artwork() {
        use crate::{CatalogDocument, CatalogStore};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("catalog.db");
        let store = CatalogStore::open(&path).unwrap();
        let id = Uuid::new_v4();
        let poster = "https://s.seriesflixhd.cfd/p/v2/w0/demo.webp";
        let logo = "https://s.seriesflixhd.cfd/series/imgs/seriesflixl.png";
        let item = serde_json::from_value(json!({
            "syncId":id, "name":"Demo", "mediaType":"movie", "subtype":"series",
            "thumbnailRef":poster, "backdropRef":logo
        }))
        .unwrap();
        store
            .import(&CatalogDocument::new(vec![item]), false)
            .unwrap();
        assert!(!store.item(id).unwrap().unwrap().items[0]
            .metadata
            .contains_key("backdropRef"));
        store.set_favorite(id, true).unwrap();
        let revision = store.metadata().unwrap().revision;
        let wrapper = format!("{CATALOG_THUMBNAIL_PREFIX}{id}/cc73e153e0b3c9947ce94499c9f634d37b5e47c5a0a1127052a4c0d1bc8ecf78.jpg");
        drop(store);

        let old = Connection::open(&path).unwrap();
        old.execute(
            "DELETE FROM rust_settings WHERE key='catalog_artwork_placeholders_removed_v1'",
            [],
        )
        .unwrap();
        old.execute(
            "UPDATE rust_catalog SET payload=json_set(payload,'$.backdropRef',?1) WHERE id=?2",
            params![wrapper, id.to_string()],
        )
        .unwrap();
        old.execute("UPDATE rust_catalog_summary SET summary=json_set(summary,'$.backdropRef',?1) WHERE id=?2", params![wrapper,id.to_string()]).unwrap();
        drop(old);

        let reopened = CatalogStore::open(&path).unwrap();
        assert_eq!(
            reopened.thumbnail_source(id).unwrap().as_deref(),
            Some(poster)
        );
        assert!(!reopened.item(id).unwrap().unwrap().items[0]
            .metadata
            .contains_key("backdropRef"));
        assert!(!reopened.recently_added(false).unwrap().items[0]
            .metadata
            .contains_key("backdropRef"));
        assert_eq!(reopened.favorite_ids(false).unwrap(), [id]);
        assert_eq!(reopened.metadata().unwrap().revision, revision + 1);
        drop(reopened);
        assert_eq!(
            CatalogStore::open(&path)
                .unwrap()
                .metadata()
                .unwrap()
                .revision,
            revision + 1
        );
    }
}

#[derive(Clone)]
pub struct CatalogThumbnailUrls(Url);

impl CatalogThumbnailUrls {
    pub fn new(origin: &str) -> Result<Self> {
        let url = Url::parse(origin.trim()).ok().filter(|url| {
            Self::source(url.as_str()).is_some()
                && url.path() == "/"
                && url.query().is_none()
                && url.fragment().is_none()
        });
        url.map(Self).ok_or_else(|| {
            Error::Invalid(
                "UMD_SERVER_PUBLIC_URL debe ser un origen HTTPS público sin ruta.".into(),
            )
        })
    }

    pub fn source(raw: &str) -> Option<Url> {
        let raw = raw.trim();
        if raw.len() > 2048 {
            return None;
        }
        let mut url = Url::parse(raw).ok()?;
        if url.scheme() != "https"
            || url.port().is_some()
            || !crate::public_url::web_url(&url)
            || url.path().starts_with(CATALOG_THUMBNAIL_PREFIX)
            || is_provider_artwork_placeholder(&url)
        {
            return None;
        }
        let path = url.path().to_ascii_lowercase();
        if path.ends_with(".svg") || path.ends_with(".avif") {
            return None;
        }
        url.set_fragment(None);
        Some(url)
    }

    pub fn key(source: &Url) -> String {
        format!("{:x}", Sha256::digest(source.as_str()))
    }

    pub(crate) fn rewrite<'a>(&self, payload: &'a [u8]) -> Result<Cow<'a, [u8]>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Fields<'a> {
            sync_id: Uuid,
            #[serde(borrow)]
            thumbnail_ref: Option<&'a RawValue>,
        }
        let fields: Fields<'_> = serde_json::from_slice(payload)?;
        let Some(raw) = fields.thumbnail_ref else {
            return Ok(Cow::Borrowed(payload));
        };
        let address = serde_json::from_str::<Cow<'_, str>>(raw.get()).ok();
        let replacement = if let Some(source) = address.as_deref().and_then(Self::source) {
            let key = Self::key(&source);
            Some(format!(
                "{}{CATALOG_THUMBNAIL_PREFIX}{}/{key}.jpg",
                self.0.origin().ascii_serialization(),
                fields.sync_id
            ))
        } else if address.as_deref().is_some_and(placeholder_ref) {
            None
        } else {
            return Ok(Cow::Borrowed(payload));
        };
        // RawValue points to the top-level field in the original row, so the
        // rest of the validated JSON can be copied without reserializing it.
        let offset = raw.get().as_ptr() as usize - payload.as_ptr() as usize;
        let mut output = Vec::with_capacity(
            payload.len() - raw.get().len() + replacement.as_ref().map_or(4, |url| url.len() + 2),
        );
        output.extend_from_slice(&payload[..offset]);
        serde_json::to_writer(&mut output, &replacement)?;
        output.extend_from_slice(&payload[offset + raw.get().len()..]);
        Ok(Cow::Owned(output))
    }
}
