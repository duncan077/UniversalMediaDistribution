use super::{bad, catalog_provider_links, import_document, internal};
use crate::{ApiError, ApiResult, ServerState, ThumbnailCache};
use axum::{
    body::to_bytes,
    extract::{Extension, Request, State},
    http::{header, HeaderMap, StatusCode},
    response::IntoResponse,
    routing::get,
    Json, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use subtle::ConstantTimeEq;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use umd_core::{CatalogDocument, MAX_CRAWLER_UPLOAD_BYTES};

pub(super) fn routes() -> Router<ServerState> {
    Router::new()
        .route("/api/v1/crawler/catalog", get(check).post(upload))
        .layer(Extension(Arc::new(Semaphore::new(2))))
}

pub(super) async fn rotate_key(State(state): State<ServerState>) -> Result<Json<Value>, ApiError> {
    let key = tokio::task::spawn_blocking(move || -> Result<String, ApiError> {
        let mut random = [0; 32];
        getrandom::fill(&mut random).map_err(internal)?;
        let key = URL_SAFE_NO_PAD.encode(random);
        let digest = Sha256::digest(key.as_bytes());
        state
            .admin
            .db()
            .map_err(internal)?
            .execute(
                "INSERT OR REPLACE INTO crawler_upload_key(slot, digest) VALUES(1, ?1)",
                [&digest[..]],
            )
            .map_err(internal)?;
        Ok(key)
    })
    .await
    .map_err(internal)??;
    Ok(Json(json!({"key": key})))
}

pub(super) async fn revoke_key(State(state): State<ServerState>) -> Result<Json<Value>, ApiError> {
    tokio::task::spawn_blocking(move || {
        state
            .admin
            .db()
            .map_err(internal)?
            .execute("DELETE FROM crawler_upload_key", [])
            .map_err(internal)
    })
    .await
    .map_err(internal)??;
    Ok(Json(json!({"configured": false})))
}

async fn authorize(state: &ServerState, headers: &HeaderMap) -> Result<(), ApiError> {
    let unauthorized = || {
        ApiError(
            StatusCode::UNAUTHORIZED,
            "Clave de envío del crawler inválida.".into(),
        )
    };
    let key = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .filter(|key| {
            key.len() == 43
                && key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        })
        .ok_or_else(unauthorized)?;
    let digest = Sha256::digest(key.as_bytes());
    let admin = state.admin.clone();
    let expected: Option<Vec<u8>> = tokio::task::spawn_blocking(move || {
        admin
            .db()
            .map_err(internal)?
            .query_row(
                "SELECT digest FROM crawler_upload_key WHERE slot=1",
                [],
                |r| r.get(0),
            )
            .optional()
            .map_err(internal)
    })
    .await
    .map_err(internal)??;
    if expected.is_some_and(|expected| bool::from(expected.as_slice().ct_eq(&digest[..]))) {
        Ok(())
    } else {
        Err(unauthorized())
    }
}

async fn check(
    State(state): State<ServerState>,
    Extension(permits): Extension<Arc<Semaphore>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let _permit = admit(permits)?;
    authorize(&state, &headers).await?;
    Ok(Json(json!({"crawlerUpload": true})))
}

fn admit(permits: Arc<Semaphore>) -> Result<OwnedSemaphorePermit, ApiError> {
    permits.try_acquire_owned().map_err(|_| {
        ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "Hay otros envíos de catálogo en curso.".into(),
        )
    })
}

async fn upload(
    State(state): State<ServerState>,
    Extension(cache): Extension<Option<ThumbnailCache>>,
    Extension(permits): Extension<Arc<Semaphore>>,
    request: Request,
) -> ApiResult {
    let permit = admit(permits)?;
    authorize(&state, request.headers()).await?;
    let limit = state.accounts.limits.json.min(MAX_CRAWLER_UPLOAD_BYTES);
    let body = to_bytes(request.into_body(), limit).await.map_err(|_| {
        ApiError(
            StatusCode::PAYLOAD_TOO_LARGE,
            "El envío supera el tamaño permitido.".into(),
        )
    })?;
    let reply = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let document = CatalogDocument::parse_with_limit(&body, limit)
            .map_err(|error| ApiError(StatusCode::BAD_REQUEST, error.to_string()))?;
        let [item] = document.items.as_slice() else {
            return Err(bad("Cada envío debe contener un título."));
        };
        if item.deleted || catalog_provider_links(item).next().is_none() {
            return Err(bad(
                "El título debe tener una referencia de proveedor válida.",
            ));
        }
        import_document(&state, cache, document, false)
    })
    .await
    .map_err(internal)??;
    Ok(Json(reply).into_response())
}
