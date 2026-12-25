use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShaderPack {
    pub id: String,
    pub name: String,
    /// The Modrinth project the app downloaded the pack from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ShaderPackState {
    /// In import order.
    pub packs: Vec<ShaderPack>,
    /// Always the ID of an entry in `packs`. Its archive may still be missing.
    pub active: Option<String>,
    /// Option values by pack ID, only where they differ from the pack's defaults.
    /// Packs without such values have no entry.
    pub options: BTreeMap<String, BTreeMap<String, String>>,
}

impl ShaderPackState {
    fn contains(&self, id: &str) -> bool {
        self.packs.iter().any(|pack| pack.id == id)
    }

    fn require(&self, id: &str) -> Result<(), String> {
        if self.contains(id) {
            Ok(())
        } else {
            Err("The shader pack is not in the library.".into())
        }
    }
}

/// A directory of validated shader pack ZIPs, the active pack and its options.
/// Every mutation loads and saves the index under one lock.
#[derive(Clone)]
pub struct ShaderPackLibrary {
    directory: PathBuf,
    lock: Arc<Mutex<()>>,
}

impl ShaderPackLibrary {
    pub fn new(directory: PathBuf) -> Self {
        Self {
            directory,
            lock: Arc::new(Mutex::new(())),
        }
    }

    pub fn state(&self) -> Result<ShaderPackState, String> {
        let _guard = self.lock.lock();
        self.load()
    }

    /// Where the archive of a library pack is saved. The file may be missing.
    pub fn path(&self, id: &str) -> PathBuf {
        self.directory.join(format!("{id}.zip"))
    }

    /// Stores an archive after `validate` accepts its bytes, without activating it.
    /// A rejected or unsaved archive leaves no entry behind.
    pub fn add(
        &self,
        name: &str,
        project: Option<&str>,
        bytes: &[u8],
        validate: impl FnOnce(&[u8]) -> Result<(), String>,
    ) -> Result<ShaderPack, String> {
        validate(bytes)?;
        let id = Uuid::new_v4().to_string();
        let archive = self.path(&id);
        // Writing the archive can take seconds, so keep the index lock free.
        fs::create_dir_all(&self.directory)
            .map_err(|error| format!("Unable to create the shader pack folder: {error}"))?;
        let temporary = self.directory.join(format!("{id}.zip.tmp"));
        if let Err(error) =
            fs::write(&temporary, bytes).and_then(|()| fs::rename(&temporary, &archive))
        {
            let _ = fs::remove_file(&temporary);
            return Err(format!("Unable to save the shader pack: {error}"));
        }
        let _guard = self.lock.lock();
        let mut state = match self.load() {
            Ok(state) => state,
            Err(error) => {
                let _ = fs::remove_file(&archive);
                return Err(error);
            }
        };
        let name = unique_name(&state.packs, name);
        let pack = ShaderPack {
            id,
            name,
            project: project.map(str::to_owned),
        };
        state.packs.push(pack.clone());
        if let Err(error) = self.save(&state) {
            let _ = fs::remove_file(&archive);
            return Err(error);
        }
        Ok(pack)
    }

    /// `None` turns shader packs off. An unknown pack is an error.
    pub fn set_active(&self, id: Option<&str>) -> Result<ShaderPackState, String> {
        let _guard = self.lock.lock();
        let mut state = self.load()?;
        if let Some(id) = id {
            state.require(id)?;
        }
        state.active = id.map(str::to_owned);
        self.save(&state)?;
        Ok(state)
    }

    /// `None` restores the pack's default. The library does not know the defaults, so pass
    /// `None` rather than a value equal to one.
    pub fn set_option(
        &self,
        id: &str,
        name: &str,
        value: Option<&str>,
    ) -> Result<ShaderPackState, String> {
        self.edit_options(id, |options| {
            if let Some(value) = value {
                options.insert(name.to_owned(), value.to_owned());
            } else {
                options.remove(name);
            }
        })
    }

    /// Replaces all option values of a pack. Options missing from `values` return to the
    /// pack's defaults.
    pub fn set_options(
        &self,
        id: &str,
        values: BTreeMap<String, String>,
    ) -> Result<ShaderPackState, String> {
        self.edit_options(id, |options| *options = values)
    }

    /// Also forgets the pack's options, and turns shader packs off if it was active.
    pub fn remove(&self, id: &str) -> Result<ShaderPackState, String> {
        let _guard = self.lock.lock();
        let mut state = self.load()?;
        let Some(position) = state.packs.iter().position(|pack| pack.id == id) else {
            return Ok(state);
        };
        state.packs.remove(position);
        state.options.remove(id);
        if state.active.as_deref() == Some(id) {
            state.active = None;
        }
        self.save(&state)?;
        let _ = fs::remove_file(self.path(id));
        Ok(state)
    }

