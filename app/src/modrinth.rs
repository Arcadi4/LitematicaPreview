//! Packs the app recommends, and their icons and download from Modrinth.
//!
//! Archives always come unmodified from the file host Modrinth names, on the user's request.
//! Most licenses here forbid anyone else to distribute the pack, so never bundle or mirror one.

use std::fmt::{self, Write};
use std::time::Duration;

use serde::Deserialize;
#[cfg(any(test, not(target_arch = "wasm32")))]
use sha2::Digest;
use sha2::Sha512;

#[cfg(not(target_arch = "wasm32"))]
use crate::desktop::download::{MAX_METADATA_BYTES, fetch, fetch_with_progress};
#[cfg(not(target_arch = "wasm32"))]
use crate::desktop::preview::MAX_TEXTURE_PACK_BYTES;

#[cfg(target_arch = "wasm32")]
pub(crate) mod web;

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
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Loader {
    Minecraft,
    Iris,
}

pub(crate) type Section = (Option<fn() -> &'static str>, &'static [Project]);

impl Loader {
    pub(crate) fn sections(self) -> &'static [Section] {
        static TEXTURES: [Section; 2] = [
            (Some(|| t!("packs.recommended.add_ons")), &ADD_ONS),
            (Some(|| t!("packs.recommended.full")), &FULL_PACKS),
        ];
        static SHADERS: [Section; 1] = [(None, &SHADER_PACKS)];
        match self {
            Self::Minecraft => &TEXTURES,
            Self::Iris => &SHADERS,
        }
    }

    pub(crate) fn projects(self) -> Vec<&'static Project> {
        self.sections()
            .iter()
            .flat_map(|(_, projects)| *projects)
            .collect()
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct Archive {
    pub(crate) name: String,
    pub(crate) bytes: Vec<u8>,
}

pub(crate) enum DownloadError {
    Unreachable(String),
    InvalidVersions(serde_json::Error),
    NoRelease,
    HashMismatch,
    #[cfg(target_arch = "wasm32")]
    Network,
    #[cfg(target_arch = "wasm32")]
    Timeout,
    #[cfg(target_arch = "wasm32")]
    DisallowedHost,
    #[cfg(target_arch = "wasm32")]
    Http {
        status: u16,
        reason: String,
    },
    #[cfg(target_arch = "wasm32")]
    Empty(String),
    #[cfg(target_arch = "wasm32")]
    TooLarge {
        name: String,
        limit: u64,
    },
    #[cfg(not(target_arch = "wasm32"))]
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
            #[cfg(target_arch = "wasm32")]
            Self::Network => f.write_str(t!("packs.error.network")),
            #[cfg(target_arch = "wasm32")]
            Self::Timeout => f.write_str(t!("packs.error.timeout")),
            #[cfg(target_arch = "wasm32")]
            Self::DisallowedHost => f.write_str(t!("packs.error.disallowed_host")),
            #[cfg(target_arch = "wasm32")]
            Self::Http { status, reason } => {
                let reason = reason.trim();
                let space = if reason.is_empty() { "" } else { " " };
                f.write_str(&t!(
                    "packs.error.modrinth",
                    error = format_args!("HTTP {status}{space}{reason}")
                ))
            }
            #[cfg(target_arch = "wasm32")]
            Self::Empty(name) => f.write_str(&t!("web_io.file.empty", name = name)),
            #[cfg(target_arch = "wasm32")]
            Self::TooLarge { name, limit } => f.write_str(&t!(
                "web_io.file.too_large",
                name = name,
                limit = limit >> 20
            )),
            #[cfg(not(target_arch = "wasm32"))]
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

    fn versions_url(&self, loader: Loader) -> String {
        let loader = match loader {
            Loader::Minecraft => "minecraft",
            Loader::Iris => "iris",
        };
        format!(
            "{API}/project/{}/version?include_changelog=false&loaders=%5B%22{loader}%22%5D",
            self.id
        )
    }

