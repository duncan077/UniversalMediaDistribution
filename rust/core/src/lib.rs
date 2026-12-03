mod database_backup;
mod dotnet_backup;
pub use database_backup::{check_library_backup, library_integrity, library_readable};
pub use dotnet_backup::{legacy_private_settings, prepare_library_restore, LegacyPrivateSettings};
pub mod capibara;
pub mod public_url;
mod scraped;
pub use scraped::{catalog_metadata_only, provider_reference};
mod catalog;
mod delta;
mod filters;
pub use filters::genre as normalize_genre;
mod profiles;
mod reconcile;
mod reconcile_catalog;
mod recent_activity;
mod store;
mod thumbnails;
pub mod torrent_sources;
mod user_state;
mod watch_party;
pub use watch_party::{PartyCommand, PartyContent};
pub mod device_playback;

pub use catalog::*;
pub use delta::*;
pub use profiles::*;
pub use store::*;
pub use thumbnails::{
    is_provider_artwork_placeholder, CatalogThumbnailUrls, CATALOG_THUMBNAIL_IMAGES, CATALOG_THUMBNAIL_PREFIX,
    MAX_PORTABLE_THUMBNAIL_BYTES, PORTABLE_THUMBNAIL_DIMENSIONS,
};
pub use user_state::*;

/// Upper bound for a crawler upload containing one title and its cover.
pub const MAX_CRAWLER_UPLOAD_BYTES: usize = 8 << 20;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("El documento supera el límite de {0} bytes.")]
    DocumentTooLarge(usize),
    #[error("{0}")]
    Invalid(String),
    #[error("SQLite: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Storage lock unavailable")]
    Lock,
}

pub type Result<T> = std::result::Result<T, Error>;