    fn edit_options(
        &self,
        id: &str,
        edit: impl FnOnce(&mut BTreeMap<String, String>),
    ) -> Result<ShaderPackState, String> {
        let _guard = self.lock.lock();
        let mut state = self.load()?;
        state.require(id)?;
        let options = state.options.entry(id.to_owned()).or_default();
        edit(options);
        if options.is_empty() {
            state.options.remove(id);
        }
        self.save(&state)?;
        Ok(state)
    }

    fn index_path(&self) -> PathBuf {
        self.directory.join("library.json")
    }

    fn load(&self) -> Result<ShaderPackState, String> {
        let index = self.index_path();
        let bytes = match fs::read(&index) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(ShaderPackState::default());
            }
            Err(error) => return Err(format!("Unable to read the shader pack library: {error}")),
        };
        let Ok(mut state) = serde_json::from_slice::<ShaderPackState>(&bytes) else {
            let _ = fs::rename(&index, self.directory.join("library.invalid.json"));
            return Ok(ShaderPackState::default());
        };
        let mut seen = HashSet::new();
        state
            .packs
            .retain(|pack| Uuid::parse_str(&pack.id).is_ok_and(|id| seen.insert(id)));
        let active = state.active.take().filter(|id| state.contains(id));
        state.active = active;
        let packs = &state.packs;
        state
            .options
            .retain(|id, values| !values.is_empty() && packs.iter().any(|pack| &pack.id == id));
        Ok(state)
    }

    fn save(&self, state: &ShaderPackState) -> Result<(), String> {
        fs::create_dir_all(&self.directory)
            .map_err(|error| format!("Unable to create the shader pack folder: {error}"))?;
        let data = serde_json::to_vec_pretty(state)
            .map_err(|error| format!("Unable to encode the shader pack library: {error}"))?;
        let temporary = self.directory.join("library.json.tmp");
        fs::write(&temporary, data)
            .map_err(|error| format!("Unable to write the shader pack library: {error}"))?;
        fs::rename(&temporary, self.index_path()).map_err(|error| {
            let _ = fs::remove_file(&temporary);
            format!("Unable to save the shader pack library: {error}")
        })
    }
}

