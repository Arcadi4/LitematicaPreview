//! Reads the files of a pack.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fs::{self, DirEntry, File, FileType};
use std::io::{self, BufReader, Read};
use std::ops::Bound;
use std::path::{Path, PathBuf};

use zip::ZipArchive;

use crate::conditional::split_comments;
use crate::types::PackError;

const MAX_BYTES: u64 = 512 << 20;
const MAX_FILES: usize = 20_000;
/// Bounds one text file, and the text one program expands to.
const MAX_TEXT: usize = 16 << 20;
const MAX_INCLUDE_DEPTH: usize = 32;

/// The files under a pack's `shaders/` folder, keyed by their `/`-separated path
/// inside it.
#[derive(Clone, Debug)]
pub struct PackSource {
    name: String,
    files: BTreeMap<String, Vec<u8>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(target_arch = "wasm32", derive(serde::Serialize, serde::Deserialize))]
pub enum World {
    Overworld,
    Nether,
    End,
}

/// The source files of one program.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProgramFiles {
    pub vertex: Option<String>,
    pub fragment: Option<String>,
    pub geometry: Option<String>,
    pub tessellation: bool,
    /// Name, such as `deferred4_a`, and path, in the order they run.
    pub compute: Vec<(String, String)>,
}

impl World {
    fn prefix(self) -> &'static str {
        match self {
            Self::Overworld => "world0/",
            Self::Nether => "world-1/",
            Self::End => "world1/",
        }
    }

    /// The dimension's ID in the `minecraft` namespace.
    fn id(self) -> &'static str {
        match self {
            Self::Overworld => "overworld",
            Self::Nether => "the_nether",
            Self::End => "the_end",
        }
    }
}

impl PackSource {
    /// Opens a zip or a folder. The shallowest `shaders` folder in it is used.
    /// Symbolic links and paths containing `..` are left out.
    pub fn open(path: &Path) -> Result<Self, PackError> {
        let is_folder = path.is_dir();
        let name = if is_folder {
            path.file_name()
        } else {
            path.file_stem()
        };
        let name = name
            .unwrap_or(path.as_os_str())
            .to_string_lossy()
            .into_owned();
        let mut loader = Loader::new(name);
        if is_folder {
            loader.read_folder(path)?;
        } else {
            let file = File::open(path).map_err(|error| loader.unreadable(path, &error))?;
            loader.read_zip(BufReader::new(file))?;
        }
        loader.finish()
    }

    /// Like [`Self::open`] for a zip in memory. Supply the pack name without `.zip`.
    pub fn from_zip(name: &str, bytes: &[u8]) -> Result<Self, PackError> {
        let mut loader = Loader::new(name.to_owned());
        loader.read_zip(io::Cursor::new(bytes))?;
        loader.finish()
    }

    pub fn from_files(name: &str, files: impl IntoIterator<Item = (String, Vec<u8>)>) -> Self {
        Self {
            name: name.to_owned(),
            files: files.into_iter().collect(),
        }
    }

    /// The file or folder name of the pack, without `.zip`.
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn bytes(&self, path: &str) -> Option<&[u8]> {
        self.files.get(path).map(Vec::as_slice)
    }

