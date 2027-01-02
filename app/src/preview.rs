use std::fs::File;
use std::io::Read;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use litematica_preview_core::{
    BlockRule, MaterialMaps, MeshBatch, MeshStream, PreviewInfo, PreviewOptions, ShaderRules,
};
use litematica_shaderpack::pack::Pack;
use nucleation::formats::limits::DecodeLimits;
use nucleation::meshing::ResourcePackSource;
use serde::{Deserialize, Serialize};

use crate::browse_thumbnail::{FileVersion, file_version};
use crate::resources;
use crate::source::Source;

pub(crate) mod cache;

pub const MAX_ATLAS_SIDE: u32 = 8192;
pub(crate) const MAX_TEXTURE_PACK_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LoadOptions {
    #[serde(deserialize_with = "required_nullable")]
    chunk_size: Option<u16>,
    #[serde(deserialize_with = "required_nullable")]
    thread_count: Option<u8>,
}

fn required_nullable<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    serde::Deserialize::deserialize(deserializer)
}

impl LoadOptions {
    pub fn validate(self) -> Result<PreviewOptions, String> {
        let options = PreviewOptions {
            memory_limit_mb: None,
            chunk_size: self.chunk_size,
            thread_count: self.thread_count,
            speed_first: self.thread_count.is_some(),
        };
        options.validate()?;
        Ok(options)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Metadata {
    #[serde(skip)]
    pub(crate) details: Option<Box<crate::information::Details>>,
    #[serde(skip)]
    pub(crate) counts: Arc<Vec<(String, u64)>>,
    pub block_count: i64,
    pub block_entity_count: i64,
    pub triangle_count: u64,
    pub min: [f32; 3],
    pub max: [f32; 3],
    /// Inclusive source layers occupied by blocks, for the section rail.
    pub min_layer: i32,
    pub max_layer: i32,
    pub geometry_byte_length: usize,
    pub byte_length: usize,
    pub texture_count: u32,
    pub part_count: u32,
}

impl Metadata {
    pub fn info(&self) -> PreviewInfo {
        PreviewInfo {
            block_count: self.block_count,
            block_entity_count: self.block_entity_count,
            triangle_count: self.triangle_count,
            min: self.min,
            max: self.max,
            texture_count: self.texture_count,
            part_count: self.part_count,
        }
    }
}

/// One resource pack in priority order, highest first. `name` identifies the
/// pack in errors.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackLayer {
    pub name: String,
    pub path: PathBuf,
}

impl PackLayer {
    fn read_error(&self, error: String) -> String {
        t!("preview.pack.read_failed", name = self.name, error = error)
    }

    fn version(&self) -> Option<FileVersion> {
        file_version(&self.path).ok().flatten()
    }

    fn load(
        &self,
        current: &impl Fn() -> Result<(), String>,
    ) -> Result<ResourcePackSource, String> {
        let bytes = read_resource_pack(&self.path, current);
        current()?;
        let bytes = bytes.map_err(|error| self.read_error(error))?;
        if let Some(pack) = cache::load(&self.path, &bytes) {
            return Ok(pack);
        }
        current()?;
        let pack = parse_texture_pack(&self.name, &bytes)?;
        current()?;
        cache::store(&self.path, &bytes, &pack);
        Ok(pack)
    }
}

/// A preview request always uses the embedded vanilla pack. Only the ordered
/// user texture-pack layers and the schematic are supplied per load.
#[derive(Clone)]
pub struct PreviewRequest<'a> {
    pub source: &'a Source,
    pub layers: &'a [PackLayer],
    pub options: PreviewOptions,
    pub limits: DecodeLimits,
    pub max_texture_side: u32,
    /// Keep faces between blocks so a layer section shows solid cut surfaces. Batches with
    /// `rules` always carry these faces as [`MeshBatch::shaded_caps`].
    pub solid: bool,
    /// Mesh for a shader pack, in the layout its programs read.
    pub rules: Option<Arc<PackRules>>,
}

/// The IDs and layers a shader pack gives to blocks and entities.
pub struct PackRules(pub Arc<Pack>);

impl ShaderRules for PackRules {
    fn block(&self, name: &str, properties: &[(&str, &str)]) -> BlockRule {
        crate::render::pack::block_rule(&self.0.blocks, name, properties)
    }

    fn entity(&self, name: &str) -> i32 {
        self.0.entities.entity(name).unwrap_or(-1)
    }
}

/// Parses the vanilla pack embedded in the executable. No adjacent asset is
/// read, so previews work from a relocatable or self-updated install.
pub fn vanilla_pack() -> Result<Arc<ResourcePackSource>, String> {
    // Unlike LazyLock, OnceLock lets another loader retry after a panic.
    static BASE: OnceLock<Result<Arc<ResourcePackSource>, String>> = OnceLock::new();
    BASE.get_or_init(|| {
        litematica_pack_archive::decode(resources::VANILLA_ARCHIVE)
            .map(ResourcePackSource::from_resource_pack)
            .map(Arc::new)
            .map_err(|error| error.to_string())
    })
    .as_ref()
    .map(Arc::clone)
    .map_err(|error| t!("preview.pack.invalid_bundled", error = error))
}