fn unique_name(packs: &[ShaderPack], requested: &str) -> String {
    let requested = requested.trim();
    let base = if requested.is_empty() {
        "Shader Pack"
    } else {
        requested
    };
    let mut name = base.to_owned();
    let mut suffix = 2;
    while packs
        .iter()
        .any(|pack| pack.name.to_lowercase() == name.to_lowercase())
    {
        name = format!("{base} ({suffix})");
        suffix += 1;
    }
    name
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        root: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "litematica-preview-shader-packs-{}",
                Uuid::new_v4()
            ));
            fs::create_dir_all(&root).unwrap();
            Self { root }
        }

        fn library(&self) -> ShaderPackLibrary {
            ShaderPackLibrary::new(self.root.clone())
        }

        fn write_index(&self, contents: &str) {
            fs::write(self.root.join("library.json"), contents).unwrap();
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn values(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
        entries
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn activation_and_options_survive_a_reload() {
        let fixture = Fixture::new();
        let library = fixture.library();
        let first = library.add("Dusk", None, b"first", |_| Ok(())).unwrap();
        let second = library.add("Dusk", None, b"second", |_| Ok(())).unwrap();
        assert_eq!(second.name, "Dusk (2)");
        assert_eq!(fs::read(library.path(&first.id)).unwrap(), b"first");
        assert_eq!(library.state().unwrap().active, None);

        library.set_active(Some(&second.id)).unwrap();
        library
            .set_option(&second.id, "SHADOWS", Some("false"))
            .unwrap();
        let saved = library.set_option(&second.id, "BLOOM", Some("2")).unwrap();

        let reloaded = fixture.library().state().unwrap();
        assert_eq!(reloaded, saved);
        assert_eq!(reloaded.packs, [first, second.clone()]);
        assert_eq!(reloaded.active.as_deref(), Some(second.id.as_str()));
        assert_eq!(
            reloaded.options[&second.id],
            values(&[("BLOOM", "2"), ("SHADOWS", "false")])
        );

        library.set_option(&second.id, "SHADOWS", None).unwrap();
        assert_eq!(
            fixture.library().state().unwrap().options[&second.id],
            values(&[("BLOOM", "2")])
        );
        library.set_option(&second.id, "BLOOM", None).unwrap();
        library.set_active(None).unwrap();
        let cleared = fixture.library().state().unwrap();
        assert!(cleared.options.is_empty());
        assert_eq!(cleared.active, None);
    }

    #[test]
    fn applying_a_profile_replaces_only_that_packs_options() {
        let fixture = Fixture::new();
        let library = fixture.library();
        let first = library.add("First", None, b"one", |_| Ok(())).unwrap();
        let second = library.add("Second", None, b"two", |_| Ok(())).unwrap();
        library.set_option(&first.id, "BLOOM", Some("2")).unwrap();
        library.set_option(&second.id, "BLOOM", Some("3")).unwrap();

        library
            .set_options(&first.id, values(&[("SHADOWS", "false")]))
            .unwrap();

        let state = fixture.library().state().unwrap();
        assert_eq!(state.options[&first.id], values(&[("SHADOWS", "false")]));
        assert_eq!(state.options[&second.id], values(&[("BLOOM", "3")]));
    }

    #[test]
    fn unknown_packs_cannot_be_activated_or_configured() {
        let fixture = Fixture::new();
        let library = fixture.library();
        let pack = library.add("Dusk", None, b"data", |_| Ok(())).unwrap();
        let before = library.set_active(Some(&pack.id)).unwrap();

        assert!(library.set_active(Some("missing")).is_err());
        assert!(library.set_option("missing", "BLOOM", Some("2")).is_err());
        assert!(
            library
                .set_options("missing", values(&[("BLOOM", "2")]))
                .is_err()
        );
        assert_eq!(library.state().unwrap(), before);
    }

    #[test]
    fn removing_the_active_pack_clears_it_and_its_options() {
        let fixture = Fixture::new();
        let library = fixture.library();
        let first = library.add("First", None, b"one", |_| Ok(())).unwrap();
        let second = library.add("Second", None, b"two", |_| Ok(())).unwrap();
        library.set_active(Some(&first.id)).unwrap();
        library.set_option(&first.id, "BLOOM", Some("2")).unwrap();
        library.set_option(&second.id, "BLOOM", Some("3")).unwrap();

        let state = library.remove(&first.id).unwrap();
        assert_eq!(state.packs.as_slice(), std::slice::from_ref(&second));
        assert_eq!(state.active, None);
        assert_eq!(state.options.keys().collect::<Vec<_>>(), [&second.id]);
        assert_eq!(fixture.library().state().unwrap(), state);
        assert!(!library.path(&first.id).exists());
        assert!(library.path(&second.id).is_file());
    }

    #[test]
    fn removing_an_inactive_pack_keeps_the_active_one() {
        let fixture = Fixture::new();
        let library = fixture.library();
        let first = library.add("First", None, b"one", |_| Ok(())).unwrap();
        let second = library.add("Second", None, b"two", |_| Ok(())).unwrap();
        library.set_active(Some(&first.id)).unwrap();

        let state = library.remove(&second.id).unwrap();
        assert_eq!(state.active, Some(first.id));
    }

    #[test]
    fn rejected_archives_leave_no_entry_or_file() {
        let fixture = Fixture::new();
        let library = fixture.library();
        assert_eq!(
            library
                .add("Broken", None, b"broken", |_| Err("Invalid pack".into()))
                .unwrap_err(),
            "Invalid pack"
        );
        assert!(library.state().unwrap().packs.is_empty());
        assert_eq!(fs::read_dir(&fixture.root).unwrap().count(), 0);
    }

    #[test]
    fn index_references_to_unknown_packs_are_dropped() {
        let fixture = Fixture::new();
        let pack = Uuid::new_v4().to_string();
        let unknown = Uuid::new_v4().to_string();
        fixture.write_index(&format!(
            r#"{{"packs":[{{"id":"{pack}","name":"Saved"}}],"active":"{unknown}","options":{{"{unknown}":{{"BLOOM":"2"}},"{pack}":{{"BLOOM":"3"}}}}}}"#
        ));

        let state = fixture.library().state().unwrap();
        assert_eq!(state.packs.len(), 1);
        assert_eq!(state.active, None);
        assert_eq!(state.options.keys().collect::<Vec<_>>(), [&pack]);
    }

    #[test]
    fn a_missing_archive_keeps_the_pack_active() {
        let fixture = Fixture::new();
        let library = fixture.library();
        let pack = library.add("Dusk", None, b"data", |_| Ok(())).unwrap();
        let saved = library.set_active(Some(&pack.id)).unwrap();
        fs::remove_file(library.path(&pack.id)).unwrap();

        assert_eq!(fixture.library().state().unwrap(), saved);
    }

    #[test]
    fn recovers_from_an_unreadable_index_without_deleting_archives() {
        let fixture = Fixture::new();
        let library = fixture.library();
        let pack = library.add("Dusk", None, b"data", |_| Ok(())).unwrap();
        fixture.write_index("not json");

        assert_eq!(library.state().unwrap(), ShaderPackState::default());
        assert!(fixture.root.join("library.invalid.json").is_file());
        assert!(library.path(&pack.id).is_file());
    }

    #[test]
    fn ignores_index_entries_with_path_like_ids() {
        let fixture = Fixture::new();
        fixture.write_index(
            r#"{"packs":[{"id":"../../outside","name":"Escape"}],"active":"../../outside"}"#,
        );

        assert_eq!(
            fixture.library().state().unwrap(),
            ShaderPackState::default()
        );
    }
}
