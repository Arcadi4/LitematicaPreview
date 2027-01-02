//! Blocking HTTP downloads through the client that `self_update` brings.

use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use self_update::Download;

/// Identifies the app and its repository, as Modrinth's API asks of its clients.
pub(crate) const USER_AGENT: &str =
    concat!("Arcadi4/LitematicaPreview/", env!("CARGO_PKG_VERSION"));
/// Fits every JSON document and checksum list the app reads.
pub(crate) const MAX_METADATA_BYTES: u64 = 8 * 1024 * 1024;

/// A response of more than `limit` bytes is an error.
pub(crate) fn fetch(
    url: &str,
    accept: &str,
    timeout: Duration,
    limit: u64,
) -> Result<Vec<u8>, String> {
    fetch_with_progress(url, accept, timeout, limit, |_| ())
}

/// Like [`fetch`], but tells `progress` each new percentage, if the server tells the size.
pub(crate) fn fetch_with_progress(
    url: &str,
    accept: &str,
    timeout: Duration,
    limit: u64,
    progress: impl Fn(u8) + Send + Sync + 'static,
) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    let told = AtomicU8::new(0);
    Download::from_url(url)
        .request_header("Accept", accept)
        .request_header("Cache-Control", "no-cache")
        .request_header("User-Agent", USER_AGENT)
        .timeout(timeout)
        .max_download_size(limit)
        .progress_callback(move |done, total| {
            let Some(total) = total else {
                return;
            };
            let percent = (done.min(total) * 100 / total) as u8;
            if told.swap(percent, Ordering::Relaxed) != percent {
                progress(percent);
            }
        })
        .download_to(&mut bytes)
        .map_err(|error| error.to_string())?;
    Ok(bytes)
}
