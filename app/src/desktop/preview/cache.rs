//! Disposable parsed overlays. The library ZIP remains the source of truth.

use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};

use nucleation::meshing::ResourcePackSource;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::MAX_TEXTURE_PACK_BYTES;
use crate::desktop::texture_packs::TexturePackState;

// Bump when the archive format or the ZIP import rules change.
const VERSION: &[u8; 8] = b"LTPACK\0\x01";
const HEADER_BYTES: usize = VERSION.len() + 32 + 32;
const MAX_INDEX_BYTES: u64 = 4 * 1024 * 1024;

fn file_len(path: &Path) -> Option<u64> {
    let metadata = path.symlink_metadata().ok()?;
    metadata.is_file().then_some(metadata.len())
}

// Removal must still find the slot after the ZIP and its index entry are gone.
fn slot(path: &Path) -> Option<PathBuf> {
    let id = path.file_name()?.to_str()?.strip_suffix(".zip")?;
    Uuid::try_parse(id).ok()?;
    let library = path.parent()?;
    if !library.symlink_metadata().ok()?.is_dir() {
        return None;
    }
    file_len(&library.join("library.json"))?;
    let directory = library.join("pack-cache");
    match directory.symlink_metadata() {
        Ok(metadata) if metadata.is_dir() => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        _ => return None, // In particular, never follow a redirected cache directory.
    }
    Some(directory.join(format!("{id}.pack")))
}

// A preview can also point directly at a user's ZIP outside the library.
fn installed(path: &Path, zip: &[u8]) -> Option<()> {
    let len = file_len(path)?;
    if len != zip.len() as u64 || len > MAX_TEXTURE_PACK_BYTES {
        return None;
    }
    let index = path.parent()?.join("library.json");
    if file_len(&index)? > MAX_INDEX_BYTES {
        return None;
    }
    let file = File::open(index).ok()?.take(MAX_INDEX_BYTES);
    let state: TexturePackState = serde_json::from_reader(BufReader::new(file)).ok()?;
    let id = path.file_stem()?.to_str()?;
    state.packs.iter().any(|pack| pack.id == id).then_some(())
}

pub(crate) fn load(path: &Path, zip: &[u8]) -> Option<ResourcePackSource> {
    let entry = slot(path)?;
    let size = file_len(&entry)?;
    if size <= HEADER_BYTES as u64 || size > MAX_TEXTURE_PACK_BYTES {
        return None;
    }
    installed(path, zip)?;
    let mut file = File::open(entry).ok()?;
    let mut header = [0; HEADER_BYTES];
    file.read_exact(&mut header).ok()?;
    let (version, hashes) = header.split_at(VERSION.len());
    let (source, checksum) = hashes.split_at(32);
    if version != VERSION || source != &Sha256::digest(zip)[..] {
        return None;
    }

    let len = size as usize - HEADER_BYTES;
    let mut payload = Vec::new();
    payload.try_reserve_exact(len + 1).ok()?;
    file.take(len as u64 + 1).read_to_end(&mut payload).ok()?;
    if payload.len() != len || checksum != &Sha256::digest(&payload)[..] {
        return None;
    }
    let pack = litematica_pack_archive::decode(&payload).ok()?;
    Some(ResourcePackSource::from_resource_pack(pack))
}

fn write_entry(mut file: File, zip: &[u8], payload: &[u8]) -> io::Result<()> {
    file.write_all(VERSION)?;
    file.write_all(&Sha256::digest(zip))?;
    file.write_all(&Sha256::digest(payload))?;
    file.write_all(payload)
}

pub(crate) fn store(path: &Path, zip: &[u8], pack: &ResourcePackSource) {
    let Some(entry) = slot(path) else { return };
    if installed(path, zip).is_none() {
        return;
    }
    let directory = entry.parent().unwrap();
    if let Err(error) = fs::create_dir(directory)
        && error.kind() != io::ErrorKind::AlreadyExists
    {
        return;
    }
    let Ok(payload) = litematica_pack_archive::encode(pack.pack()) else {
        return;
    };
    if payload.len() + HEADER_BYTES > MAX_TEXTURE_PACK_BYTES as usize {
        return;
    }

    // Writers never share a temporary file. Only publish a complete archive.
    let temporary = directory.join(format!("{}.tmp", Uuid::new_v4()));
    let Ok(file) = File::create_new(&temporary) else {
        return;
    };
    if write_entry(file, zip, &payload).is_err() || fs::rename(&temporary, &entry).is_err() {
        let _ = fs::remove_file(temporary);
    } else if file_len(path).is_none() {
        // Uninstall can finish while this worker is encoding or writing.
        remove(path);
    }
}

