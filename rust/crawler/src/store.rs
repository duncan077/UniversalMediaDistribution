use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use umd_core::CatalogStore;
use umd_providers::Site;

pub const PROVIDERS: &[(&str, &str)] = &[
    ("animetmo", "AnimeTMO"),
    ("olympusxyz", "OlympusXYZ"),
    ("animeav1", "AnimeAV1"),
    ("framextv", "FramexTV"),
    ("manhwaweb", "ManhwaWeb"),
    ("capibaratraductor", "CapibaraTraductor"),
    ("doramasflix", "DoramasFlix"),
    ("leercapitulo", "LeerCapitulo"),
    ("zonatmo", "ZonaTMO"),
    ("uchuujinmangas", "UchuujinMangas"),
    ("jkanime", "JKAnime"),
    ("pelisplus", "PelisPlus"),
    ("pelisplus-to", "PelisPlus.to"),
    ("pelisflix-hd", "Pelisflix HD"),
    ("poseidon-hd2", "Poseidon HD2"),
    ("seriesflix", "Seriesflix"),
];

pub fn provider_base(id: &str) -> Option<&'static str> {
    if id == "capibaratraductor" {
        return Some("https://capibaratraductor.com/");
    }
    if id == "framextv" {
        return Some("https://framextv.xyz/");
    }
    Site::parse(id).map(Site::base)
}

pub fn provider_name(id: &str) -> &'static str {
    PROVIDERS
        .iter()
        .find(|(known, _)| *known == id)
        .map_or("Proveedor", |(_, name)| *name)
}

pub fn provider_for_url(url: &url::Url) -> Option<&'static str> {
    let host = url.host_str()?.trim().to_ascii_lowercase();
    let bare = host.strip_prefix("www.").unwrap_or(&host);
    if bare == "capibaratraductor.com" {
        return Some("capibaratraductor");
    }
    Site::from_host(bare).map(Site::id)
}

pub fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

