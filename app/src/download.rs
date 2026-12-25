//! Blocking HTTP downloads through the client that `self_update` brings.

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
    let mut bytes = Vec::new();
    Download::from_url(url)
        .request_header("Accept", accept)
        .request_header("Cache-Control", "no-cache")
        .request_header("User-Agent", USER_AGENT)
        .timeout(timeout)
        .max_download_size(limit)
        .download_to(&mut bytes)
        .map_err(|error| error.to_string())?;
    Ok(bytes)
}