    /// A file as lossy UTF-8 with `\n` line ends and no byte order mark. `None`
    /// when it is missing or larger than 16 MB.
    pub fn text(&self, path: &str) -> Option<Cow<'_, str>> {
        self.load(path).ok().map(|(_, text)| text)
    }

    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.files.keys().map(String::as_str)
    }

    /// The text of `path` with every `#include` outside block comments replaced
    /// by the file it names. Includes in inactive `#if` branches are replaced too.
    pub fn expand(&self, path: &str) -> Result<String, PackError> {
        let (path, text) = self
            .load(path)
            .map_err(|problem| PackError::new(path, format!("the file {problem}")))?;
        let mut expansion = Expansion {
            source: self,
            output: String::with_capacity(text.len()),
            read: 0,
            in_comment: false,
            open: Vec::new(),
        };
        expansion.append(path, &text)?;
        Ok(expansion.output)
    }

    /// The programs of `dimension` by name.
    ///
    /// - With a `dimension.properties`, they come from the folder it assigns, or
    ///   from the root when it assigns none.
    /// - Otherwise they come from the dimension's `world` folder, or from the
    ///   root when the pack has no such folder.
    pub fn programs(&self, dimension: World) -> BTreeMap<String, ProgramFiles> {
        let prefix: Cow<'_, str> = match self.text("dimension.properties") {
            Some(properties) => assigned_prefix(&properties, dimension).into(),
            None if self.under(dimension.prefix()).next().is_some() => dimension.prefix().into(),
            None => "".into(),
        };

        let mut programs: BTreeMap<String, ProgramFiles> = BTreeMap::new();
        for path in self.under(&prefix) {
            let Some((name, extension)) = path[prefix.len()..].rsplit_once('.') else {
                continue;
            };
            if name.contains('/') {
                continue;
            }
            let program = match extension {
                "csh" => compute_owner(name),
                "vsh" | "fsh" | "gsh" | "tcs" | "tes" => name,
                _ => continue,
            };
            let files = programs.entry(program.to_owned()).or_default();
            let path = path.to_owned();
            match extension {
                "vsh" => files.vertex = Some(path),
                "fsh" => files.fragment = Some(path),
                "gsh" => files.geometry = Some(path),
                // Paths are sorted, and `name.csh` sorts before `name_a.csh`.
                "csh" => files.compute.push((name.to_owned(), path)),
                _ => files.tessellation = true,
            }
        }
        programs
    }

    fn under<'a>(&'a self, prefix: &'a str) -> impl Iterator<Item = &'a str> {
        self.files
            .range::<str, _>((Bound::Included(prefix), Bound::Unbounded))
            .map(|(path, _)| path.as_str())
            .take_while(move |path| path.starts_with(prefix))
    }

    /// The stored path and its text, or what is wrong with the file.
    fn load(&self, path: &str) -> Result<(&str, Cow<'_, str>), &'static str> {
        let (path, bytes) = self.files.get_key_value(path).ok_or("does not exist")?;
        if bytes.len() > MAX_TEXT {
            return Err("is larger than 16 MB");
        }
        let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
        let mut text = String::from_utf8_lossy(bytes);
        if text.contains("\r\n") {
            text = text.replace("\r\n", "\n").into();
        }
        Ok((path.as_str(), text))
    }
}

/// The folder prefix `dimension.properties` assigns to `dimension`, empty for
/// the root.
fn assigned_prefix(properties: &str, dimension: World) -> String {
    let mut assigned = None;
    let mut fallback = None;
    let properties = properties.replace("\\\n", " ");
    for line in properties.lines() {
        let Some((folder, ids)) = line
            .trim_start()
            .strip_prefix("dimension.")
            .and_then(|entry| entry.split_once('='))
        else {
            continue;
        };
        for id in ids.split_whitespace() {
            if id == "*" {
                fallback = Some(folder);
            } else if id.strip_prefix("minecraft:").unwrap_or(id) == dimension.id() {
                assigned = Some(folder);
            }
        }
    }
    assigned
        .or(fallback)
        .map(|folder| format!("{}/", folder.trim().trim_matches('/')))
        .unwrap_or_default()
}

/// The program a compute file runs before: `deferred4` for `deferred4_a`.
fn compute_owner(name: &str) -> &str {
    match name.rsplit_once('_') {
        Some((program, suffix)) if matches!(suffix.as_bytes(), [b'a'..=b'z']) => program,
        _ => name,
    }
}

struct Expansion<'a> {
    source: &'a PackSource,
    output: String,
    /// Bytes of source text read, which bounds both the output and the work.
    read: usize,
    in_comment: bool,
    /// The files being expanded, outermost first.
    open: Vec<&'a str>,
}

impl<'a> Expansion<'a> {
    fn append(&mut self, path: &'a str, text: &str) -> Result<(), PackError> {
        self.read += text.len();
        if self.read > MAX_TEXT {
            let program = self.open.first().copied().unwrap_or(path);
            return Err(PackError::new(program, "expands to more than 16 MB"));
        }
        self.open.push(path);
        for (index, line) in text.lines().enumerate() {
            let operand = if self.in_comment {
                None
            } else {
                include_operand(line)
            };
            match operand {
                Some(operand) => self.include(path, index + 1, operand)?,
                None => self.push_line(line),
            }
        }
        self.open.pop();
        Ok(())
    }

    fn push_line(&mut self, line: &str) {
        split_comments(line, &mut self.in_comment, |_| {});
        self.output.push_str(line);
        self.output.push('\n');
    }

