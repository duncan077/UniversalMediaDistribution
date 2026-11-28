use crate::{CatalogItem, CatalogStore, Error, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use uuid::Uuid;

pub const PROVIDER: &str = "torrent-feed";
pub const MAX_SOURCES: usize = 24;
pub const MAX_PROVIDERS: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TorrentProvider {
    pub id: String,
    pub name: String,
}

pub fn provider_id(id: &str) -> bool {
    id == PROVIDER
        || id.strip_prefix("torrent-feed-").is_some_and(|slug| {
            (1..=32).contains(&slug.len())
                && slug.as_bytes()[0].is_ascii_alphanumeric()
                && slug.as_bytes()[slug.len() - 1].is_ascii_alphanumeric()
                && slug
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        })
}

pub fn provider_name(name: &str) -> bool {
    !name.trim().is_empty() && name.len() <= 80 && !name.chars().any(char::is_control)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TorrentSource {
    pub info_hash_v1: String,
    pub file_index: Option<u16>,
    pub name: String,
    pub seeders: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub providers: Vec<String>,
}

pub fn canonical_hash(hash: &str) -> Option<String> {
    (hash.len() == 40 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| hash.to_ascii_lowercase())
}

pub fn video_file(path: &str) -> bool {
    path.rsplit_once('.').is_some_and(|(_, ext)| {
        matches!(
            ext.to_ascii_lowercase().as_str(),
            "mkv" | "mp4" | "m4v" | "webm" | "mov"
        )
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TorrentTarget {
    pub catalog_id: Option<Uuid>,
    pub title: Option<String>,
    pub subtype: Option<String>,
    pub release_year: Option<u16>,
    pub season: Option<u16>,
    pub episode: Option<String>,
}

pub struct IndexedTorrent {
    pub target: TorrentTarget,
    pub source: TorrentSource,
}

pub(crate) fn initialize(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS rust_torrent_feed_state (
            feed TEXT PRIMARY KEY, cursor TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS rust_torrent_feed_sources (
            feed TEXT NOT NULL, target TEXT NOT NULL, year INTEGER NOT NULL,
            season INTEGER NOT NULL, episode TEXT NOT NULL, hash TEXT NOT NULL,
            file_index INTEGER NOT NULL, name TEXT NOT NULL, seeders INTEGER,
            PRIMARY KEY(feed,target,year,season,episode,hash,file_index)
         );",
    )?;
    Ok(())
}

fn year(item: &CatalogItem) -> Option<u16> {
    item.metadata.get("releaseYear")?.as_u64()?.try_into().ok()
}

fn episode_number(episode: &str) -> bool {
    !episode.is_empty()
        && episode.len() <= 32
        && episode.trim() == episode
        && !episode.chars().any(char::is_control)
}

impl TorrentTarget {
    fn key(&self) -> Option<(String, u16)> {
        if self.season.is_some() && self.episode.is_none()
            || self
                .episode
                .as_deref()
                .is_some_and(|number| !episode_number(number))
        {
            return None;
        }
        if let Some(id) = self.catalog_id {
            return (!id.is_nil()
                && self.title.is_none()
                && self.subtype.is_none()
                && self.release_year.is_none())
            .then(|| (id.to_string(), 0));
        }
        let title = self.title.as_deref()?.trim();
        let subtype = self.subtype.as_deref()?;
        let release_year = self
            .release_year
            .filter(|year| (1880..=2200).contains(year))?;
        if title.is_empty() || title.len() > 256 || title.chars().any(char::is_control) {
            return None;
        }
        let item = CatalogItem {
            sync_id: None,
            media_type: "movie".into(),
            subtype: subtype.into(),
            name: title.into(),
            deleted: false,
            metadata: BTreeMap::new(),
        };
        item.validate().ok()?;
        Some((item.key(), release_year))
    }
}

fn has_episode(item: &CatalogItem, season: Option<u16>, number: &str) -> bool {
    let contains = |units: &Value| {
        units.as_array().is_some_and(|units| {
            units.iter().any(|unit| {
                unit["kind"].as_str() == Some("episode")
                    && unit["displayNumber"].as_str() == Some(number)
            })
        })
    };
    if let Some(season) = season {
        item.metadata
            .get("seasons")
            .and_then(Value::as_array)
            .is_some_and(|seasons| {
                seasons.iter().any(|entry| {
                    entry["number"].as_u64() == Some(u64::from(season)) && contains(&entry["units"])
                })
            })
    } else {
        item.metadata.get("units").is_some_and(contains)
    }
}

impl CatalogStore {
    pub fn torrent_feed_cursor(&self, feed: &str) -> Result<Option<String>> {
        let db = self.0.lock().map_err(|_| Error::Lock)?;
        feed_cursor(&db, feed)
    }

    pub fn index_torrent_page(
        &self,
        feed: &str,
        previous: Option<&str>,
        cursor: &str,
        entries: &[IndexedTorrent],
    ) -> Result<Option<usize>> {
        let mut db = self.0.lock().map_err(|_| Error::Lock)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if feed_cursor(&tx, feed)?.as_deref() != previous {
            return Ok(None);
        }
        let mut accepted = 0;
        {
            let mut insert = tx.prepare_cached(
                "INSERT INTO rust_torrent_feed_sources VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)
                 ON CONFLICT(feed,target,year,season,episode,hash,file_index)
                 DO UPDATE SET name=excluded.name, seeders=excluded.seeders",
            )?;
            for entry in entries {
                let Some((target, year)) = entry.target.key() else {
                    continue;
                };
                let Some(hash) = canonical_hash(&entry.source.info_hash_v1) else {
                    continue;
                };
                let name = entry.source.name.trim();
                if name.len() > 256 || name.chars().any(char::is_control) {
                    continue;
                }
                insert.execute(params![
                    feed,
                    target,
                    year,
                    entry.target.season.map_or(-1, i64::from),
                    entry.target.episode.as_deref().unwrap_or_default(),
                    hash,
                    entry.source.file_index.map_or(-1, i64::from),
                    name,
                    entry.source.seeders,
                ])?;
                accepted += 1;
            }
        }
        tx.execute(
            "INSERT INTO rust_torrent_feed_state VALUES(?1,?2)
                    ON CONFLICT(feed) DO UPDATE SET cursor=excluded.cursor",
            params![feed, cursor],
        )?;
        tx.commit()?;
        Ok(Some(accepted))
    }

    pub fn torrent_sources(
        &self,
        feeds: &BTreeMap<String, String>,
        id: Uuid,
        season: Option<u16>,
        episode: Option<&str>,
        hide_adult: bool,
    ) -> Result<Vec<TorrentSource>> {
        if feeds.is_empty()
            || season.is_some() && episode.is_none()
            || episode.is_some_and(|number| !episode_number(number))
        {
            return Ok(Vec::new());
        }
        let db = self.0.lock().map_err(|_| Error::Lock)?;
        let Some(item) = Self::item_from(&db, id)? else {
            return Ok(Vec::new());
        };
        if item.deleted
            || !item.media_type.eq_ignore_ascii_case("movie")
            || hide_adult && item.adult()
        {
            return Ok(Vec::new());
        }
        let series = matches!(
            crate::user_state::canonical_subtype(&item.media_type, &item.subtype).as_str(),
            "series" | "anime_series"
        );
        if episode.is_none() && series
            || episode.is_some_and(|number| !has_episode(&item, season, number))
        {
            return Ok(Vec::new());
        }
        let mut by_title = None;
        if let Some(year) = year(&item) {
            let key = item.key();
            let count: u32 = db.query_row(
                "SELECT count(*) FROM rust_catalog c JOIN rust_catalog_summary s ON c.id=s.id
                 WHERE c.name_key=?1 AND s.summary->>'releaseYear'=?2",
                params![key, year],
                |row| row.get(0),
            )?;
            if count == 1 {
                by_title = Some((key, year));
            }
        }
        let mut stmt = db.prepare_cached(
            "WITH matches AS (
                SELECT hash,file_index,name,seeders,target,f.value AS provider
                FROM json_each(?1) f CROSS JOIN rust_torrent_feed_sources t
                WHERE t.feed=f.key AND season=?2 AND episode=?3 AND target=?4 AND year=0
                UNION ALL
                SELECT hash,file_index,name,seeders,target,f.value AS provider
                FROM json_each(?1) f CROSS JOIN rust_torrent_feed_sources t
                WHERE t.feed=f.key AND season=?2 AND episode=?3 AND target=?5 AND year=?6
             ), ranked AS (
                SELECT *, row_number() OVER (PARTITION BY hash
                   ORDER BY seeders DESC, (name <> '') DESC, provider, target) AS rank
                FROM matches
             ), origins AS (
                SELECT hash,
                    CASE WHEN count(DISTINCT nullif(file_index,-1))=1 THEN max(file_index) ELSE -1 END AS file_index,
                    json_group_array(DISTINCT provider) AS providers
                FROM matches GROUP BY hash
             )
             SELECT r.hash,o.file_index,r.name,r.seeders,o.providers
             FROM ranked r JOIN origins o USING(hash)
             WHERE r.rank=1 ORDER BY r.seeders DESC, o.file_index DESC, r.hash LIMIT ?7",
        )?;
        let rows = stmt.query_map(
            params![
                serde_json::to_string(feeds)?,
                season.map_or(-1, i64::from),
                episode.unwrap_or_default(),
                id.to_string(),
                by_title.as_ref().map(|(key, _)| key.as_str()),
                by_title.as_ref().map(|(_, year)| *year),
                MAX_SOURCES as i64,
            ],
            |row| {
                let index: i64 = row.get(1)?;
                Ok((
                    TorrentSource {
                        info_hash_v1: row.get(0)?,
                        file_index: index.try_into().ok(),
                        name: row.get(2)?,
                        seeders: row.get(3)?,
                        providers: Vec::new(),
                    },
                    row.get::<_, String>(4)?,
                ))
            },
        )?;
        let mut sources = Vec::new();
        for row in rows {
            let (mut source, origins) = row?;
            source.providers = serde_json::from_str(&origins)?;
            source.providers.sort_unstable();
            sources.push(source);
        }
        Ok(sources)
    }
}

fn feed_cursor(db: &Connection, feed: &str) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT cursor FROM rust_torrent_feed_state WHERE feed=?1",
            [feed],
            |row| row.get(0),
        )
        .optional()?)
}
