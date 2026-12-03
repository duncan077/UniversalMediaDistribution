use crate::{CatalogItem, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashSet;

pub(crate) fn initialize(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS rust_catalog_recent_activity(id TEXT PRIMARY KEY, activity_at TEXT NOT NULL);
         CREATE INDEX IF NOT EXISTS rust_catalog_activity_time ON rust_catalog_recent_activity(activity_at);",
    )?;
    Ok(())
}

#[derive(Deserialize)]
struct StoredUnits {
    #[serde(default)]
    units: Value,
    #[serde(default)]
    seasons: Value,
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

fn content<'a>(
    units: &'a Value,
    seasons: &'a Value,
) -> impl Iterator<Item = (Option<String>, &'static str, String)> + 'a {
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
            Some((season, kind, number(&unit["displayNumber"])?))
        })
}

pub(crate) fn record(db: &Connection, id: &str, item: &CatalogItem, stamp: &str) -> Result<()> {
    let added = db
        .prepare_cached(
            "INSERT INTO rust_catalog_arrivals(id) VALUES(?1) ON CONFLICT(id) DO NOTHING",
        )?
        .execute([id])?;
    if added != 0 || has_new_units(db, id, item)? {
        // A new rowid breaks ties during imports that share one timestamp.
        db.prepare_cached(
            "INSERT OR REPLACE INTO rust_catalog_recent_activity(id,activity_at) VALUES(?1,?2)",
        )?
        .execute(params![id, stamp])?;
    }
    Ok(())
}

fn has_new_units(db: &Connection, id: &str, item: &CatalogItem) -> Result<bool> {
    let mut incoming = content(
        item.metadata.get("units").unwrap_or(&Value::Null),
        item.metadata.get("seasons").unwrap_or(&Value::Null),
    )
    .peekable();
    if incoming.peek().is_none() {
        return Ok(false);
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
        return Ok(false);
    };
    let known: HashSet<_> = content(&previous.units, &previous.seasons).collect();
    Ok(incoming.any(|unit| !known.contains(&unit)))
}
