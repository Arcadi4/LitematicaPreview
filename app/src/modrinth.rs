//! Packs the app recommends, and their icons and download from Modrinth.
//!
//! Archives always come unmodified from the file host Modrinth names, on the user's request.
//! Most licenses here forbid anyone else to distribute the pack, so never bundle or mirror one.

use std::fmt::{self, Write};
use std::time::Duration;

use serde::Deserialize;
use sha2::{Digest, Sha512};

use crate::download::{MAX_METADATA_BYTES, fetch, fetch_with_progress};
use crate::preview::MAX_TEXTURE_PACK_BYTES;

const API: &str = "https://api.modrinth.com/v2";
const METADATA_TIMEOUT: Duration = Duration::from_secs(30);
const ARCHIVE_TIMEOUT: Duration = Duration::from_secs(300);
/// Many times what Modrinth's scaled icons take.
const MAX_ICON_BYTES: u64 = 1024 * 1024;

pub(crate) struct Project {
    /// Stays the same when the author renames the project.
    pub(crate) id: &'static str,
    pub(crate) title: &'static str,
    pub(crate) author: &'static str,
    pub(crate) license: &'static str,
    pub(crate) about: fn() -> &'static str,
}

/// Texture packs that change a few blocks and belong above a full pack.
pub(crate) static ADD_ONS: [Project; 4] = [
    Project {
        id: "4ueVo9s5",
        title: "XK Redstone Display",
        author: "XeKr",
        license: "CC BY-NC-ND 4.0",
        about: || t!("packs.about.xk_redstone_display"),
    },
    Project {
        id: "RvfAlf4Z",
        title: "Redstone Tweaks",
        author: "RexxStone",
        license: "CC BY-NC-SA 4.0",
        about: || t!("packs.about.redstone_tweaks"),
    },
    Project {
        id: "FsygnwFm",
        title: "Visible Ores",
        author: "wBart",
        license: "All rights reserved",
        about: || t!("packs.about.visible_ores"),
    },
    Project {
        id: "dspVZXKP",
        title: "Fast Better Grass",
        author: "robotkoer",
        license: "MIT",
        about: || t!("packs.about.fast_better_grass"),
    },
];

/// Texture packs that cover most blocks.
pub(crate) static FULL_PACKS: [Project; 3] = [
    Project {
        id: "w0TnApzs",
        title: "Faithful 32x",
        author: "Faithful Resource Pack",
        license: "Faithful License",
        about: || t!("packs.about.faithful"),
    },
    Project {
        id: "rox3U8B6",
        title: "Bare Bones",
        author: "RobotPants",
        license: "All rights reserved",
        about: || t!("packs.about.bare_bones"),
    },
    Project {
        id: "E4PmmlqX",
        title: "JICKLUS",
        author: "jicklus",
        license: "All rights reserved",
        about: || t!("packs.about.jicklus"),
    },
];

pub(crate) static SHADER_PACKS: [Project; 6] = [
    Project {
        id: "HVnmMxH1",
        title: "Complementary Reimagined",
        author: "EminGT",
        license: "Complementary License",
        about: || t!("packs.about.complementary_reimagined"),
    },
    Project {
        id: "R6NEzAwj",
        title: "Complementary Unbound",
        author: "EminGT",
        license: "Complementary License",
        about: || t!("packs.about.complementary_unbound"),
    },
    Project {
        id: "Q1vvjJYV",
        title: "BSL Shaders",
        author: "CaptTatsu",
        license: "All rights reserved",
        about: || t!("packs.about.bsl"),
    },
    Project {
        id: "lLqFfGNs",
        title: "Photon",
        author: "sixthsurge",
        license: "Photon License",
        about: || {
            if cfg!(target_os = "macos") {
                t!("packs.about.photon_macos")
            } else {
                t!("packs.about.photon")
            }
        },
    },
    Project {
        id: "izsIPI7a",
        title: "MakeUp Ultra Fast",
        author: "KDXavier",
        license: "LGPL-3.0-or-later",
        about: || t!("packs.about.makeup"),
    },
    Project {
        id: "UaS8ROxa",
        title: "Miniature Shader",
        author: "ukrech",
        license: "MIT",
        about: || t!("packs.about.miniature"),
    },
];

/// What Modrinth calls the software a version is made for.
#[derive(Clone, Copy)]
pub(crate) enum Loader {
    Minecraft,
    Iris,
}

pub(crate) struct Archive {
    pub(crate) name: String,
    pub(crate) bytes: Vec<u8>,
}

pub(crate) enum DownloadError {
    Unreachable(String),
    InvalidVersions(serde_json::Error),
    NoRelease,
    HashMismatch,
    Install(String),
}

impl fmt::Display for DownloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreachable(error) => f.write_str(&t!("packs.error.modrinth", error = error)),
            Self::InvalidVersions(error) => {
                f.write_str(&t!("packs.error.invalid_versions", error = error))
            }
            Self::NoRelease => f.write_str(t!("packs.error.no_release")),
            Self::HashMismatch => f.write_str(t!("packs.error.hash_mismatch")),
            Self::Install(error) => f.write_str(error),
        }
    }
}

#[derive(Deserialize)]
struct Version {
    version_number: String,
    version_type: String,
    files: Vec<File>,
}

#[derive(Deserialize)]
struct File {
    url: String,
    primary: bool,
    hashes: Hashes,
}

#[derive(Deserialize)]
struct Hashes {
    sha512: String,
}