pub fn date(stamp: Option<i64>) -> Option<String> {
    stamp
        .and_then(|s| chrono::DateTime::from_timestamp(s, 0))
        .map(|d| d.to_rfc3339())
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    pub external_id: String,
    pub preview: Value,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderRow {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub interval_seconds: u32,
    pub pages_per_run: u32,
    pub backfill_complete: bool,
    pub last_attempt: Option<String>,
    pub last_success: Option<String>,
    pub retry_at: Option<String>,
    pub failure_kind: Option<String>,
    pub consecutive_failures: i64,
    pub discovered: i64,
    pub loaded: i64,
    pub due: i64,
    pub failed_titles: i64,
    pub status: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EventRow {
    pub id: i64,
    pub occurred_at: Option<String>,
    pub level: String,
    pub provider_id: Option<String>,
    pub stage: String,
    pub status: String,
    pub message: String,
    pub http_status: Option<u16>,
}

#[derive(Clone)]
pub struct LocalStore {
    db: Arc<Mutex<Connection>>,
    pub catalog: CatalogStore,
    pub directory: PathBuf,
}

impl LocalStore {
    pub fn open(directory: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(directory).map_err(|e| e.to_string())?;
        let catalog = CatalogStore::open(directory.join("catalog.db")).map_err(|e| e.to_string())?;
        let mut db =
            Connection::open(directory.join("crawler.db")).map_err(|e| e.to_string())?;
        db.busy_timeout(Duration::from_secs(10))
            .map_err(|e| e.to_string())?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS providers(
               id TEXT PRIMARY KEY,
               enabled INTEGER NOT NULL DEFAULT 0,
               interval INTEGER NOT NULL DEFAULT 2,
               pages INTEGER NOT NULL DEFAULT 2,
               cursor TEXT,
               complete INTEGER NOT NULL DEFAULT 0,
               discovery INTEGER,
               updates INTEGER,
               attempt INTEGER,
               success INTEGER,
               failures INTEGER NOT NULL DEFAULT 0,
               kind TEXT,
               retry INTEGER
             );
             CREATE TABLE IF NOT EXISTS titles(
               provider TEXT NOT NULL,
               external TEXT NOT NULL,
               preview TEXT NOT NULL,
               due INTEGER NOT NULL DEFAULT 0,
               success INTEGER,
               failures INTEGER NOT NULL DEFAULT 0,
               last_run TEXT,
               PRIMARY KEY(provider, external)
             );
             CREATE INDEX IF NOT EXISTS title_due ON titles(provider, due, external);
             CREATE TABLE IF NOT EXISTS fingerprints(provider TEXT, digest BLOB, PRIMARY KEY(provider, digest));
             CREATE TABLE IF NOT EXISTS cursors(provider TEXT, cursor TEXT, PRIMARY KEY(provider, cursor));
             CREATE TABLE IF NOT EXISTS events(
               id INTEGER PRIMARY KEY AUTOINCREMENT,
               time INTEGER NOT NULL,
               level TEXT NOT NULL,
               provider TEXT,
               stage TEXT NOT NULL,
               status TEXT NOT NULL,
               message TEXT NOT NULL,
               http_status INTEGER
             );
             CREATE INDEX IF NOT EXISTS crawler_event_time ON events(time);
             CREATE TRIGGER IF NOT EXISTS prune_events AFTER INSERT ON events BEGIN
               DELETE FROM events WHERE id <= NEW.id - 2000;
             END;
             CREATE TABLE IF NOT EXISTS settings(
               key TEXT PRIMARY KEY,
               value TEXT NOT NULL
             );",
        )
        .map_err(|e| e.to_string())?;

        let tx = db.transaction().map_err(|e| e.to_string())?;
        for &(id, _) in PROVIDERS {
            tx.execute("INSERT OR IGNORE INTO providers(id) VALUES(?)", [id])
                .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())?;

        Ok(Self {
            db: Arc::new(Mutex::new(db)),
            catalog,
            directory: directory.to_path_buf(),
        })
    }

    pub fn db(&self) -> Result<MutexGuard<'_, Connection>, String> {
        self.db
            .lock()
            .map_err(|_| "Base de datos del extractor ocupada.".to_owned())
    }

    pub fn log(
        &self,
        provider: Option<&str>,
        stage: &str,
        level: &str,
        status: &str,
        message: &str,
        http_status: Option<u16>,
    ) {
        if let Ok(db) = self.db() {
            let _ = db.execute(
                "INSERT INTO events(time, level, provider, stage, status, message, http_status) VALUES(?,?,?,?,?,?,?)",
                params![now(), level, provider, stage, status, message, http_status],
            );
        }
    }

    pub fn update_provider(
        &self,
        id: &str,
        enabled: bool,
        interval_seconds: u32,
        pages_per_run: u32,
    ) -> Result<(), String> {
        if !PROVIDERS.iter().any(|(known, _)| *known == id) {
            return Err("Proveedor desconocido.".into());
        }
        if !(1..=60).contains(&interval_seconds) {
            return Err("El intervalo debe estar entre 1 y 60 segundos.".into());
        }
        if !(1..=100).contains(&pages_per_run) {
            return Err("Las páginas por pasada deben estar entre 1 y 100.".into());
        }
        self.db()?
            .execute(
                "UPDATE providers SET enabled=?1, interval=?2, pages=?3 WHERE id=?4",
                params![enabled, interval_seconds, pages_per_run, id],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn reset_provider(&self, id: &str) -> Result<(), String> {
        if !PROVIDERS.iter().any(|(known, _)| *known == id) {
            return Err("Proveedor desconocido.".into());
        }
        let mut db = self.db()?;
        let tx = db.transaction().map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM cursors WHERE provider=?", [id])
            .map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM fingerprints WHERE provider=?", [id])
            .map_err(|e| e.to_string())?;
        tx.execute(
            "UPDATE titles SET due=0, failures=0, last_run=NULL WHERE provider=?",
            [id],
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "UPDATE providers SET cursor=NULL, complete=0, discovery=NULL, updates=NULL, failures=0, kind=NULL, retry=NULL WHERE id=?",
            [id],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        drop(db);
        self.log(
            Some(id),
            "provider",
            "info",
            "reset",
            "Se reinició el progreso del proveedor.",
            None,
        );
        Ok(())
    }

    pub fn enabled_providers(&self, only: Option<&str>) -> Result<Vec<String>, String> {
        let db = self.db()?;
        let mut stmt = db
            .prepare("SELECT id, enabled FROM providers")
            .map_err(|e| e.to_string())?;
        let enabled_map: std::collections::HashMap<String, bool> = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)))
            .map_err(|e| e.to_string())?
            .collect::<Result<_, _>>()
            .map_err(|e| e.to_string())?;

        let mut list = Vec::new();
        for &(id, _) in PROVIDERS {
            if let Some(target) = only {
                if target != id {
                    continue;
                }
            }
            if enabled_map.get(id).copied().unwrap_or(false) {
                list.push(id.to_owned());
            }
        }
        Ok(list)
    }

    pub fn is_provider_enabled(&self, id: &str) -> Result<bool, String> {
        self.db()?
            .query_row("SELECT enabled FROM providers WHERE id=?1", [id], |r| {
                r.get::<_, bool>(0)
            })
            .optional()
            .map_err(|e| e.to_string())
            .map(|opt| opt.unwrap_or(false))
    }

    pub fn provider_interval(&self, id: &str) -> u32 {
        self.db()
            .ok()
            .and_then(|db| {
                db.query_row("SELECT interval FROM providers WHERE id=?1", [id], |r| {
                    r.get::<_, u32>(0)
                })
                .ok()
            })
            .unwrap_or(2)
            .clamp(1, 60)
    }

    pub fn auto_scrape_manual(&self) -> bool {
        self.db()
            .ok()
            .and_then(|db| {
                db.query_row(
                    "SELECT value FROM settings WHERE key='auto_scrape_manual'",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .ok()
            })
            .map_or(true, |v| v != "0" && v != "false")
    }

    pub fn set_auto_scrape_manual(&self, enabled: bool) -> Result<(), String> {
        self.db()?
            .execute(
                "INSERT INTO settings(key, value) VALUES('auto_scrape_manual', ?1)
                 ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                [if enabled { "1" } else { "0" }],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn upsert_manual_titles(&self, id: &str, items: &[Preview]) -> Result<usize, String> {
        let mut db = self.db()?;
        let tx = db.transaction().map_err(|e| e.to_string())?;
        let mut count = 0usize;
        for item in items {
            if item.external_id.is_empty() || item.external_id.len() > 8192 {
                continue;
            }
            tx.execute(
                "INSERT INTO titles(provider, external, preview, due, failures, last_run) VALUES(?1,?2,?3,0,0,NULL)
                 ON CONFLICT(provider, external) DO UPDATE SET
                   preview=excluded.preview,
                   due=0,
                   failures=0,
                   last_run=NULL",
                params![
                    id,
                    item.external_id,
                    serde_json::to_string(&item.preview).map_err(|e| e.to_string())?
                ],
            )
            .map_err(|e| e.to_string())?;
            count += 1;
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(count)
    }

    pub fn providers_snapshot(&self, active_provider: Option<&str>) -> Result<Vec<ProviderRow>, String> {
        let db = self.db()?;
        let ts = now();
        let mut stmt = db
            .prepare(
                "SELECT p.enabled, p.interval, p.pages, p.complete, p.attempt, p.success, p.failures, p.kind, p.retry,
                        (SELECT COUNT(*) FROM titles WHERE provider=p.id),
                        (SELECT COUNT(*) FROM titles WHERE provider=p.id AND success IS NOT NULL),
                        (SELECT COUNT(*) FROM titles WHERE provider=p.id AND due<=?2),
                        (SELECT COUNT(*) FROM titles WHERE provider=p.id AND failures>0)
                 FROM providers p WHERE p.id=?1",
            )
            .map_err(|e| e.to_string())?;
        let mut rows = Vec::with_capacity(PROVIDERS.len());
        for &(id, name) in PROVIDERS {
            let row = stmt
                .query_row(params![id, ts], |r| {
                    let enabled: bool = r.get(0)?;
                    let interval_seconds: u32 = r.get(1)?;
                    let pages_per_run: u32 = r.get(2)?;
                    let backfill_complete: bool = r.get(3)?;
                    let attempt: Option<i64> = r.get(4)?;
                    let success: Option<i64> = r.get(5)?;
                    let consecutive_failures: i64 = r.get(6)?;
                    let failure_kind: Option<String> = r.get(7)?;
                    let retry_at: Option<i64> = r.get(8)?;
                    let discovered: i64 = r.get(9)?;
                    let loaded: i64 = r.get(10)?;
                    let due: i64 = r.get(11)?;
                    let failed_titles: i64 = r.get(12)?;
                    let status = if active_provider == Some(id) {
                        "running"
                    } else if !enabled {
                        "disabled"
                    } else if failure_kind.as_deref() == Some("challenge_or_access_denied") {
                        "needs_webview"
                    } else if retry_at.is_some_and(|t| t > ts) {
                        "backoff"
                    } else if consecutive_failures > 0 || failed_titles > 0 {
                        "attention"
                    } else if attempt.is_none() {
                        "ready"
                    } else if backfill_complete && due == 0 {
                        "ok"
                    } else {
                        "pending"
                    };
                    Ok(ProviderRow {
                        id: id.to_owned(),
                        name: name.to_owned(),
                        enabled,
                        interval_seconds,
                        pages_per_run,
                        backfill_complete,
                        last_attempt: date(attempt),
                        last_success: date(success),
                        retry_at: date(retry_at),
                        failure_kind,
                        consecutive_failures,
                        discovered,
                        loaded,
                        due,
                        failed_titles,
                        status: status.to_owned(),
                    })
                })
                .map_err(|e| e.to_string())?;
            rows.push(row);
        }
        Ok(rows)
    }

    pub fn recent_events(&self, limit: i64) -> Result<Vec<EventRow>, String> {
        let db = self.db()?;
        let mut stmt = db
            .prepare(
                "SELECT id, time, level, provider, stage, status, message, http_status
                 FROM events ORDER BY id DESC LIMIT ?1",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([limit], |r| {
                Ok(EventRow {
                    id: r.get(0)?,
                    occurred_at: date(r.get(1)?),
                    level: r.get(2)?,
                    provider_id: r.get(3)?,
                    stage: r.get(4)?,
                    status: r.get(5)?,
                    message: r.get(6)?,
                    http_status: r.get(7)?,
                })
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        Ok(rows)
    }

    pub fn next_due_title(
        &self,
        provider: &str,
        run_id: &str,
        retry: bool,
    ) -> Result<Option<Preview>, String> {
        let db = self.db()?;
        let row = db
            .query_row(
                "SELECT external, preview FROM titles
                 WHERE provider=?1 AND (due<=?2 OR (?3 AND failures>0)) AND last_run IS NOT ?4
                 ORDER BY due, external LIMIT 1",
                params![provider, now(), retry, run_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        row.map(|(external_id, raw)| {
            Ok(Preview {
                external_id,
                preview: serde_json::from_str(&raw).map_err(|e| e.to_string())?,
            })
        })
        .transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use umd_core::{CatalogDocument, CatalogItem};

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "umd-crawler-test-{name}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn all_providers_start_disabled_and_only_enabled_are_selected() {
        let dir = temp_dir("providers");
        let store = LocalStore::open(&dir).unwrap();

        let snapshot = store.providers_snapshot(None).unwrap();
        assert_eq!(snapshot.len(), PROVIDERS.len());
        assert!(snapshot.iter().all(|p| !p.enabled && p.status == "disabled"));
        assert!(store.enabled_providers(None).unwrap().is_empty());

        store.update_provider("jkanime", true, 3, 2).unwrap();
        store.update_provider("zonatmo", true, 4, 1).unwrap();

        assert_eq!(
            store.enabled_providers(None).unwrap(),
            vec!["zonatmo".to_owned(), "jkanime".to_owned()]
        );
        assert!(store.enabled_providers(Some("pelisplus")).unwrap().is_empty());
        assert_eq!(
            store.enabled_providers(Some("jkanime")).unwrap(),
            vec!["jkanime".to_owned()]
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_catalog_merges_and_exports_valid_document() {
        let dir = temp_dir("export");
        let store = LocalStore::open(&dir).unwrap();

        let item = CatalogItem {
            sync_id: None,
            media_type: "movie".into(),
            subtype: "anime_series".into(),
            name: "Naruto".into(),
            deleted: false,
            metadata: BTreeMap::from([
                ("description".into(), Value::String("Ninja".into())),
                (
                    "sources".into(),
                    serde_json::json!([{
                        "providerId": "jkanime",
                        "providerName": "JKAnime",
                        "externalId": "naruto",
                        "sourceUrl": "https://jkanime.net/naruto/"
                    }]),
                ),
            ]),
        };

        store
            .catalog
            .merge_scraped("jkanime", "naruto", item)
            .unwrap();
        let mut doc = store.catalog.export_with_provider_bindings().unwrap();
        doc.source_label = Some("UMD WebView Crawler".into());

        let json = serde_json::to_vec(&doc).unwrap();
        let parsed = CatalogDocument::parse(&json).unwrap();
        assert_eq!(parsed.items.len(), 1);
        assert_eq!(parsed.items[0].name, "Naruto");
        assert_eq!(parsed.items[0].metadata["onlineProviders"]["jkanime"], "naruto");
        assert_eq!(parsed.source_label.as_deref(), Some("UMD WebView Crawler"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn manual_page_settings_and_url_resolution_work() {
        let dir = temp_dir("manual");
        let store = LocalStore::open(&dir).unwrap();

        assert!(store.auto_scrape_manual());
        store.set_auto_scrape_manual(false).unwrap();
        assert!(!store.auto_scrape_manual());
        store.set_auto_scrape_manual(true).unwrap();
        assert!(store.auto_scrape_manual());

        assert_eq!(
            provider_for_url(&url::Url::parse("https://zonatmo.org/library?page=3").unwrap()),
            Some("zonatmo")
        );
        assert_eq!(
            provider_for_url(&url::Url::parse("https://capibaratraductor.com/scan/manga/uno").unwrap()),
            Some("capibaratraductor")
        );
        assert_eq!(
            provider_for_url(&url::Url::parse("https://example.org/foo").unwrap()),
            None
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