    /// Appends the file that `operand`, on line `line` of `from`, names.
    fn include(&mut self, from: &str, line: usize, operand: &str) -> Result<(), PackError> {
        let error = |message: String| PackError::new(from, format!("line {line}: {message}"));
        let (target, trailing) = include_target(operand)
            .ok_or_else(|| error("#include needs a quoted path".to_owned()))?;
        let trailing = trailing.trim();
        if !trailing.is_empty() && !trailing.starts_with("//") && !trailing.starts_with("/*") {
            return Err(error(format!("unexpected `{trailing}` after #include")));
        }
        let source = self.source;
        let (path, text) = resolve(from, target)
            .ok_or("is outside the `shaders` folder")
            .and_then(|path| source.load(&path))
            .map_err(|problem| error(format!("the included file `{target}` {problem}")))?;
        if let Some(start) = self.open.iter().position(|open| *open == path) {
            return Err(error(format!(
                "include cycle: {} -> {path}",
                self.open[start..].join(" -> ")
            )));
        }
        if self.open.len() > MAX_INCLUDE_DEPTH {
            return Err(error(format!(
                "includes nest deeper than {MAX_INCLUDE_DEPTH} levels"
            )));
        }
        self.append(path, &text)?;
        if !trailing.is_empty() {
            self.push_line(trailing);
        }
        Ok(())
    }
}

/// The path that `line` of the file `from` includes, whether or not that file
/// exists. `None` when `line` is no valid `#include` or leaves `shaders/`. The
/// caller tracks block comments.
pub(crate) fn included_path(from: &str, line: &str) -> Option<String> {
    let (target, _) = include_target(include_operand(line)?)?;
    resolve(from, target)
}

/// The text after `#include`, when `line` is that directive.
fn include_operand(line: &str) -> Option<&str> {
    let rest = line
        .trim_start()
        .strip_prefix('#')?
        .trim_start()
        .strip_prefix("include")?;
    let ends = !rest.starts_with(|next: char| next.is_alphanumeric() || next == '_');
    ends.then(|| rest.trim_start())
}

/// The path between the delimiters, and the text after them.
fn include_target(operand: &str) -> Option<(&str, &str)> {
    match operand.strip_prefix('"') {
        Some(rest) => rest.split_once('"'),
        None => operand.strip_prefix('<')?.split_once('>'),
    }
}