/// Overlays `layers` from lowest to highest on one clone of the parsed base.
/// The bundled vanilla pack stays the final per-key fallback.
pub fn compose_resource_packs(
    base: &ResourcePackSource,
    layers: &[PackLayer],
    mut read: impl FnMut(&PackLayer) -> Result<Vec<u8>, String>,
) -> Result<ResourcePackSource, String> {
    compose_layers(base, layers, |layer| {
        let bytes = read(layer).map_err(|error| layer.read_error(error))?;
        parse_texture_pack(&layer.name, &bytes)
    })
}

fn compose_layers(
    base: &ResourcePackSource,
    layers: &[PackLayer],
    mut load: impl FnMut(&PackLayer) -> Result<ResourcePackSource, String>,
) -> Result<ResourcePackSource, String> {
    let mut merged = base.pack().clone();
    for layer in layers.iter().rev() {
        let mut parsed = load(layer)?;
        merged.overlay(std::mem::take(parsed.pack_mut()));
    }
    Ok(ResourcePackSource::from_resource_pack(merged))
}

/// Composes the enabled texture-pack stack over the embedded vanilla pack.
pub fn compose_texture_library(
    layers: &[PackLayer],
    read: impl FnMut(&PackLayer) -> Result<Vec<u8>, String>,
) -> Result<ResourcePackSource, String> {
    let base = vanilla_pack()?;
    compose_resource_packs(&base, layers, read)
}

/// Validates that every enabled layer parses and overlays cleanly.
pub fn validate_texture_library(
    layers: &[PackLayer],
    read: impl FnMut(&PackLayer) -> Result<Vec<u8>, String>,
) -> Result<(), String> {
    compose_texture_library(layers, read).map(|_| ())
}

/// Validates one imported texture pack before it enters the library.
pub fn validate_texture_pack(name: &str, bytes: &[u8]) -> Result<(), String> {
    parse_texture_pack(name, bytes).map(drop)
}

pub(crate) fn parse_texture_pack(name: &str, bytes: &[u8]) -> Result<ResourcePackSource, String> {
    let empty = ResourcePackSource::from_resource_pack(Default::default());
    litematica_preview_core::resource_pack_overlay(&empty, bytes)
        .map_err(|error| t!("preview.pack.unusable", name = name, error = error))
}

/// Parsed packs shared by every loader and region stream; clones share one cache.
/// Concurrent resolvers reuse the merged overlay until a ZIP or its priority changes.
#[derive(Clone, Default)]
pub struct PackCache {
    inner: Arc<parking_lot::Mutex<PackCacheState>>,
}

#[derive(Default)]
struct PackCacheState {
    base: Option<Arc<ResourcePackSource>>,
    overlay: Option<Overlay>,
}

struct Overlay {
    layers: Vec<(PathBuf, FileVersion)>,
    pack: Arc<ResourcePackSource>,
}

impl PackCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Seeds the cache with an already parsed base pack so a caller can keep
    /// that parse outside a measured window.
    pub fn with_base(base: Arc<ResourcePackSource>) -> Self {
        let cache = Self::default();
        cache.inner.lock().base = Some(base);
        cache
    }

    pub(crate) fn resolve(
        &self,
        layers: &[PackLayer],
        current: &impl Fn() -> Result<(), String>,
    ) -> Result<Arc<ResourcePackSource>, String> {
        current()?;
        let mut state = self.inner.lock();
        current()?;
        let base = match &state.base {
            Some(base) => Arc::clone(base),
            None => Arc::clone(state.base.insert(vanilla_pack()?)),
        };
        if layers.is_empty() {
            return Ok(base);
        }
        if let Some(overlay) = &state.overlay
            && overlay.layers.len() == layers.len()
            && overlay
                .layers
                .iter()
                .zip(layers)
                .all(|((path, version), layer)| {
                    path == &layer.path && layer.version() == Some(*version)
                })
        {
            return Ok(Arc::clone(&overlay.pack));
        }
        state.overlay = None;
        // Snapshot before reading. If metadata is unavailable, let the bounded
        // reader diagnose the problem and never reuse an unversioned overlay.
        let versions: Option<Vec<_>> = layers
            .iter()
            .map(|layer| Some((layer.path.clone(), layer.version()?)))
            .collect();
        current()?;
        let pack = Arc::new(compose_layers(&base, layers, |layer| layer.load(current))?);
        current()?;
        state.overlay = versions.map(|layers| Overlay {
            layers,
            pack: Arc::clone(&pack),
        });
        Ok(pack)
    }
}

/// Bytes a batch keeps for cuts through it, including the faces of the largest one.
pub(crate) fn cap_bytes(batch: &MeshBatch) -> usize {
    batch.shaded_caps.as_ref().map_or(0, |caps| {
        caps.byte_length() + caps.largest_cut().into_iter().sum::<usize>()
    })
}

