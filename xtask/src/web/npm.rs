use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha512};

pub(super) struct Package {
    pub name: &'static str,
    pub tarball: &'static str,
    pub integrity: &'static str,
    pub offline: &'static str,
    pub cache: &'static str,
}

impl Package {
    /// Never execute npm install scripts. Extract only the pinned runtime and notices.
    pub fn extract(&self, target: &Path, bundle: &Path, members: &[&str]) -> Result<()> {
        let archive = self.verified_archive(target)?;
        fs::create_dir_all(bundle)?;
        super::run(
            Command::new("tar")
                .arg("-xzf")
                .arg(archive)
                .arg("--strip-components=1")
                .arg("-C")
                .arg(bundle)
                .args(members),
        )
        .with_context(|| format!("Extracting {} requires tar", self.name))
    }

    fn verified_archive(&self, target: &Path) -> Result<PathBuf> {
        if let Some(dir) = env::var_os(self.offline).filter(|dir| !dir.is_empty()) {
            let archive = PathBuf::from(dir).join(self.tarball);
            ensure!(
                self.matches_integrity(&archive)?,
                "{} does not match {}",
                archive.display(),
                self.integrity
            );
            return Ok(archive);
        }

        let cache = target.join(self.cache);
        let archive = cache.join(self.tarball);
        if archive.try_exists()? && self.matches_integrity(&archive)? {
            return Ok(archive);
        }

        fs::create_dir_all(&cache)?;
        let partial = tempfile::NamedTempFile::new_in(&cache)?.into_temp_path();
        let url = format!(
            "https://registry.npmjs.org/{}/-/{}",
            self.name, self.tarball
        );
        println!("Downloading {url}");
        super::run(
            Command::new("curl")
                .args([
                    "--fail",
                    "--location",
                    "--silent",
                    "--show-error",
                    "--retry",
                    "3",
                    "--connect-timeout",
                    "30",
                    "--max-filesize",
                ])
                .arg(super::MAX_ASSET_BYTES.to_string())
                .arg("--output")
                .arg(&partial)
                .arg(&url),
        )
        .with_context(|| {
            format!(
                "Downloading {} requires curl or a local copy in {}",
                self.name, self.offline
            )
        })?;
        ensure!(
            self.matches_integrity(&partial)?,
            "{url} does not match {}",
            self.integrity
        );
        partial
            .persist(&archive)
            .with_context(|| format!("Caching {}", self.name))?;
        Ok(archive)
    }

    fn matches_integrity(&self, path: &Path) -> Result<bool> {
        let size = fs::metadata(path)
            .with_context(|| format!("Reading {}", path.display()))?
            .len();
        if size > super::MAX_ASSET_BYTES {
            return Ok(false);
        }
        let mut hash = Sha512::new();
        super::hash_file(path, &mut hash)?;
        let mut integrity = String::with_capacity(self.integrity.len());
        integrity.push_str("sha512-");
        STANDARD.encode_string(hash.finalize(), &mut integrity);
        Ok(integrity == self.integrity)
    }
}
