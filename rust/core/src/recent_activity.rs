use crate::{CatalogItem, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{cmp::Ordering, collections::HashSet};

pub(crate) fn initialize(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS rust_catalog_recent_activity(id TEXT PRIMARY KEY, activity_at TEXT NOT NULL, unit TEXT);
         CREATE INDEX IF NOT EXISTS rust_catalog_activity_time ON rust_catalog_recent_activity(activity_at);",
    )?;
    if !db
        .prepare(
            "SELECT 1 FROM pragma_table_info('rust_catalog_recent_activity') WHERE name='unit'",
        )?
        .exists([])?
    {
        db.execute_batch("ALTER TABLE rust_catalog_recent_activity ADD COLUMN unit TEXT")?;
    }
    Ok(())
}

pub(crate) fn register(db: &Connection) -> rusqlite::Result<()> {
    use rusqlite::functions::FunctionFlags;
    db.create_scalar_function(
        "umd_latest_unit",
        1,
        FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| {
            let raw = ctx
                .get_raw(0)
                .as_str()
                .map_err(|error| rusqlite::Error::UserFunctionError(Box::new(error)))?;
            let stored: StoredUnits = serde_json::from_str(raw).map_err(function_error)?;
            newest(content(&stored.units, &stored.seasons))
                .map(|unit| serde_json::to_string(&unit))
                .transpose()
                .map_err(function_error)
        },
    )
}

fn function_error(error: serde_json::Error) -> rusqlite::Error {
    rusqlite::Error::UserFunctionError(Box::new(error))
}

#[derive(Deserialize)]
struct StoredUnits {
    #[serde(default)]
    units: Value,
    #[serde(default)]
    seasons: Value,
}

#[derive(Eq, Hash, PartialEq, Serialize)]
struct Unit {
    kind: &'static str,
    number: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    season: Option<String>,
}

fn number(value: &Value) -> Option<String> {
    let number = value.as_number().map(ToString::to_string);
    let raw = number.as_deref().or_else(|| value.as_str())?.trim();
    if raw.is_empty() {
        return None;
    }
    Some(
        raw.replace(',', ".")
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite())
            .map_or_else(
                || {
                    raw.split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .to_lowercase()
                },
                |n| n.to_string(),
            ),
    )
}

fn units_in(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn content<'a>(units: &'a Value, seasons: &'a Value) -> impl Iterator<Item = Unit> + 'a {
    units_in(units)
        .map(|unit| (None, unit))
        .chain(units_in(seasons).flat_map(|season| {
            number(&season["number"])
                .into_iter()
                .flat_map(move |number| {
                    units_in(&season["units"]).map(move |unit| (Some(number.clone()), unit))
                })
        }))
        .filter_map(|(season, unit)| {
            let kind = match unit["kind"].as_str()? {
                "chapter" => "chapter",
                "episode" => "episode",
                "audio_chapter" | "audioChapter" => "audio_chapter",
                _ => return None,
            };
            Some(Unit {
                kind,
                number: number(&unit["displayNumber"])?,
                season,
            })
        })
}

fn compare_number(a: &str, b: &str) -> Ordering {
    let numeric = |value: &str| value.parse::<f64>().ok().filter(|n| n.is_finite());
    match (numeric(a), numeric(b)) {
        (Some(a), Some(b)) => a.total_cmp(&b),
        (Some(_), None) => Ordering::Greater,
        (None, Some(_)) => Ordering::Less,
        _ => a.cmp(b),
    }
}

fn newest(units: impl Iterator<Item = Unit>) -> Option<Unit> {
    units.max_by(|a, b| {
        compare_number(
            a.season.as_deref().unwrap_or("-1"),
            b.season.as_deref().unwrap_or("-1"),
        )
        .then_with(|| compare_number(&a.number, &b.number))
    })
}

fn item_units(item: &CatalogItem) -> impl Iterator<Item = Unit> + '_ {
    content(
        item.metadata.get("units").unwrap_or(&Value::Null),
        item.metadata.get("seasons").unwrap_or(&Value::Null),
    )
}

pub(crate) fn latest_unit(item: &CatalogItem) -> Result<Value> {
    Ok(serde_json::to_value(newest(item_units(item)))?)
}

pub(crate) fn record(db: &Connection, id: &str, item: &CatalogItem, stamp: &str) -> Result<()> {
    let added = db
        .prepare_cached(
            "INSERT INTO rust_catalog_arrivals(id) VALUES(?1) ON CONFLICT(id) DO NOTHING",
        )?
        .execute([id])?;
    let unit = if added != 0 {
        newest(item_units(item))
    } else {
        newest_added_unit(db, id, item)?
    };
    if added != 0 || unit.is_some() {
        // A new rowid breaks ties during imports that share one timestamp.
        db.prepare_cached(
            "INSERT OR REPLACE INTO rust_catalog_recent_activity(id,activity_at,unit) VALUES(?1,?2,?3)",
        )?
        .execute(params![id, stamp, unit.map(|unit| serde_json::to_string(&unit)).transpose()?])?;
    }
    Ok(())
}

fn newest_added_unit(db: &Connection, id: &str, item: &CatalogItem) -> Result<Option<Unit>> {
    let mut incoming = item_units(item).peekable();
    if incoming.peek().is_none() {
        return Ok(None);
    }
    let previous = db
        .prepare_cached("SELECT payload FROM rust_catalog WHERE id=?1")?
        .query_row([id], |row| {
            let raw = row.get_ref(0)?.as_str().map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            })?;
            Ok(serde_json::from_str::<StoredUnits>(raw))
        })
        .optional()?
        .transpose()?;
    let Some(previous) = previous else {
        return Ok(None);
    };
    let known: HashSet<_> = content(&previous.units, &previous.seasons).collect();
    Ok(newest(incoming.filter(|unit| !known.contains(unit))))
}
