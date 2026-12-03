use crate::{
    store::{now, LocalStore},
    CommandResult,
};
use reqwest::{Client, Response, StatusCode};
use rusqlite::{params, OptionalExtension};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;
use umd_core::{CatalogDocument, CatalogItem, MAX_CRAWLER_UPLOAD_BYTES};
use url::{Host, Url};

const UPLOAD_PATH: &str = "/api/v1/crawler/catalog";

#[derive(Clone)]
pub(crate) struct Upload {
    client: Client,
    wake: Arc<Notify>,
    error: Arc<Mutex<Option<String>>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UploadStatus {
    server: Option<String>,
    pending: i64,
    error: Option<String>,
}

struct Pending {
    id: i64,
    endpoint: String,
    token: String,
    item: String,
}

fn endpoint(address: &str) -> CommandResult<Url> {
    let address = address.trim().trim_end_matches('/');
    let host = if address.contains("://") {
        address.to_owned()
    } else {
        format!("https://{address}")
    };
    let mut url = Url::parse(&host).map_err(|_| "Ingresá una dirección de servidor válida.")?;
    let loopback = match url.host() {
        Some(Host::Domain(host)) => host == "localhost",
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    if url.host().is_none()
        || !(url.scheme() == "https" || url.scheme() == "http" && loopback)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !matches!(url.path(), "/" | "/api/v1")
    {
        return Err("Ingresá la dirección base HTTPS del servidor UMD.".into());
    }
    url.set_path(UPLOAD_PATH);
    Ok(url)
}

impl LocalStore {
    pub(crate) fn enqueue_upload(
        &self,
        provider: &str,
        external: &str,
        item: &CatalogItem,
    ) -> CommandResult<bool> {
        let db = self.db()?;
        let endpoint: Option<String> = db
            .query_row(
                "SELECT endpoint FROM upload_target WHERE slot=1",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(|err| err.to_string())?;
        let Some(endpoint) = endpoint else {
            return Ok(false);
        };
        if item.deleted || !umd_core::provider_reference(external) {
            return Ok(false);
        }
        let mut item = item.clone();
        item.metadata
            .insert("onlineProviders".into(), json!({(provider): external}));
        let encoded = serde_json::to_string(&item).map_err(|err| err.to_string())?;
        db.execute(
            "INSERT OR REPLACE INTO upload_queue(endpoint,provider,external,item) VALUES(?1,?2,?3,?4)",
            params![endpoint, provider, external, encoded],
        ).map_err(|err| err.to_string())?;
        Ok(true)
    }

    fn next_upload(&self) -> CommandResult<Option<Pending>> {
        self.db()?
            .query_row(
                "SELECT q.id, q.endpoint, t.token, q.item FROM upload_target t
             JOIN upload_queue q ON q.endpoint=t.endpoint WHERE t.slot=1 AND q.retry_at<=?1
             ORDER BY q.retry_at, q.id LIMIT 1",
                [now()],
                |r| {
                    Ok(Pending {
                        id: r.get(0)?,
                        endpoint: r.get(1)?,
                        token: r.get(2)?,
                        item: r.get(3)?,
                    })
                },
            )
            .optional()
            .map_err(|err| err.to_string())
    }

    fn finish_upload(&self, id: i64, retry_in: Option<i64>) -> CommandResult<()> {
        let db = self.db()?;
        match retry_in {
            Some(delay) => db.execute(
                "UPDATE upload_queue SET retry_at=?2 WHERE id=?1",
                params![id, now() + delay],
            ),
            None => db.execute("DELETE FROM upload_queue WHERE id=?1", [id]),
        }
        .map(|_| ())
        .map_err(|err| err.to_string())
    }
}

impl Upload {
    pub(crate) fn new() -> CommandResult<Self> {
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(25))
            .build()
            .map_err(|_| "No se pudo preparar la conexión con el servidor.")?;
        Ok(Self {
            client,
            wake: Arc::new(Notify::new()),
            error: Arc::new(Mutex::new(None)),
        })
    }

    pub(crate) async fn configure(
        &self,
        store: LocalStore,
        address: Option<String>,
        key: Option<String>,
    ) -> CommandResult<()> {
        let target = if let Some(address) = address {
            let url = endpoint(&address)?;
            let key = key.unwrap_or_default().trim().to_owned();
            if key.len() != 43
                || !key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            {
                return Err("Ingresá la clave de envío generada en Admin.".into());
            }
            let response = self
                .client
                .get(url.clone())
                .bearer_auth(&key)
                .send()
                .await
                .map_err(|_| "No se pudo conectar con el servidor UMD.")?;
            if !response.status().is_success() {
                return Err(status_message(response.status()));
            }
            if reply(response).await?["crawlerUpload"] != true {
                return Err("El servidor no confirmó el envío directo del crawler.".into());
            }
            Some((url, key))
        } else {
            None
        };
        tokio::task::spawn_blocking(move || -> CommandResult<()> {
            let mut db = store.db()?;
            let tx = db.transaction().map_err(|err| err.to_string())?;
            if let Some((url, token)) = target {
                tx.execute(
                    "INSERT OR REPLACE INTO upload_target(slot,endpoint,token) VALUES(1,?1,?2)",
                    params![url.as_str(), token],
                )
                .map_err(|err| err.to_string())?;
                tx.execute(
                    "UPDATE upload_queue SET retry_at=0 WHERE endpoint=?1",
                    [url.as_str()],
                )
                .map_err(|err| err.to_string())?;
            } else {
                tx.execute("DELETE FROM upload_target", [])
                    .map_err(|err| err.to_string())?;
            }
            tx.commit().map_err(|err| err.to_string())
        })
        .await
        .map_err(|err| err.to_string())??;
        self.set_error(None);
        self.wake();
        Ok(())
    }

    pub(crate) fn status(&self, store: &LocalStore) -> CommandResult<UploadStatus> {
        let configured: Option<(String, i64)> = store
            .db()?
            .query_row(
                "SELECT endpoint, (SELECT COUNT(*) FROM upload_queue q WHERE q.endpoint=t.endpoint)
             FROM upload_target t WHERE slot=1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|err| err.to_string())?;
        let (server, pending) = configured.map_or((None, 0), |(url, pending)| {
            (url.strip_suffix(UPLOAD_PATH).map(str::to_owned), pending)
        });
        let error = server
            .as_ref()
            .and_then(|_| self.error.lock().ok()?.clone());
        Ok(UploadStatus {
            server,
            pending,
            error,
        })
    }

    fn set_error(&self, message: Option<String>) {
        if let Ok(mut error) = self.error.lock() {
            *error = message;
        }
    }

    pub(crate) fn wake(&self) {
        self.wake.notify_one();
    }

    pub(crate) fn start(&self, store: LocalStore) {
        let upload = self.clone();
        tauri::async_runtime::spawn(async move {
            loop {
                let db = store.clone();
                let pending = tokio::task::spawn_blocking(move || db.next_upload())
                    .await
                    .map_err(|err| err.to_string())
                    .and_then(|result| result);
                let pending = match pending {
                    Ok(Some(pending)) => pending,
                    Ok(None) => {
                        tokio::select! {
                            _ = upload.wake.notified() => {},
                            _ = tokio::time::sleep(Duration::from_secs(8)) => {},
                        }
                        continue;
                    }
                    Err(error) => {
                        upload.set_error(Some(error));
                        tokio::time::sleep(Duration::from_secs(15)).await;
                        continue;
                    }
                };
                let id = pending.id;
                let result = upload.send(&store, pending).await;
                let (retry, delay) = match result {
                    Ok(()) => (None, 0),
                    Err((error, item_specific)) => {
                        upload.set_error(Some(error));
                        if item_specific {
                            (Some(600), 0)
                        } else {
                            (Some(30), 30)
                        }
                    }
                };
                let db = store.clone();
                match tokio::task::spawn_blocking(move || db.finish_upload(id, retry)).await {
                    Ok(Ok(())) if retry.is_none() => upload.set_error(None),
                    Ok(Ok(())) => {}
                    _ => {
                        upload.set_error(Some("No se pudo guardar el estado del envío.".into()));
                        tokio::time::sleep(Duration::from_secs(15)).await;
                    }
                }
                if delay != 0 {
                    tokio::time::sleep(Duration::from_secs(delay)).await;
                }
            }
        });
    }

    async fn send(&self, store: &LocalStore, pending: Pending) -> Result<(), (String, bool)> {
        let store = store.clone();
        let body = tokio::task::spawn_blocking(move || {
            let item = serde_json::from_str(&pending.item).map_err(|err| err.to_string())?;
            let mut document = CatalogDocument::new(vec![item]);
            document.source_label = Some("UMD WebView Crawler".into());
            let (bytes, _) = store.encode_document(document, false, MAX_CRAWLER_UPLOAD_BYTES)?;
            if bytes.len() > MAX_CRAWLER_UPLOAD_BYTES {
                return Err("Un título supera el tamaño máximo de envío.".into());
            }
            Ok(bytes)
        })
        .await
        .map_err(|_| ("No se pudo preparar el título para enviar.".into(), false))?
        .map_err(|error| (error, true))?;
        let response = self
            .client
            .post(&pending.endpoint)
            .bearer_auth(&pending.token)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body)
            .send()
            .await
            .map_err(|_| {
                (
                    "Servidor sin conexión. Se reintentará el envío.".into(),
                    false,
                )
            })?;
        let status = response.status();
        if !status.is_success() {
            return Err((
                status_message(status),
                matches!(status.as_u16(), 400 | 413 | 422),
            ));
        }
        if reply(response).await.map_err(|error| (error, false))?["imported"] != 1 {
            return Err((
                "El servidor no confirmó que recibió el título.".into(),
                false,
            ));
        }
        Ok(())
    }
}

fn status_message(status: StatusCode) -> String {
    match status.as_u16() {
        401 | 403 => "El servidor rechazó la clave de envío. Revisala en Admin.".into(),
        404 | 405 => "El servidor no ofrece el envío directo del crawler.".into(),
        413 => "El servidor rechazó un título por su tamaño.".into(),
        _ => format!(
            "El servidor respondió HTTP {}. El título quedó pendiente.",
            status.as_u16()
        ),
    }
}

async fn reply(mut response: Response) -> CommandResult<Value> {
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "No se pudo leer la respuesta del servidor.")?
    {
        if body.len() + chunk.len() > 8192 {
            return Err("Respuesta del servidor demasiado grande.".into());
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| "Respuesta del servidor inválida.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
    };

    #[tokio::test]
    async fn extracted_title_survives_restart_and_is_removed_only_after_acknowledgement() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let token = "a".repeat(43);
        let expected_token = token.clone();
        let cover = "https://images.example.org/cover.jpg";
        let cover_key = umd_core::CatalogThumbnailUrls::key(&Url::parse(cover).unwrap());
        let expected_cover = cover_key.clone();
        let server = std::thread::spawn(move || {
            for (method, status, reply) in [
                ("GET", "200 OK", r#"{"crawlerUpload":true}"#),
                ("POST", "503 Service Unavailable", "{}"),
                ("POST", "200 OK", r#"{"imported":1}"#),
            ] {
                let (stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(4)))
                    .unwrap();
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert_eq!(line.trim_end(), format!("{method} {UPLOAD_PATH} HTTP/1.1"));
                let mut authorization = false;
                let mut length = 0;
                loop {
                    line.clear();
                    assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    let (name, value) = line.split_once(':').unwrap();
                    if name.eq_ignore_ascii_case("authorization") {
                        authorization = value.trim() == format!("Bearer {expected_token}");
                    }
                    if name.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse().unwrap();
                    }
                }
                assert!(authorization);
                if method == "POST" {
                    let mut body = vec![0; length];
                    reader.read_exact(&mut body).unwrap();
                    let document =
                        CatalogDocument::parse_with_limit(&body, MAX_CRAWLER_UPLOAD_BYTES).unwrap();
                    assert_eq!(document.items[0].name, "Ficha actualizada");
                    assert_eq!(
                        document.items[0].metadata["onlineProviders"],
                        json!({"jkanime":"demo"})
                    );
                    assert!(
                        document.extra[umd_core::CATALOG_THUMBNAIL_IMAGES][&expected_cover]
                            .is_string()
                    );
                }
                write!(
                    reader.get_mut(),
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                )
                .unwrap();
            }
        });

        let dir = std::env::temp_dir().join(format!("umd-crawler-upload-{}", uuid::Uuid::new_v4()));
        let store = LocalStore::open(&dir).unwrap();
        let upload = Upload::new().unwrap();
        let mut item: CatalogItem = serde_json::from_value(
            json!({"name":"Ficha","mediaType":"movie","subtype":"anime_series"}),
        )
        .unwrap();
        item.metadata.insert("thumbnailRef".into(), json!(cover));
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
            .encode_image(&image::RgbImage::from_pixel(
                8,
                12,
                image::Rgb([42, 80, 105]),
            ))
            .unwrap();
        store.save_thumbnail(&cover_key, &jpeg).unwrap();
        assert!(!store.enqueue_upload("jkanime", "demo", &item).unwrap());
        upload
            .configure(store.clone(), Some(address), Some(token))
            .await
            .unwrap();
        store.enqueue_upload("jkanime", "demo", &item).unwrap();
        let previous = store.next_upload().unwrap().unwrap();
        item.name = "Ficha actualizada".into();
        store.enqueue_upload("jkanime", "demo", &item).unwrap();
        store.finish_upload(previous.id, None).unwrap();
        drop(store);

        let store = LocalStore::open(&dir).unwrap();
        let pending = store.next_upload().unwrap().unwrap();
        let id = pending.id;
        assert!(upload.send(&store, pending).await.is_err());
        assert_eq!(upload.status(&store).unwrap().pending, 1);
        let pending = store.next_upload().unwrap().unwrap();
        upload.send(&store, pending).await.unwrap();
        store.finish_upload(id, None).unwrap();
        assert_eq!(upload.status(&store).unwrap().pending, 0);
        server.join().unwrap();
        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }
}