/// Resolves `target` against the folder of `from`, or against `shaders/` when it
/// starts with `/`. `None` when it leaves `shaders/`.
fn resolve(from: &str, target: &str) -> Option<String> {
    let mut parts: Vec<&str> = match from.rsplit_once('/') {
        Some((folder, _)) if !target.starts_with('/') => folder.split('/').collect(),
        _ => Vec::new(),
    };
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

struct Loader {
    origin: String,
    files: BTreeMap<String, Vec<u8>>,
    bytes: u64,
}

impl Loader {
    fn new(origin: String) -> Self {
        Self {
            origin,
            files: BTreeMap::new(),
            bytes: 0,
        }
    }

    fn finish(self) -> Result<PackSource, PackError> {
        if self.files.is_empty() {
            return Err(PackError::new(
                self.origin,
                "not a shader pack: it has no `shaders` folder with files in it",
            ));
        }
        Ok(PackSource {
            name: self.origin,
            files: self.files,
        })
    }

    fn read_zip(&mut self, reader: impl Read + io::Seek) -> Result<(), PackError> {
        let mut archive = ZipArchive::new(reader)
            .map_err(|error| self.error(format!("not a readable zip: {error}")))?;

        let mut entries = Vec::new();
        for index in 0..archive.len() {
            let entry = archive
                .by_index_data(index)
                .map_err(|error| self.error(format!("not a readable zip: {error}")))?;
            if !entry.is_file() {
                continue;
            }
            // No include or property can name a file whose name does not decode.
            let Ok(name) = entry.name() else { continue };
            if let Some(path) = clean(&name)
                && let Some(start) = shaders_start(&path)
            {
                entries.push((index, path, start));
            }
        }
        let root = entries
            .iter()
            .map(|(_, path, start)| &path[..*start])
            .min_by_key(|root| (root.matches('/').count(), *root));
        let Some(root) = root else { return Ok(()) };

        for (index, path, _) in &entries {
            let Some(relative) = path.strip_prefix(root) else {
                continue;
            };
            let entry = archive
                .by_index(*index)
                .map_err(|error| self.error(format!("cannot read {path}: {error}")))?;
            self.add(relative.to_owned(), entry.size(), entry)?;
        }
        Ok(())
    }

    fn read_folder(&mut self, root: &Path) -> Result<(), PackError> {
        let Some(shaders) = self.find_shaders(root)? else {
            return Ok(());
        };
        let mut folders = vec![(shaders, String::new())];
        while let Some((folder, prefix)) = folders.pop() {
            for (entry, kind) in self.list(&folder)? {
                let relative = format!("{prefix}{}", entry.file_name().to_string_lossy());
                let path = entry.path();
                if kind.is_dir() {
                    folders.push((path, format!("{relative}/")));
                } else if kind.is_file() {
                    let file = File::open(&path).map_err(|error| self.unreadable(&path, &error))?;
                    let size = file
                        .metadata()
                        .map_err(|error| self.unreadable(&path, &error))?
                        .len();
                    self.add(relative, size, file)?;
                }
            }
        }
        Ok(())
    }

    /// Searches one folder level at a time.
    fn find_shaders(&self, root: &Path) -> Result<Option<PathBuf>, PackError> {
        let mut level = vec![root.to_owned()];
        let mut seen = 0;
        while !level.is_empty() {
            let mut next = Vec::new();
            for folder in &level {
                let entries = self.list(folder)?;
                seen += entries.len();
                for (entry, kind) in entries {
                    if !kind.is_dir() {
                        continue;
                    }
                    if entry.file_name() == "shaders" {
                        return Ok(Some(entry.path()));
                    }
                    next.push(entry.path());
                }
                if seen > MAX_FILES {
                    return Err(self.error(format!(
                        "not a shader pack: no `shaders` folder among its first {MAX_FILES} files"
                    )));
                }
            }
            next.sort_unstable();
            level = next;
        }
        Ok(None)
    }

    /// The entries of `folder`. Their types do not follow symbolic links.
    fn list(&self, folder: &Path) -> Result<Vec<(DirEntry, FileType)>, PackError> {
        fs::read_dir(folder)
            .and_then(|entries| {
                entries
                    .map(|entry| {
                        let entry = entry?;
                        let kind = entry.file_type()?;
                        Ok((entry, kind))
                    })
                    .collect()
            })
            .map_err(|error| self.unreadable(folder, &error))
    }

    /// Reads one file. `size` is what the container claims, which may be wrong.
    fn add(&mut self, path: String, size: u64, reader: impl Read) -> Result<(), PackError> {
        if self.files.len() >= MAX_FILES {
            return Err(self.error(format!("has more than {MAX_FILES} files")));
        }
        let left = MAX_BYTES - self.bytes;
        let limit = if is_text(&path) {
            left.min(MAX_TEXT as u64)
        } else {
            left
        };
        let mut bytes = Vec::new();
        if size <= limit {
            bytes.reserve_exact(size.min(MAX_TEXT as u64) as usize);
            reader
                .take(limit + 1)
                .read_to_end(&mut bytes)
                .map_err(|error| self.error(format!("cannot read {path}: {error}")))?;
        }
        if size.max(bytes.len() as u64) > limit {
            return Err(self.error(if limit < left {
                format!("{path} is larger than 16 MB")
            } else {
                "holds more than 512 MB of files".to_owned()
            }));
        }
        self.bytes += bytes.len() as u64;
        self.files.insert(path, bytes);
        Ok(())
    }

    fn error(&self, message: impl Into<String>) -> PackError {
        PackError::new(&self.origin, message)
    }

    fn unreadable(&self, path: &Path, error: &io::Error) -> PackError {
        self.error(format!("cannot read {}: {error}", path.display()))
    }
}

/// Normalises a zip entry name. `None` when it contains `..`.
fn clean(name: &str) -> Option<String> {
    let mut parts = Vec::new();
    for part in name.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => return None,
            part => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

/// Where the path inside the outermost `shaders` folder starts.
fn shaders_start(path: &str) -> Option<usize> {
    let mut start = 0;
    while let Some(length) = path[start..].find('/') {
        let end = start + length;
        if &path[start..end] == "shaders" {
            return Some(end + 1);
        }
        start = end + 1;
    }
    None
}

fn is_text(path: &str) -> bool {
    path.rsplit_once('.').is_some_and(|(_, extension)| {
        matches!(
            extension,
            "vsh" | "fsh" | "gsh" | "csh" | "tcs" | "tes" | "glsl" | "properties" | "lang"
        )
    })
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    use super::*;

    fn pack(files: &[(&str, &str)]) -> PackSource {
        PackSource::from_files(
            "test",
            files
                .iter()
                .map(|(path, text)| ((*path).to_owned(), text.as_bytes().to_vec())),
        )
    }

    fn program_names(source: &PackSource, world: World) -> Vec<String> {
        source.programs(world).into_keys().collect()
    }

    #[test]
    fn zip_uses_the_shallowest_shaders_folder() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("My Pack.zip");
        let mut writer = ZipWriter::new(io::Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default();
        for (name, text) in [
            ("Pack/extra/shaders/final.fsh", "deep"),
            ("Pack/shaders/final.fsh", "right"),
            ("Pack/shaders/lib/shaders/a.glsl", "nested"),
            ("Pack/shaders/../escape.glsl", "outside"),
            ("Pack/readme.txt", "readme"),
        ] {
            writer.start_file(name, options).unwrap();
            writer.write_all(text.as_bytes()).unwrap();
        }
        writer
            .add_symlink("Pack/shaders/link.glsl", "/etc/hosts", options)
            .unwrap();
        let bytes = writer.finish().unwrap().into_inner();
        fs::write(&path, &bytes).unwrap();

        for source in [
            PackSource::open(&path).unwrap(),
            PackSource::from_zip("My Pack", &bytes).unwrap(),
        ] {
            assert_eq!(source.name(), "My Pack");
            assert_eq!(
                source.paths().collect::<Vec<_>>(),
                ["final.fsh", "lib/shaders/a.glsl"]
            );
            assert_eq!(source.bytes("final.fsh"), Some(b"right".as_slice()));
        }
    }

    #[test]
    fn in_memory_zip_rejects_invalid_archives_and_missing_shaders() {
        let error = PackSource::from_zip("Broken", b"not a zip").unwrap_err();
        assert_eq!(error.origin, "Broken");
        assert!(error.message.contains("not a readable zip"), "{error}");

        let mut writer = ZipWriter::new(io::Cursor::new(Vec::new()));
        writer
            .start_file("pack.mcmeta", SimpleFileOptions::default())
            .unwrap();
        let bytes = writer.finish().unwrap().into_inner();
        let error = PackSource::from_zip("No Shaders", &bytes).unwrap_err();
        assert!(error.message.contains("`shaders`"), "{error}");
    }

    #[test]
    fn folder_uses_the_shallowest_shaders_folder() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        for (path, text) in [
            ("a/b/shaders/final.fsh", "deep"),
            ("z/shaders/lib/a.glsl", "right"),
        ] {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("a"), root.join("z/shaders/link")).unwrap();

        let source = PackSource::open(root).unwrap();
        assert_eq!(source.paths().collect::<Vec<_>>(), ["lib/a.glsl"]);
    }

    #[test]
    fn packs_without_shaders_are_rejected() {
        let folder = tempfile::tempdir().unwrap();
        fs::write(folder.path().join("pack.mcmeta"), "{}").unwrap();
        let error = PackSource::open(folder.path()).unwrap_err();
        assert!(error.message.contains("`shaders`"), "{error}");
    }

    #[test]
    fn text_drops_the_byte_order_mark_and_carriage_returns() {
        let source = pack(&[("a.glsl", "\u{feff}#version 120\r\nx\r\n")]);
        assert_eq!(source.text("a.glsl").unwrap(), "#version 120\nx\n");
    }

    #[test]
    fn includes_resolve_from_the_file_and_from_the_root() {
        let source = pack(&[
            (
                "world0/final.fsh",
                "#include \"/lib/a.glsl\"\n  # include <../lib/b.glsl> // why\nend",
            ),
            ("lib/a.glsl", "a\n#include \"b.glsl\""),
            ("lib/b.glsl", "b"),
        ]);
        assert_eq!(
            source.expand("world0/final.fsh").unwrap(),
            "a\nb\nb\n// why\nend\n"
        );
    }

    #[test]
    fn includes_in_block_comments_are_left_alone() {
        let text = "/* open\n#include \"missing.glsl\"\n*/\n// /*\n#include \"a.glsl\"\n";
        let source = pack(&[("final.fsh", text), ("a.glsl", "a")]);
        assert_eq!(
            source.expand("final.fsh").unwrap(),
            "/* open\n#include \"missing.glsl\"\n*/\n// /*\na\n"
        );
    }

    #[test]
    fn missing_includes_name_the_including_line() {
        let source = pack(&[
            ("final.fsh", "#include \"lib/a.glsl\""),
            ("lib/a.glsl", "\n#include \"gone.glsl\""),
            ("up.fsh", "#include \"../up.fsh\""),
        ]);
        let error = source.expand("final.fsh").unwrap_err();
        assert_eq!(error.origin, "lib/a.glsl");
        assert!(error.message.starts_with("line 2: "), "{error}");
        assert!(error.message.contains("gone.glsl"), "{error}");
        assert!(source.expand("up.fsh").is_err());
    }

    #[test]
    fn include_cycles_name_every_file() {
        let source = pack(&[
            ("a.glsl", "#include \"b.glsl\""),
            ("b.glsl", "#include \"a.glsl\""),
        ]);
        let error = source.expand("a.glsl").unwrap_err();
        assert!(
            error.message.contains("a.glsl -> b.glsl -> a.glsl"),
            "{error}"
        );
    }

    #[test]
    fn include_depth_and_size_are_bounded() {
        let chain = |length: usize, line: fn(usize) -> String| {
            PackSource::from_files(
                "test",
                (0..=length).map(|index| {
                    let text = if index < length {
                        line(index + 1)
                    } else {
                        "end".to_owned()
                    };
                    (format!("{index}.glsl"), text.into_bytes())
                }),
            )
        };
        let once = |next: usize| format!("#include \"{next}.glsl\"\n");
        assert_eq!(chain(32, once).expand("0.glsl").unwrap(), "end\n");
        assert!(chain(33, once).expand("0.glsl").is_err());

        let doubled = |next: usize| format!("#include \"{next}.glsl\"\n").repeat(2);
        let error = chain(30, doubled).expand("0.glsl").unwrap_err();
        assert!(error.message.contains("16 MB"), "{error}");
    }

    #[test]
    fn programs_come_from_the_root_without_world_folders() {
        let source = pack(&[("final.fsh", ""), ("final.vsh", ""), ("lib/x.fsh", "")]);
        let programs = source.programs(World::Nether);
        assert_eq!(programs.len(), 1);
        assert_eq!(programs["final"].fragment.as_deref(), Some("final.fsh"));
        assert_eq!(programs["final"].vertex.as_deref(), Some("final.vsh"));
    }

    #[test]
    fn a_world_folder_hides_the_root_in_its_dimension() {
        let source = pack(&[("final.fsh", ""), ("world0/composite.fsh", "")]);
        assert_eq!(program_names(&source, World::Overworld), ["composite"]);
        assert_eq!(program_names(&source, World::Nether), ["final"]);
    }

    #[test]
    fn dimension_properties_assign_folders() {
        let files = [
            ("root.fsh", ""),
            ("world0/legacy.fsh", ""),
            ("hot/nether.fsh", ""),
            ("rest/other.fsh", ""),
        ];
        let with = |properties| {
            let mut files = files.to_vec();
            files.push(("dimension.properties", properties));
            pack(&files)
        };
        let source = with("# folders\ndimension.rest = *\ndimension.hot=minecraft:the_nether\n");
        assert_eq!(program_names(&source, World::Overworld), ["other"]);
        assert_eq!(program_names(&source, World::Nether), ["nether"]);

        let source = with("dimension.hot = the_nether");
        assert_eq!(program_names(&source, World::End), ["root"]);
    }

    #[test]
    fn compute_files_attach_in_suffix_order() {
        let source = pack(&[
            ("deferred4_b.csh", ""),
            ("deferred4.csh", ""),
            ("deferred4_a.csh", ""),
            ("deferred4.fsh", ""),
            ("deferred40.csh", ""),
        ]);
        let programs = source.programs(World::Overworld);
        let names: Vec<&str> = programs["deferred4"]
            .compute
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        assert_eq!(names, ["deferred4", "deferred4_a", "deferred4_b"]);
        assert_eq!(programs["deferred40"].compute.len(), 1);
    }
}
