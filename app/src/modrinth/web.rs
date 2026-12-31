//! Fetch directly from Modrinth. Only metadata and icons need a contiguous WASM buffer.

use std::time::Duration;

use js_sys::{Array, Date, Object, Promise, Uint8Array};
use sha2::{Digest, Sha512};
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    AbortSignal, Blob, File, ReadableStreamDefaultReader, ReadableStreamReadResult,
    RequestCredentials, RequestInit, RequestMode, RequestRedirect, Response,
};

use super::{
    API, ARCHIVE_TIMEOUT, DownloadError, Loader, MAX_ICON_BYTES, METADATA_TIMEOUT, Project,
    listings_url, parse_icon_urls, verify_sha512,
};
use crate::web::mesh::MAX_PACK_BYTES;

const MAX_METADATA_BYTES: u64 = 8 * 1024 * 1024;
const CDN: &str = "https://cdn.modrinth.com/";

pub(crate) async fn icon_urls(
    projects: &[&'static Project],
    signal: &AbortSignal,
) -> Result<Vec<(&'static str, String)>, DownloadError> {
    let listings = fetch_bytes(&listings_url(projects), signal, MAX_METADATA_BYTES).await?;
    parse_icon_urls(projects, &listings).map_err(DownloadError::Unreachable)
}

pub(crate) async fn icon(url: &str, signal: &AbortSignal) -> Result<Vec<u8>, DownloadError> {
    fetch_bytes(url, signal, MAX_ICON_BYTES).await
}

pub(crate) async fn download(
    project: &'static Project,
    loader: Loader,
    signal: &AbortSignal,
    progress: impl Fn(u64, Option<u64>),
) -> Result<File, DownloadError> {
    let versions = fetch_bytes(&project.versions_url(loader), signal, MAX_METADATA_BYTES).await?;
    let (name, file) = project.release(&versions)?;
    drop(versions);
    let mut body = Body::fetch(
        &file.url,
        signal,
        ARCHIVE_TIMEOUT,
        MAX_PACK_BYTES as u64,
        &name,
    )
    .await?;
    progress(0, body.total);

    // Keep immutable Blob parts in the browser. Hash bounded slices as they arrive, even if
    // a cached response comes back in one chunk. A resolved read() alone won't yield to input.
    let parts = Array::new();
    let batch = Array::new();
    let mut hash = Sha512::new();
    let mut buffer = vec![0; 128 * 1024];
    let mut work_ms = 0.0;
    let mut received = 0;
    while let Some(chunk) = body.next().await? {
        let mut started = Date::now();
        let mut start = 0;
        while start < chunk.length() {
            let end = (start + buffer.len() as u32).min(chunk.length());
            let part = chunk.subarray(start, end);
            let bytes = &mut buffer[..(end - start) as usize];
            part.copy_to(bytes);
            hash.update(bytes);
            batch.push(&part);
            received += u64::from(end - start);
            start = end;
            let now = Date::now();
            work_ms += now - started;
            started = now;
            if work_ms >= 8.0 {
                flush_batch(&batch, &parts)?;
                progress(received, body.total);
                yield_to_browser().await?;
                body.check_abort()?;
                work_ms = 0.0;
                started = Date::now();
            }
        }
    }
    verify_sha512(hash.finalize(), &file.hashes.sha512)?;
    if batch.length() > 0 {
        flush_batch(&batch, &parts)?;
        progress(received, body.total);
    }
    File::new_with_blob_sequence(&parts, &format!("{name}.zip")).map_err(DownloadError::from)
}

fn flush_batch(batch: &Array, parts: &Array) -> Result<(), DownloadError> {
    let blob = Blob::new_with_u8_array_sequence(batch)?;
    parts.push(&blob);
    batch.set_length(0);
    Ok(())
}

async fn yield_to_browser() -> Result<(), DownloadError> {
    let window = web_sys::window().unwrap();
    JsFuture::from(Promise::new(&mut |resolve, reject| {
        if let Err(error) = window.set_timeout_with_callback(&resolve) {
            let _ = reject.call1(&JsValue::UNDEFINED, &error);
        }
    }))
    .await?;
    Ok(())
}

async fn fetch_bytes(
    url: &str,
    signal: &AbortSignal,
    limit: u64,
) -> Result<Vec<u8>, DownloadError> {
    let mut body = Body::fetch(url, signal, METADATA_TIMEOUT, limit, "Modrinth").await?;
    let mut bytes = Vec::with_capacity(body.total.unwrap_or(0) as usize);
    while let Some(chunk) = body.next().await? {
        let offset = bytes.len();
        bytes.resize(body.received as usize, 0);
        chunk.copy_to(&mut bytes[offset..]);
    }
    Ok(bytes)
}

struct Body<'a> {
    reader: ReadableStreamDefaultReader,
    signal: AbortSignal,
    name: &'a str,
    limit: u64,
    total: Option<u64>,
    received: u64,
}