/// Bytes of the PBR atlases a shader pack samples.
pub(crate) fn material_bytes(maps: &MaterialMaps) -> usize {
    [&maps.normal, &maps.specular]
        .into_iter()
        .flatten()
        .map(|texture| texture.pixels.len())
        .sum()
}

/// Decodes and streams one preview. `consume` receives each upload-ready
/// batch by value, so geometry and first-use atlas pixels are never copied.
/// `current` is polled throughout so a superseded load stops promptly.
///
/// With [`PreviewRequest::rules`], `pack_textures` receives what a shader pack
/// samples besides the block atlas, once and before the first batch: the
/// resolved resource pack and the PBR atlases that line up with the block atlas.
pub fn decode(
    request: PreviewRequest<'_>,
    packs: &PackCache,
    current: impl Fn() -> Result<(), String>,
    prepared: impl FnOnce([f32; 3], [f32; 3]) -> Result<(), String>,
    pack_textures: impl FnOnce(Arc<ResourcePackSource>, &MaterialMaps) -> Result<(), String>,
    consume: impl FnMut(MeshBatch) -> Result<(), String>,
    progress: impl FnMut(&'static str, u64, u64),
) -> Result<Metadata, String> {
    decode_stream::<false, _>(
        request,
        packs,
        current,
        prepared,
        pack_textures,
        consume,
        progress,
        |metadata, _| Ok(metadata),
    )
}

/// Like [`decode`], but `finish` can remesh evicted pages while the source is still borrowed.
#[allow(clippy::too_many_arguments)]
pub(crate) fn decode_live(
    request: PreviewRequest<'_>,
    packs: &PackCache,
    current: impl Fn() -> Result<(), String>,
    prepared: impl FnOnce([f32; 3], [f32; 3]) -> Result<(), String>,
    pack_textures: impl FnOnce(Arc<ResourcePackSource>, &MaterialMaps) -> Result<(), String>,
    consume: impl FnMut(MeshBatch) -> Result<(), String>,
    progress: impl FnMut(&'static str, u64, u64),
    finish: impl FnOnce(Metadata, &mut MeshStream<'_>) -> Result<(), String>,
) -> Result<(), String> {
    decode_stream::<true, _>(
        request,
        packs,
        current,
        prepared,
        pack_textures,
        consume,
        progress,
        finish,
    )
}

#[allow(clippy::too_many_arguments)]
fn decode_stream<const LIVE: bool, T>(
    request: PreviewRequest<'_>,
    packs: &PackCache,
    current: impl Fn() -> Result<(), String>,
    prepared: impl FnOnce([f32; 3], [f32; 3]) -> Result<(), String>,
    pack_textures: impl FnOnce(Arc<ResourcePackSource>, &MaterialMaps) -> Result<(), String>,
    mut consume: impl FnMut(MeshBatch) -> Result<(), String>,
    mut progress: impl FnMut(&'static str, u64, u64),
    finish: impl FnOnce(Metadata, &mut MeshStream<'_>) -> Result<T, String>,
) -> Result<T, String> {
    let PreviewRequest {
        source,
        layers,
        options,
        limits,
        max_texture_side,
        solid,
        rules,
    } = request;
    let result = catch_unwind(AssertUnwindSafe(|| {
        options.validate()?;
        progress("decode", 0, 0);
        let (mut source, file_bytes) = decode_source(source, &limits, options, &current)?;
        let pack = packs.resolve(layers, &current)?;
        let bounds = crate::formats::occupied_bounds(&source)?;
        prepared(bounds.min, bounds.max)?;
        if LIVE && options.chunk_size == Some(32) {
            source.adapt_for_preview(&current)?;
        }
        let atlas_side = max_texture_side.min(MAX_ATLAS_SIDE);
        let mut config = litematica_preview_core::mesh_config().with_atlas_max_size(atlas_side);
        if solid && rules.is_none() {
            config = config.with_culling(false).with_cull_occluded_blocks(false);
        }
        let workers = usize::from(options.thread_count.unwrap_or(1));
        let mut stream = match rules.as_deref() {
            Some(rules) => {
                MeshStream::with_rules(&source, &pack, &config, rules, workers, &current)
            }
            None => MeshStream::new(&source, &pack, &config, workers, &current),
        }
        .map_err(|error| {
            if error.contains("Atlas building error: Failed to pack ") {
                t!("preview.atlas.limit", error = error, side = atlas_side)
            } else {
                error
            }
        })?;
        if LIVE && matches!(options.chunk_size, Some(16 | 32)) {
            stream.set_work_budget(crate::memory::mesh_work_budget());
        }
        let total = stream.batch_count() as u64;
        progress("mesh", 0, total);
        let mut atlas = Some(stream.take_atlas());
        let mut metadata = Metadata {
            details: None,
            counts: Arc::default(),
            block_count: source.block_count(),
            block_entity_count: source.block_entity_count(),
            triangle_count: 0,
            min: [f32::INFINITY; 3],
            max: [f32::NEG_INFINITY; 3],
            min_layer: bounds.min_layer,
            max_layer: bounds.max_layer,
            geometry_byte_length: 0,
            byte_length: 0,
            texture_count: 0,
            part_count: 0,
        };
        if rules.is_some() {
            let maps = stream.material_maps();
            metadata.byte_length += material_bytes(&maps);
            pack_textures(Arc::clone(&pack), &maps)?;
        }
        let mut completed = 0;
        let mut last_progress = Instant::now();
        while let Some(mut batch) = stream.next(&current)? {
            if let Some(texture) = atlas.take() {
                batch.textures.insert(0, texture);
            }
            metadata.triangle_count += batch.info.triangle_count;
            metadata.part_count += batch.info.part_count;
            metadata.texture_count = batch.info.texture_count;
            metadata.geometry_byte_length += batch.geometry.len();
            metadata.byte_length += batch.geometry.len()
                + cap_bytes(&batch)
                + batch
                    .textures
                    .iter()
                    .map(|texture| texture.pixels.len())
                    .sum::<usize>();
            if !batch.parts.is_empty() {
                for axis in 0..3 {
                    metadata.min[axis] = metadata.min[axis].min(batch.info.min[axis]);
                    metadata.max[axis] = metadata.max[axis].max(batch.info.max[axis]);
                }
            }
            consume(batch)?;
            completed += 1;
            if completed == total || last_progress.elapsed() >= Duration::from_millis(150) {
                progress("mesh", completed, total);
                last_progress = Instant::now();
            }
        }
        current()?;
        if metadata.part_count == 0 {
            return Err(t!("preview.schematic.no_geometry").into());
        }
        if LIVE {
            let counts = source.block_counts();
            let mut details = crate::information::Details::new(&source, file_bytes, &counts);
            details.triangles = metadata.triangle_count;
            details.textures = metadata.texture_count;
            details.geometry_bytes = metadata.geometry_byte_length as u64;
            metadata.details = Some(Box::new(details));
            metadata.counts = Arc::new(counts);
        }
        progress("upload", completed, total);
        finish(metadata, &mut stream)
    }));
    result.unwrap_or_else(|panic| Err(panic_message(panic)))
}

fn decode_source(
    source: &Source,
    limits: &DecodeLimits,
    options: PreviewOptions,
    current: &impl Fn() -> Result<(), String>,
) -> Result<(litematica_preview_core::DecodedSchematic, usize), String> {
    if let Source::File(path) = source
        && path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("litematic"))
    {
        let (file, len) = open_file(path, t!("preview.file.schematic"))?;
        if let Some(decoded) =
            litematica_preview_core::decode_litematic_reader(file, limits, options, current)
                .map_err(|error| error.to_string())?
        {
            return Ok((decoded, len as usize));
        }
    }
    let data = source.read(current)?;
    litematica_preview_core::decode_with_options(&data, limits, options, current)
        .map(|decoded| (decoded, data.len()))
        .map_err(|error| error.to_string())
}

pub use crate::formats::decode_limits;

/// Region records are at most 255 sectors each; a single chunk's NBT is
/// expected to stay well below this cap even with block entities.
pub(crate) fn stream_decode_limits() -> DecodeLimits {
    let mut limits = decode_limits();
    limits.max_input_bytes = 2 * 1024 * 1024;
    limits.max_decompressed_bytes = 64 * 1024 * 1024;
    limits
}

pub(crate) fn panic_message(panic: Box<dyn std::any::Any + Send>) -> String {
    let detail = panic
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| panic.downcast_ref::<&str>().copied())
        .unwrap_or_else(|| t!("preview.worker.unknown_panic"));
    t!("preview.worker.internal_error", detail = detail)
}

pub(crate) fn read_schematic(
    path: &Path,
    current: impl Fn() -> Result<(), String>,
) -> Result<Vec<u8>, String> {
    read_file(path, t!("preview.file.schematic"), u64::MAX, current)
}

pub(crate) fn read_resource_pack(
    path: &Path,
    current: impl Fn() -> Result<(), String>,
) -> Result<Vec<u8>, String> {
    read_file(
        path,
        t!("preview.file.resource_pack"),
        MAX_TEXTURE_PACK_BYTES,
        current,
    )
}

fn open_file(path: &Path, kind: &str) -> Result<(File, u64), String> {
    let file = File::open(path).map_err(|error| {
        t!(
            "preview.file.open_failed",
            path = path.display(),
            error = error
        )
    })?;
    let metadata = file.metadata().map_err(|error| {
        t!(
            "preview.file.inspect_failed",
            path = path.display(),
            error = error
        )
    })?;
    if !metadata.is_file() {
        return Err(t!("preview.file.not_file", kind = kind));
    }
    Ok((file, metadata.len()))
}

fn read_file(
    path: &Path,
    kind: &str,
    max_bytes: u64,
    current: impl Fn() -> Result<(), String>,
) -> Result<Vec<u8>, String> {
    let (mut file, len) = open_file(path, kind)?;
    let too_large = || {
        t!(
            "preview.file.too_large",
            kind = kind,
            mb = max_bytes / (1024 * 1024)
        )
    };
    if len > max_bytes {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 64 * 1024];
    loop {
        current()?;
        let count = match file.read(&mut chunk) {
            Ok(count) => count,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(t!("preview.file.read_failed", error = error)),
        };
        if count == 0 {
            break;
        }
        if (bytes.len() + count) as u64 > max_bytes {
            return Err(too_large());
        }
        bytes
            .try_reserve(count)
            .map_err(|_| t!("preview.file.not_enough_memory").to_string())?;
        bytes.extend_from_slice(&chunk[..count]);
    }
    if bytes.is_empty() {
        return Err(t!("preview.file.empty", kind = kind));
    }
    Ok(bytes)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn embedded_vanilla_matches_zip_including_animation_and_multipart_models() {
        let zip = ResourcePackSource::from_bytes(resources::VANILLA_PACK).unwrap();
        let embedded = vanilla_pack().unwrap();
        let (expected, actual) = (zip.pack(), embedded.pack());
        assert_eq!(actual.namespaces(), expected.namespaces());
        assert_eq!(actual.texture_count(), expected.texture_count());
        for (namespace, textures) in &expected.textures {
            for (path, texture) in textures {
                let loaded = &actual.textures[namespace][path];
                assert_eq!(
                    (loaded.width, loaded.height),
                    (texture.width, texture.height)
                );
                assert_eq!(loaded.pixels, texture.pixels, "{namespace}:{path}");
                assert_eq!(loaded.is_animated, texture.is_animated);
                assert_eq!(loaded.frame_count, texture.frame_count);
                let animation = |meta: &schematic_mesher::resource_pack::AnimationMeta| {
                    (
                        meta.frametime,
                        meta.interpolate,
                        meta.frame_width,
                        meta.frame_height,
                        meta.frames.as_ref().map(|frames| {
                            frames.iter().map(|f| (f.index, f.time)).collect::<Vec<_>>()
                        }),
                    )
                };
                assert_eq!(
                    loaded.animation.as_ref().map(animation),
                    texture.animation.as_ref().map(animation),
                    "{namespace}:{path}"
                );
            }
        }
        assert_eq!(actual.model_count(), expected.model_count());
        for (namespace, models) in &expected.models {
            for (path, model) in models {
                assert_eq!(
                    serde_json::to_value(&actual.models[namespace][path]).unwrap(),
                    serde_json::to_value(model).unwrap(),
                    "{namespace}:{path}"
                );
            }
        }
        assert_eq!(actual.blockstate_count(), expected.blockstate_count());
        for (namespace, states) in &expected.blockstates {
            for (path, state) in states {
                let loaded = &actual.blockstates[namespace][path];
                use schematic_mesher::resource_pack::BlockstateDefinition::{Multipart, Variants};
                match (loaded, state) {
                    (Variants(a), Variants(b)) => {
                        assert_eq!(
                            serde_json::to_value(a).unwrap(),
                            serde_json::to_value(b).unwrap(),
                            "{namespace}:{path}"
                        );
                    }
                    (Multipart(a), Multipart(b)) => {
                        assert_eq!(
                            serde_json::to_value(a).unwrap(),
                            serde_json::to_value(b).unwrap(),
                            "{namespace}:{path}"
                        );
                    }
                    _ => panic!("blockstate kind changed for {namespace}:{path}"),
                }
            }
        }
    }

    #[test]
    fn stack_decodes_and_meshes_a_fixture() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let schematic = Source::from(root.join("../fixtures/formats/Sponge.schem"));
        let layer = PackLayer {
            name: "Vanilla copy".into(),
            path: root.join("../assets/pack.zip"),
        };
        let packs = PackCache::default();
        let mut batches = 0;
        let metadata = decode(
            PreviewRequest {
                source: &schematic,
                layers: std::slice::from_ref(&layer),
                options: PreviewOptions {
                    chunk_size: Some(32),
                    thread_count: Some(2),
                    ..PreviewOptions::default()
                },
                limits: decode_limits(),
                max_texture_side: MAX_ATLAS_SIDE,
                solid: false,
                rules: None,
            },
            &packs,
            || Ok(()),
            |_, _| Ok(()),
            |_, _| Ok(()),
            |_| {
                batches += 1;
                Ok(())
            },
            |_, _, _| {},
        )
        .expect("preview with the texture pack stack");
        assert!(batches > 0);
        assert!(metadata.part_count > 0);
    }

    #[test]
    fn litematic_file_previews_accept_misnamed_schematics() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let file = std::env::temp_dir().join(format!("{}.LITEMATIC", uuid::Uuid::new_v4()));
        std::fs::copy(root.join("../fixtures/formats/Sponge.schem"), &file).unwrap();
        let result = decode_source(
            &Source::File(file.clone()),
            &decode_limits(),
            PreviewOptions::default(),
            &|| Ok(()),
        );
        std::fs::remove_file(file).unwrap();
        assert!(result.unwrap().0.block_count() > 0);
    }

    #[test]
    fn live_preview_can_restore_visible_geometry_after_the_initial_upload() {
        type Triangle<'a> = (u32, u32, bool, [&'a [u8]; 3]);

        fn triangles(batch: &MeshBatch) -> Vec<Triangle<'_>> {
            let stride = batch.vertex_stride as usize;
            let mut triangles = Vec::new();
            for part in &batch.parts {
                let size = part.index_size as usize;
                let end = part.index_offset + part.index_count as usize * size;
                let indices = &batch.geometry[part.index_offset..end];
                for face in indices.chunks_exact(3 * size) {
                    let vertices = std::array::from_fn(|corner| {
                        let bytes = &face[corner * size..(corner + 1) * size];
                        let index = match size {
                            2 => u16::from_le_bytes(bytes.try_into().unwrap()) as usize,
                            4 => u32::from_le_bytes(bytes.try_into().unwrap()) as usize,
                            _ => panic!("invalid index size"),
                        };
                        let start = part.vertex_offset + index * stride;
                        &batch.geometry[start..start + stride]
                    });
                    triangles.push((part.alpha_mode, part.texture_index, part.cap, vertices));
                }
            }
            // Opaque faces can arrive in any order, but blending depends on draw order.
            triangles.sort_by(|a, b| match (a.0, b.0) {
                (2, 2) => std::cmp::Ordering::Equal,
                _ => a.cmp(b),
            });
            triangles
        }

        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        for path in [
            "../fixtures/formats/Sponge.schem",
            "../fixtures/demos/中世纪小屋 by Linvin_.litematic",
        ] {
            let schematic = Source::from(root.join(path));
            let visible = std::cell::Cell::new(None);
            let mut index = 0;
            decode_live(
                PreviewRequest {
                    source: &schematic,
                    layers: &[],
                    options: PreviewOptions {
                        chunk_size: Some(32),
                        ..PreviewOptions::default()
                    },
                    limits: decode_limits(),
                    max_texture_side: MAX_ATLAS_SIDE,
                    solid: true,
                    rules: None,
                },
                &PackCache::default(),
                || Ok(()),
                |_, _| Ok(()),
                |_, _| Ok(()),
                |mut batch| {
                    if !batch.parts.is_empty() {
                        batch.textures.clear();
                        visible.set(Some((index, batch)));
                    }
                    index += 1;
                    Ok(())
                },
                |_, _, _| {},
                |metadata, stream| {
                    let details = metadata.details.as_ref().unwrap();
                    assert_eq!(details.file_bytes, schematic.read(|| Ok(()))?.len() as u64);
                    assert_eq!(
                        details.blocks,
                        metadata.counts.iter().map(|(_, n)| *n).sum::<u64>()
                    );
                    assert_eq!(details.block_types, Some(metadata.counts.len()));
                    let (index, original) = visible.take().expect("a visible page");
                    let restored = stream.remesh(index, &|| Ok(()))?;
                    assert_eq!(restored.origin, original.origin);
                    assert_eq!(restored.extent, original.extent);
                    assert_eq!(restored.info.min, original.info.min);
                    assert_eq!(restored.info.max, original.info.max);
                    assert_eq!(triangles(&restored), triangles(&original));
                    assert!(restored.textures.is_empty());
                    assert!(metadata.geometry_byte_length >= original.geometry.len());
                    Ok(())
                },
            )
            .expect("restore a live preview page");
        }
    }

    #[test]
    fn saved_layers_reorder_and_refresh_the_preview_when_a_zip_changes() {
        use crate::texture_packs::TexturePackLibrary;

        let root = std::env::temp_dir().join(format!("preview-stack-{}", uuid::Uuid::new_v4()));
        let library = TexturePackLibrary::new(root.clone());
        let red = [240, 1, 2, 255];
        let blue = [3, 4, 245, 255];
        let green = [5, 250, 6, 255];
        let first = library
            .import("Red", &resource_pack(&[("stone", red)]))
            .unwrap();
        let second = library
            .import("Blue", &resource_pack(&[("stone", blue), ("dirt", green)]))
            .unwrap();
        let path = root.join("stone.snbt");
        std::fs::write(
            &path,
            br#"{DataVersion:3953,size:[2,1,1],palette:["minecraft:stone","minecraft:dirt"],data:[{pos:[0,0,0],state:"minecraft:stone"},{pos:[1,0,0],state:"minecraft:dirt"}],entities:[]}"#,
        )
        .unwrap();
        let source = Source::from(path);
        let packs = PackCache::default();
        let preview = |layers: &[PackLayer]| {
            let mut colors = [false; 3];
            decode(
                PreviewRequest {
                    source: &source,
                    layers,
                    options: PreviewOptions::default(),
                    limits: decode_limits(),
                    max_texture_side: MAX_ATLAS_SIDE,
                    solid: false,
                    rules: None,
                },
                &packs,
                || Ok(()),
                |_, _| Ok(()),
                |_, _| Ok(()),
                |batch| {
                    if let Some(atlas) = batch.textures.iter().find(|texture| texture.index == 0) {
                        let (pixels, _) = atlas.pixels.as_chunks::<4>();
                        colors = [red, blue, green].map(|color| pixels.contains(&color));
                    }
                    Ok(())
                },
                |_, _, _| {},
            )?;
            Ok::<_, String>(colors)
        };

        let layers = library.layers().unwrap();
        assert_eq!(preview(&layers).unwrap(), [true, false, true]);
        library.set_order(&[second.id, first.id]).unwrap();
        let layers = library.layers().unwrap();
        assert_eq!(preview(&layers).unwrap(), [false, true, true]);

        let replacement = resource_pack(&[("stone", green)]);
        std::fs::write(&layers[0].path, &replacement).unwrap();
        assert_eq!(preview(&layers).unwrap(), [false, false, true]);
        let refreshed = cache::load(&layers[0].path, &replacement).unwrap();
        assert_eq!(
            refreshed.get_texture_pixels("minecraft:block/stone"),
            Some(green.as_slice())
        );
        std::fs::remove_file(&layers[0].path).unwrap();
        assert!(preview(&layers).unwrap_err().contains("Blue"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn solid_meshing_keeps_hidden_faces_for_section_caps() {
        let schematic = Source::Demo(resources::Demo::MedievalCottage);
        let run = |solid| {
            let packs = PackCache::default();
            decode(
                PreviewRequest {
                    source: &schematic,
                    layers: &[],
                    options: PreviewOptions {
                        chunk_size: Some(32),
                        thread_count: Some(2),
                        ..PreviewOptions::default()
                    },
                    limits: decode_limits(),
                    max_texture_side: MAX_ATLAS_SIDE,
                    solid,
                    rules: None,
                },
                &packs,
                || Ok(()),
                |_, _| Ok(()),
                |_, _| Ok(()),
                |_| Ok(()),
                |_, _, _| {},
            )
            .expect("a decodable fixture")
        };
        let culled = run(false);
        let solid = run(true);
        assert!(
            solid.triangle_count > culled.triangle_count,
            "solid {} vs culled {}",
            solid.triangle_count,
            culled.triangle_count
        );
        assert!(solid.geometry_byte_length > culled.geometry_byte_length);
    }

    #[test]
    fn malformed_stack_layer_is_rejected_with_its_name() {
        let custom = std::env::temp_dir().join(format!(
            "litematica-preview-stack-layer-{}.zip",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&custom, b"not a zip").unwrap();
        let layers = [PackLayer {
            name: "Broken".into(),
            path: custom.clone(),
        }];
        let packs = PackCache::default();
        let current = || Ok(());
        assert!(packs.resolve(&[], &current).is_ok());
        let error = match packs.resolve(&layers, &current) {
            Err(error) => error,
            Ok(_) => panic!("a malformed stack layer must not be accepted"),
        };
        assert!(error.contains("Broken"), "{error}");
        std::fs::remove_file(&custom).unwrap();
    }

    #[test]
    fn higher_priority_pack_wins_and_lower_pack_fills_missing_resources() {
        let high = resource_pack(&[("shared", [0, 0, 255, 255])]);
        let low = resource_pack(&[("shared", [255, 0, 0, 255]), ("low_only", [0, 255, 0, 255])]);
        let layers = [
            PackLayer {
                name: "High".into(),
                path: PathBuf::from("high.zip"),
            },
            PackLayer {
                name: "Low".into(),
                path: PathBuf::from("low.zip"),
            },
        ];
        let base =
            ResourcePackSource::from_bytes(&resource_pack(&[("base_only", [10, 20, 30, 255])]))
                .unwrap();
        let composed = compose_resource_packs(&base, &layers, |layer| {
            Ok(if layer.name == "High" {
                high.clone()
            } else {
                low.clone()
            })
        })
        .unwrap();

        assert_eq!(
            composed.get_texture_pixels("minecraft:block/shared"),
            Some([0_u8, 0, 255, 255].as_slice())
        );
        assert_eq!(
            composed.get_texture_pixels("minecraft:block/low_only"),
            Some([0_u8, 255, 0, 255].as_slice())
        );
        assert_eq!(
            composed.get_texture_pixels("minecraft:block/base_only"),
            Some([10_u8, 20, 30, 255].as_slice())
        );
    }

    #[test]
    fn invalid_layer_errors_name_the_pack() {
        let base = ResourcePackSource::from_resource_pack(Default::default());
        let layers = [PackLayer {
            name: "Broken".into(),
            path: PathBuf::from("broken.zip"),
        }];
        let error = compose_resource_packs(&base, &layers, |_| Ok(b"not a zip".to_vec()))
            .err()
            .expect("the invalid layer must fail");
        assert!(error.contains("Broken"), "{error}");
    }

    pub(crate) fn resource_pack(textures: &[(&str, [u8; 4])]) -> Vec<u8> {
        let mut files = vec![(
            "pack.mcmeta".to_owned(),
            br#"{"pack":{"pack_format":15,"description":"test"}}"#.to_vec(),
        )];
        for (name, color) in textures {
            files.push((
                format!("assets/minecraft/textures/block/{name}.png"),
                texture_png(*color),
            ));
        }
        zip_bytes(&files)
    }

    fn texture_png(color: [u8; 4]) -> Vec<u8> {
        let raw = [0, color[0], color[1], color[2], color[3]];
        let mut zlib = vec![0x78, 0x01, 0x01, 0x05, 0x00, 0xfa, 0xff];
        zlib.extend_from_slice(&raw);
        zlib.extend_from_slice(&adler32(&raw).to_be_bytes());
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        png_chunk(&mut png, b"IHDR", &[0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0]);
        png_chunk(&mut png, b"IDAT", &zlib);
        png_chunk(&mut png, b"IEND", &[]);
        png
    }

    fn png_chunk(png: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        png.extend_from_slice(&(data.len() as u32).to_be_bytes());
        png.extend_from_slice(kind);
        png.extend_from_slice(data);
        let mut crc = Vec::with_capacity(4 + data.len());
        crc.extend_from_slice(kind);
        crc.extend_from_slice(data);
        png.extend_from_slice(&crc32(&crc).to_be_bytes());
    }

    fn adler32(data: &[u8]) -> u32 {
        let mut a = 1_u32;
        let mut b = 0_u32;
        for byte in data {
            a = (a + u32::from(*byte)) % 65_521;
            b = (b + a) % 65_521;
        }
        (b << 16) | a
    }

    fn zip_bytes(entries: &[(String, Vec<u8>)]) -> Vec<u8> {
        let mut archive = Vec::new();
        let mut directory = Vec::new();
        for (name, data) in entries {
            let offset = archive.len() as u32;
            let crc = crc32(data);
            archive.extend_from_slice(&0x0403_4b50_u32.to_le_bytes());
            archive.extend_from_slice(&20_u16.to_le_bytes());
            archive.extend_from_slice(&[0; 2]);
            archive.extend_from_slice(&[0; 2]);
            archive.extend_from_slice(&[0; 4]);
            archive.extend_from_slice(&crc.to_le_bytes());
            archive.extend_from_slice(&(data.len() as u32).to_le_bytes());
            archive.extend_from_slice(&(data.len() as u32).to_le_bytes());
            archive.extend_from_slice(&(name.len() as u16).to_le_bytes());
            archive.extend_from_slice(&0_u16.to_le_bytes());
            archive.extend_from_slice(name.as_bytes());
            archive.extend_from_slice(data);

            directory.extend_from_slice(&0x0201_4b50_u32.to_le_bytes());
            directory.extend_from_slice(&20_u16.to_le_bytes());
            directory.extend_from_slice(&20_u16.to_le_bytes());
            directory.extend_from_slice(&[0; 2]);
            directory.extend_from_slice(&[0; 2]);
            directory.extend_from_slice(&[0; 4]);
            directory.extend_from_slice(&crc.to_le_bytes());
            directory.extend_from_slice(&(data.len() as u32).to_le_bytes());
            directory.extend_from_slice(&(data.len() as u32).to_le_bytes());
            directory.extend_from_slice(&(name.len() as u16).to_le_bytes());
            directory.extend_from_slice(&[0; 2]);
            directory.extend_from_slice(&[0; 2]);
            directory.extend_from_slice(&[0; 2]);
            directory.extend_from_slice(&[0; 2]);
            directory.extend_from_slice(&[0; 4]);
            directory.extend_from_slice(&offset.to_le_bytes());
            directory.extend_from_slice(name.as_bytes());
        }
        let directory_offset = archive.len() as u32;
        archive.extend_from_slice(&directory);
        archive.extend_from_slice(&0x0605_4b50_u32.to_le_bytes());
        archive.extend_from_slice(&[0; 4]);
        archive.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        archive.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        archive.extend_from_slice(&(directory.len() as u32).to_le_bytes());
        archive.extend_from_slice(&directory_offset.to_le_bytes());
        archive.extend_from_slice(&[0; 2]);
        archive
    }

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = !0_u32;
        for byte in data {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg());
            }
        }
        !crc
    }

    #[test]
    fn invalid_worker_and_chunk_combinations_are_rejected() {
        for value in [
            serde_json::json!({"chunkSize": null, "threadCount": 2}),
            serde_json::json!({"chunkSize": 48, "threadCount": null}),
            serde_json::json!({"chunkSize": 64, "threadCount": 1}),
        ] {
            assert!(
                serde_json::from_value::<LoadOptions>(value)
                    .unwrap()
                    .validate()
                    .is_err()
            );
        }
    }
}