#[derive(Deserialize)]
struct Listing {
    id: String,
    icon_url: Option<String>,
}

impl Project {
    pub(crate) fn page(&self) -> String {
        format!("https://modrinth.com/project/{}", self.id)
    }

    /// The newest release, checked against the hash Modrinth publishes for it. `progress` gets
    /// each new percentage of the archive.
    pub(crate) fn download(
        &self,
        loader: Loader,
        progress: impl Fn(u8) + Send + Sync + 'static,
    ) -> Result<Archive, DownloadError> {
        let loader = match loader {
            Loader::Minecraft => "minecraft",
            Loader::Iris => "iris",
        };
        let url = format!(
            "{API}/project/{}/version?include_changelog=false&loaders=%5B%22{loader}%22%5D",
            self.id
        );
        let versions = fetch(
            &url,
            "application/json",
            METADATA_TIMEOUT,
            MAX_METADATA_BYTES,
        )
        .map_err(DownloadError::Unreachable)?;
        let versions = serde_json::from_slice(&versions).map_err(DownloadError::InvalidVersions)?;
        let (version, file) = newest_release(versions).ok_or(DownloadError::NoRelease)?;
        let bytes = fetch_with_progress(
            &file.url,
            "*/*",
            ARCHIVE_TIMEOUT,
            MAX_TEXTURE_PACK_BYTES,
            progress,
        )
        .map_err(DownloadError::Unreachable)?;
        if !matches_sha512(&bytes, &file.hashes.sha512) {
            return Err(DownloadError::HashMismatch);
        }
        Ok(Archive {
            name: format!("{} {version}", self.title),
            bytes,
        })
    }
}

/// Where the icons of `projects` are, by project ID. Leaves out projects without an icon.
pub(crate) fn icon_urls(projects: &[&Project]) -> Result<Vec<(&'static str, String)>, String> {
    let ids: Vec<_> = projects
        .iter()
        .map(|project| format!("%22{}%22", project.id))
        .collect();
    let listings = fetch(
        &format!("{API}/projects?ids=%5B{}%5D", ids.join(",")),
        "application/json",
        METADATA_TIMEOUT,
        MAX_METADATA_BYTES,
    )?;
    let listings: Vec<Listing> =
        serde_json::from_slice(&listings).map_err(|error| error.to_string())?;
    Ok(listings
        .into_iter()
        .filter_map(|listing| {
            let project = projects.iter().find(|project| project.id == listing.id)?;
            Some((project.id, listing.icon_url?))
        })
        .collect())
}

pub(crate) fn icon(url: &str) -> Result<Vec<u8>, String> {
    fetch(url, "image/*", METADATA_TIMEOUT, MAX_ICON_BYTES)
}

/// `versions` is in Modrinth's order, newest first.
fn newest_release(versions: Vec<Version>) -> Option<(String, File)> {
    let version = versions
        .into_iter()
        .find(|version| version.version_type == "release")?;
    let mut files = version.files;
    let primary = files.iter().position(|file| file.primary).unwrap_or(0);
    (primary < files.len()).then(|| (version.version_number, files.swap_remove(primary)))
}

fn matches_sha512(bytes: &[u8], expected: &str) -> bool {
    let mut hex = String::with_capacity(expected.len());
    for byte in Sha512::digest(bytes) {
        let _ = write!(hex, "{byte:02x}");
    }
    hex.eq_ignore_ascii_case(expected)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_primary_file_of_the_newest_release_is_chosen() {
        let versions = r#"[
            {"version_number": "3-beta", "version_type": "beta", "files": [
                {"url": "beta", "primary": true, "hashes": {"sha512": ""}}
            ]},
            {"version_number": "2", "version_type": "release", "files": [
                {"url": "extra", "primary": false, "hashes": {"sha512": ""}},
                {"url": "pack", "primary": true, "hashes": {"sha512": ""}}
            ]},
            {"version_number": "1", "version_type": "release", "files": [
                {"url": "old", "primary": true, "hashes": {"sha512": ""}}
            ]}
        ]"#;
        let (version, file) = newest_release(serde_json::from_str(versions).unwrap()).unwrap();
        assert_eq!((version.as_str(), file.url.as_str()), ("2", "pack"));
        assert!(newest_release(Vec::new()).is_none());
    }

    #[test]
    fn only_the_published_bytes_match_their_hash() {
        let published = "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a\
                         2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f";
        assert!(matches_sha512(b"abc", published));
        assert!(!matches_sha512(b"abd", published));
        assert!(!matches_sha512(b"abc", &published[..64]));
        assert!(!matches_sha512(b"abc", ""));
    }

    #[test]
    #[ignore = "Downloads every recommended pack from Modrinth"]
    fn every_recommended_pack_downloads() {
        let textures = ADD_ONS.iter().chain(&FULL_PACKS);
        let packs = textures
            .map(|project| (project, Loader::Minecraft))
            .chain(SHADER_PACKS.iter().map(|project| (project, Loader::Iris)));
        for (project, loader) in packs {
            let archive = project
                .download(loader, |_| ())
                .unwrap_or_else(|error| panic!("{}: {error}", project.title));
            match loader {
                Loader::Minecraft => {
                    crate::preview::validate_texture_pack(&archive.name, &archive.bytes)
                }
                Loader::Iris => crate::shader_packs_ui::validate(&archive.name, &archive.bytes),
            }
            .unwrap();
        }
    }
}