impl<'a> Body<'a> {
    async fn fetch(
        url: &str,
        signal: &AbortSignal,
        timeout: Duration,
        limit: u64,
        name: &'a str,
    ) -> Result<Self, DownloadError> {
        if !url.starts_with(API) && !url.starts_with(CDN) {
            return Err(DownloadError::DisallowedHost);
        }
        let timeout = AbortSignal::timeout_with_u32(timeout.as_millis() as u32);
        let signal = AbortSignal::any(&Array::of2(signal, &timeout));
        let init = RequestInit::new();
        init.set_signal(Some(&signal));
        init.set_mode(RequestMode::Cors);
        init.set_credentials(RequestCredentials::Omit);
        init.set_redirect(RequestRedirect::Error);
        let request = web_sys::window()
            .unwrap()
            .fetch_with_str_and_init(url, &init);
        let response: Response = JsFuture::from(request)
            .await
            .map_err(|_| request_error(&signal))?
            .unchecked_into();
        if !response.ok() {
            if let Some(stream) = response.body() {
                let _ = JsFuture::from(stream.cancel()).await;
            }
            return Err(DownloadError::Http {
                status: response.status(),
                reason: response.status_text(),
            });
        }
        let total = response
            .headers()
            .get("Content-Length")?
            .and_then(|s| s.parse().ok())
            .filter(|&n| n > 0);
        let stream = response
            .body()
            .ok_or_else(|| DownloadError::Empty(name.to_owned()))?;
        let reader = ReadableStreamDefaultReader::new(&stream)?;
        let body = Self {
            reader,
            signal,
            name,
            limit,
            total,
            received: 0,
        };
        if total.is_some_and(|size| size > limit) {
            return Err(body.too_large().await);
        }
        Ok(body)
    }

    async fn next(&mut self) -> Result<Option<Uint8Array>, DownloadError> {
        let read: ReadableStreamReadResult = JsFuture::from(self.reader.read())
            .await
            .map_err(|_| request_error(&self.signal))?
            .unchecked_into();
        self.check_abort()?;
        if read.get_done() == Some(true) {
            return Ok(None);
        }
        let chunk: Uint8Array = read.get_value().unchecked_into();
        self.received += u64::from(chunk.length());
        if self.received > self.limit {
            return Err(self.too_large().await);
        }
        Ok(Some(chunk))
    }

    fn check_abort(&self) -> Result<(), DownloadError> {
        if self.signal.aborted() {
            return Err(request_error(&self.signal));
        }
        Ok(())
    }

    async fn too_large(&self) -> DownloadError {
        let _ = JsFuture::from(self.reader.cancel()).await;
        DownloadError::TooLarge {
            name: self.name.to_owned(),
            limit: self.limit,
        }
    }
}

fn request_error(signal: &AbortSignal) -> DownloadError {
    // A rejected stream read may omit the timeout reason carried by the signal.
    if signal.aborted()
        && signal
            .reason()
            .dyn_ref::<js_sys::Error>()
            .is_some_and(|error| error.name() == "TimeoutError")
    {
        DownloadError::Timeout
    } else {
        DownloadError::Network
    }
}

impl From<JsValue> for DownloadError {
    fn from(error: JsValue) -> Self {
        Self::Unreachable(error.unchecked_into::<Object>().to_js_string().into())
    }
}
