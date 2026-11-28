use super::source::{fetch_bounded, Failure};
use base64::{engine::general_purpose::STANDARD, Engine};
use librqbit_core::{magnet::Magnet, torrent_metainfo::torrent_from_bytes};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::time::Duration;
use umd_core::torrent_sources::{
    provider_id, provider_name, video_file, IndexedTorrent, TorrentSource, TorrentTarget,
    MAX_PROVIDERS, PROVIDER,
};
use url::Url;

const MAX_PAGE: usize = 2 << 20;
const MAX_METADATA: usize = 512 << 10;

pub(super) fn key(id: &str, url: &Url) -> String {
    let hash = format!("{:x}", Sha256::digest(url.as_str().as_bytes()));
    if id == PROVIDER {
        hash
    } else {
        format!("{id}:{hash}")
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FeedConfig {
    pub id: String,
    pub name: String,
    pub url: String,
}

pub(super) fn parse_feeds(raw: &str) -> Result<Vec<(FeedConfig, Url)>, String> {
    let inputs: Vec<FeedConfig> = serde_json::from_str(raw)
        .map_err(|_| "UMD_CRAWLER_TORRENT_FEEDS must be a JSON array with id, name and url")?;
    if inputs.len() >= MAX_PROVIDERS {
        return Err(format!(
            "UMD_CRAWLER_TORRENT_FEEDS supports up to {} named feeds",
            MAX_PROVIDERS - 1
        ));
    }
    let mut ids = std::collections::HashSet::new();
    inputs
        .into_iter()
        .map(|mut feed| {
            if feed.id == PROVIDER
                || !provider_id(&feed.id)
                || !ids.insert(feed.id.clone())
                || !provider_name(&feed.name)
            {
                return Err(
                    "UMD_CRAWLER_TORRENT_FEEDS contains an invalid or duplicate id or name".into(),
                );
            }
            feed.name = feed.name.trim().to_owned();
            let url = feed_url(&feed.url).ok_or_else(|| format!("Invalid URL for {}", feed.id))?;
            Ok((feed, url))
        })
        .collect()
}

pub(super) fn feed_url(raw: &str) -> Option<Url> {
    let url = Url::parse(raw.trim()).ok()?;
    (url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && (url.scheme() == "https"
            || url.scheme() == "http"
                && matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"))))
    .then_some(url)
}

pub(super) fn client() -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(20))
        .build()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Feed {
    items: Vec<serde_json::Value>,
    cursor: Option<String>,
    #[serde(default)]
    has_more: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FeedEntry {
    target: TorrentTarget,
    magnet_uri: Option<String>,
    torrent_metadata_base64: Option<String>,
    file_index: Option<u16>,
    name: Option<String>,
    seeders: Option<u32>,
}

impl FeedEntry {
    fn indexed(self) -> Option<IndexedTorrent> {
        let hash = match (self.magnet_uri, self.torrent_metadata_base64) {
            (Some(magnet), None) => magnet_hash(&magnet)?,
            (None, Some(encoded)) if encoded.len() <= MAX_METADATA.div_ceil(3) * 4 => {
                let bytes = STANDARD.decode(encoded).ok()?;
                if bytes.len() > MAX_METADATA {
                    return None;
                }
                let torrent = torrent_from_bytes(&bytes).ok()?;
                let raw = torrent.info.data;
                if raw.private || raw.piece_length == 0 || raw.pieces.as_ref().is_empty() {
                    return None;
                }
                let info = raw.validate().ok()?;
                let mut files = info.iter_file_details().enumerate();
                let valid = |file: librqbit_core::torrent_metainfo::FileDetails<'_, _>| {
                    let attrs = file.attrs();
                    file.len > 0
                        && !attrs.padding
                        && !attrs.symlink
                        && file
                            .filename
                            .to_pathbuf()
                            .file_name()
                            .and_then(|name| name.to_str())
                            .is_some_and(video_file)
                };
                let has_video = match self.file_index {
                    Some(index) => files
                        .nth(usize::from(index))
                        .is_some_and(|(_, file)| valid(file)),
                    None => files.any(|(_, file)| valid(file)),
                };
                if !has_video {
                    return None;
                }
                torrent.info_hash.as_string()
            }
            _ => return None,
        };
        Some(IndexedTorrent {
            target: self.target,
            source: TorrentSource {
                info_hash_v1: hash,
                file_index: self.file_index,
                name: self.name.unwrap_or_default(),
                seeders: self.seeders,
                providers: Vec::new(),
            },
        })
    }
}

fn magnet_hash(raw: &str) -> Option<String> {
    if raw.len() > 4096 || !raw.starts_with("magnet:?") {
        return None;
    }
    if Url::parse(raw).ok()?.query_pairs().any(|(key, value)| {
        key.eq_ignore_ascii_case("x.umd.private") && !matches!(value.as_ref(), "0" | "false")
    }) {
        return None;
    }
    Some(Magnet::parse(raw).ok()?.as_id20()?.as_string())
}

pub(super) struct Page {
    pub cursor: Option<String>,
    pub has_more: bool,
    pub count: usize,
    pub entries: Vec<IndexedTorrent>,
}

pub(super) async fn read(
    client: &reqwest::Client,
    base: &Url,
    cursor: Option<&str>,
) -> Result<Page, Failure> {
    let mut url = base.clone();
    if let Some(cursor) = cursor {
        url.query_pairs_mut().append_pair("cursor", cursor);
    }
    let bytes = fetch_bounded(
        client
            .get(url)
            .header(reqwest::header::ACCEPT, "application/json"),
        MAX_PAGE,
    )
    .await?;
    tokio::task::spawn_blocking(move || parse(&bytes))
        .await
        .map_err(|_| Failure::new("parse_or_storage_error"))?
}

fn parse(bytes: &[u8]) -> Result<Page, Failure> {
    let invalid = || Failure::new("parse_or_storage_error");
    let feed: Feed = serde_json::from_slice(bytes).map_err(|_| invalid())?;
    if feed.items.len() > 500
        || feed.cursor.as_ref().is_some_and(|value| {
            value.is_empty() || value.len() > 1024 || value.chars().any(char::is_control)
        })
        || feed.cursor.is_none() && (feed.has_more || !feed.items.is_empty())
    {
        return Err(invalid());
    }
    let count = feed.items.len();
    let entries = feed
        .items
        .into_iter()
        .filter_map(|value| serde_json::from_value::<FeedEntry>(value).ok()?.indexed())
        .collect();
    Ok(Page {
        cursor: feed.cursor,
        has_more: feed.has_more,
        count,
        entries,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn torrent_metadata_is_verified_before_indexing() {
        let fixture = |private| {
            let mut bytes =
                b"d4:infod6:lengthi1e4:name8:demo.mp412:piece lengthi16384e6:pieces20:".to_vec();
            bytes.extend_from_slice(&[0; 20]);
            if private {
                bytes.extend_from_slice(b"7:privatei1e");
            }
            bytes.extend_from_slice(b"ee");
            bytes
        };
        let bytes = fixture(false);
        let hash = torrent_from_bytes(&bytes).unwrap().info_hash.as_string();
        let payload = serde_json::json!({"cursor":"end","items":[
            {"target":{"catalogId":uuid::Uuid::from_u128(1)},"fileIndex":0,"torrentMetadataBase64":STANDARD.encode(&bytes)},
            {"target":{"catalogId":uuid::Uuid::from_u128(1)},"fileIndex":1,"torrentMetadataBase64":STANDARD.encode(&bytes)},
            {"target":{"catalogId":uuid::Uuid::from_u128(1)},"fileIndex":0,"torrentMetadataBase64":STANDARD.encode(fixture(true))}
        ]});
        let parsed = parse(payload.to_string().as_bytes()).unwrap();
        assert_eq!(parsed.count, 3);
        assert_eq!(parsed.entries.len(), 1);
        assert_eq!(parsed.entries[0].source.info_hash_v1, hash);
    }
}
