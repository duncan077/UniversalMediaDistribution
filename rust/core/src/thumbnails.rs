use crate::{Error, Result};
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

pub fn is_provider_artwork_placeholder(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.strip_prefix("www.").unwrap_or(host);
    let path = url.path();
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
        } else if address
            .as_deref()
            .and_then(|s| Url::parse(s.trim()).ok())
            .is_some_and(|url| is_provider_artwork_placeholder(&url))
        {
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
