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
) -> Result<Vec<(&'static str, String)>, String> {
    let listings = fetch_bytes(&listings_url(projects), signal, MAX_METADATA_BYTES).await?;
    parse_icon_urls(projects, &listings)
}

pub(crate) async fn icon(url: &str, signal: &AbortSignal) -> Result<Vec<u8>, String> {
    fetch_bytes(url, signal, MAX_ICON_BYTES).await
}

pub(crate) async fn download(
    project: &'static Project,
    loader: Loader,
    signal: &AbortSignal,
    progress: impl Fn(u64, Option<u64>),
) -> Result<File, String> {
    let versions = fetch_bytes(&project.versions_url(loader), signal, MAX_METADATA_BYTES)
        .await
        .map_err(unreachable)?;
    let (name, file) = project.release(&versions).map_err(|e| e.to_string())?;
    drop(versions);
    let mut body = Body::fetch(
        &file.url,
        signal,
        ARCHIVE_TIMEOUT,
        MAX_PACK_BYTES as u64,
        &name,
    )
    .await
    .map_err(unreachable)?;
    progress(0, body.total);

    // Keep immutable Blob parts in the browser. Hash bounded slices as they arrive, even if
    // a cached response comes back in one chunk. A resolved read() alone won't yield to input.
    let parts = Array::new();
    let batch = Array::new();
    let mut hash = Sha512::new();
    let mut buffer = vec![0; 128 * 1024];
    let mut turn = Date::now();
    let mut received = 0;
    while let Some(chunk) = body.next().await.map_err(unreachable)? {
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
            if Date::now() - turn >= 8.0 {
                flush_batch(&batch, &parts)?;
                progress(received, body.total);
                yield_to_browser().await?;
                body.check_abort().map_err(unreachable)?;
                turn = Date::now();
            }
        }
    }
    verify_sha512(hash.finalize(), &file.hashes.sha512).map_err(|e| e.to_string())?;
    if batch.length() > 0 {
        flush_batch(&batch, &parts)?;
        progress(received, body.total);
    }
    File::new_with_blob_sequence(&parts, &format!("{name}.zip")).map_err(js_error)
}

fn flush_batch(batch: &Array, parts: &Array) -> Result<(), String> {
    let blob = Blob::new_with_u8_array_sequence(batch).map_err(js_error)?;
    parts.push(&blob);
    batch.set_length(0);
    Ok(())
}

async fn yield_to_browser() -> Result<(), String> {
    let window = web_sys::window().unwrap();
    JsFuture::from(Promise::new(&mut |resolve, reject| {
        if let Err(error) = window.set_timeout_with_callback(&resolve) {
            let _ = reject.call1(&JsValue::UNDEFINED, &error);
        }
    }))
    .await
    .map_err(js_error)?;
    Ok(())
}

async fn fetch_bytes(url: &str, signal: &AbortSignal, limit: u64) -> Result<Vec<u8>, String> {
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
    ) -> Result<Self, String> {
        if !url.starts_with(API) && !url.starts_with(CDN) {
            return Err(t!("packs.error.invalid_versions", error = "URL"));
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
            .map_err(js_error)?
            .unchecked_into();
        if !response.ok() {
            if let Some(stream) = response.body() {
                let _ = JsFuture::from(stream.cancel()).await;
            }
            return Err(format!(
                "HTTP {} {}",
                response.status(),
                response.status_text()
            ));
        }
        let total = response
            .headers()
            .get("Content-Length")
            .map_err(js_error)?
            .and_then(|s| s.parse().ok())
            .filter(|&n| n > 0);
        let stream = response
            .body()
            .ok_or_else(|| t!("web_io.file.empty", name = name))?;
        let reader = ReadableStreamDefaultReader::new(&stream).map_err(js_error)?;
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

    async fn next(&mut self) -> Result<Option<Uint8Array>, String> {
        let read: ReadableStreamReadResult = JsFuture::from(self.reader.read())
            .await
            .map_err(js_error)?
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

    fn check_abort(&self) -> Result<(), String> {
        if self.signal.aborted() {
            return Err(js_error(self.signal.reason()));
        }
        Ok(())
    }

    async fn too_large(&self) -> String {
        let _ = JsFuture::from(self.reader.cancel()).await;
        t!(
            "web_io.file.too_large",
            name = self.name,
            limit = self.limit >> 20
        )
    }
}

fn js_error(error: JsValue) -> String {
    error.unchecked_into::<Object>().to_js_string().into()
}

fn unreachable(error: String) -> String {
    DownloadError::Unreachable(error).to_string()
}