    fn release(&self, versions: &[u8]) -> Result<(String, File), DownloadError> {
        let versions = serde_json::from_slice(versions).map_err(DownloadError::InvalidVersions)?;
        let (version, file) = newest_release(versions).ok_or(DownloadError::NoRelease)?;
        Ok((format!("{} {version}", self.title), file))
    }

    /// The newest release, checked against the hash Modrinth publishes for it. `progress` gets
    /// each new percentage of the archive.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn download(
        &self,
        loader: Loader,
        progress: impl Fn(u8) + Send + Sync + 'static,
    ) -> Result<Archive, DownloadError> {
        let versions = fetch(
            &self.versions_url(loader),
            "application/json",
            METADATA_TIMEOUT,
            MAX_METADATA_BYTES,
        )
        .map_err(DownloadError::Unreachable)?;
        let (name, file) = self.release(&versions)?;
        let bytes = fetch_with_progress(
            &file.url,
            "*/*",
            ARCHIVE_TIMEOUT,
            MAX_TEXTURE_PACK_BYTES,
            progress,
        )
        .map_err(DownloadError::Unreachable)?;
        verify_sha512(Sha512::digest(&bytes), &file.hashes.sha512)?;
        Ok(Archive { name, bytes })
    }
}

fn listings_url(projects: &[&Project]) -> String {
    let mut url = format!("{API}/projects?ids=%5B");
    for (i, project) in projects.iter().enumerate() {
        if i != 0 {
            url.push(',');
        }
        let _ = write!(url, "%22{}%22", project.id);
    }
    url.push_str("%5D");
    url
}

/// Where the icons of `projects` are, by project ID. Leaves out projects without an icon.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn icon_urls(projects: &[&Project]) -> Result<Vec<(&'static str, String)>, String> {
    let listings = fetch(
        &listings_url(projects),
        "application/json",
        METADATA_TIMEOUT,
        MAX_METADATA_BYTES,
    )?;
    parse_icon_urls(projects, &listings)
}

fn parse_icon_urls(
    projects: &[&Project],
    listings: &[u8],
) -> Result<Vec<(&'static str, String)>, String> {
    let listings: Vec<Listing> = serde_json::from_slice(listings).map_err(|e| e.to_string())?;
    Ok(listings
        .into_iter()
        .filter_map(|listing| {
            let project = projects.iter().find(|project| project.id == listing.id)?;
            Some((project.id, listing.icon_url?))
        })
        .collect())
}

#[cfg(not(target_arch = "wasm32"))]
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

fn verify_sha512(
    digest: sha2::digest::Output<Sha512>,
    expected: &str,
) -> Result<(), DownloadError> {
    let mut hex = String::with_capacity(128);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    if hex.eq_ignore_ascii_case(expected) {
        Ok(())
    } else {
        Err(DownloadError::HashMismatch)
    }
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
        assert!(verify_sha512(Sha512::digest(b"abc"), published).is_ok());
        assert!(verify_sha512(Sha512::digest(b"abd"), published).is_err());
        assert!(verify_sha512(Sha512::digest(b"abc"), &published[..64]).is_err());
        assert!(verify_sha512(Sha512::digest(b"abc"), "").is_err());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    #[ignore = "Downloads every recommended pack from Modrinth"]
    fn every_recommended_pack_downloads() {
        let packs = [Loader::Minecraft, Loader::Iris]
            .into_iter()
            .flat_map(|loader| loader.projects().into_iter().map(move |p| (p, loader)));
        for (project, loader) in packs {
            let archive = project
                .download(loader, |_| ())
                .unwrap_or_else(|error| panic!("{}: {error}", project.title));
            match loader {
                Loader::Minecraft => {
                    crate::desktop::preview::validate_texture_pack(&archive.name, &archive.bytes)
                }
                Loader::Iris => {
                    crate::desktop::shader_packs_ui::validate(&archive.name, &archive.bytes)
                }
            }
            .unwrap();
        }
    }
}