pub(crate) fn remove(path: &Path) {
    if let Some(entry) = slot(path) {
        let _ = fs::remove_file(entry);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::preview::{parse_texture_pack, tests::resource_pack};

    struct Fixture {
        root: PathBuf,
        path: PathBuf,
        zip: Vec<u8>,
        pack: ResourcePackSource,
    }

    impl Fixture {
        fn new() -> Self {
            let id = Uuid::new_v4();
            let root = std::env::temp_dir().join(format!("litematica-pack-cache-{id}"));
            fs::create_dir(&root).unwrap();
            let path = root.join(format!("{id}.zip"));
            let zip = resource_pack(&[("stone", [1, 2, 3, 255])]);
            let pack = parse_texture_pack("Stone", &zip).unwrap();
            fs::write(&path, &zip).unwrap();
            fs::write(
                root.join("library.json"),
                format!(r#"{{"packs":[{{"id":"{id}","name":"Stone"}}]}}"#),
            )
            .unwrap();
            Self {
                root,
                path,
                zip,
                pack,
            }
        }

        fn store(&self) {
            store(&self.path, &self.zip, &self.pack);
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn same_length_replacement_needs_its_own_overlay() {
        let fixture = Fixture::new();
        let path = &fixture.path;
        assert!(load(path, &fixture.zip).is_none());
        fixture.store();
        let replacement = resource_pack(&[("stone", [4, 5, 6, 255])]);
        assert_eq!(replacement.len(), fixture.zip.len());
        fs::write(path, &replacement).unwrap();
        assert!(load(path, &replacement).is_none());
        let pack = parse_texture_pack("New stone", &replacement).unwrap();
        store(path, &replacement, &pack);
        assert_eq!(
            load(path, &replacement)
                .unwrap()
                .get_texture_pixels("minecraft:block/stone"),
            Some([4, 5, 6, 255].as_slice())
        );
    }

    #[test]
    fn old_truncated_or_corrupt_entries_are_misses() {
        let fixture = Fixture::new();
        fixture.store();
        let entry = slot(&fixture.path).unwrap();
        let mut bytes = fs::read(&entry).unwrap();
        let hit = || load(&fixture.path, &fixture.zip).is_some();
        assert!(hit());
        for offset in [VERSION.len() - 1, HEADER_BYTES - 1, bytes.len() - 1] {
            bytes[offset] ^= 1;
            fs::write(&entry, &bytes).unwrap();
            assert!(!hit());
            bytes[offset] ^= 1;
        }
        for end in [3, bytes.len() - 1] {
            fs::write(&entry, &bytes[..end]).unwrap();
            assert!(!hit());
        }
        fixture.store();
        assert!(hit());
    }

    #[test]
    fn uninstall_prevents_late_writes_and_cache_only_loads() {
        let fixture = Fixture::new();
        fixture.store();
        let entry = slot(&fixture.path).unwrap();
        assert!(entry.is_file());
        fs::remove_file(&fixture.path).unwrap();
        assert!(load(&fixture.path, &fixture.zip).is_none());
        remove(&fixture.path);
        fixture.store();
        assert!(!entry.exists());
    }

    #[test]
    fn unmanaged_zips_and_unavailable_cache_directories_are_left_alone() {
        let fixture = Fixture::new();
        let directory = fixture.root.join("pack-cache");
        for name in [
            "original.zip".to_string(),
            format!("{}.zip", Uuid::new_v4()),
        ] {
            let other = fixture.root.join(name);
            fs::write(&other, &fixture.zip).unwrap();
            store(&other, &fixture.zip, &fixture.pack);
            assert!(!directory.exists());
        }
        fs::write(&directory, b"unrelated").unwrap();
        fixture.store();
        assert!(load(&fixture.path, &fixture.zip).is_none());
        remove(&fixture.path);
        assert_eq!(fs::read(directory).unwrap(), b"unrelated");
    }
}
