//! Mesh generation runs on the dedicated browser worker, never the UI thread.

pub(crate) mod world;

use std::cell::{OnceCell, RefCell};

use bincode::Options;
use js_sys::{Function, Uint8Array};
use litematica_preview_core::{
    BlockRule, DecodedSchematic, MaterialMaps, MeshBatch, MeshStream, PreviewInfo, PreviewOptions,
    ShaderRules, decode_with_options, load_decoded_chunks, mesh_config, resource_pack_overlay,
};
use litematica_shaderpack::ids::IdMap;
use litematica_viewer::Details;
use nucleation::meshing::ResourcePackSource;
use wasm_bindgen::prelude::*;

use super::colors;
use super::wire::{self, Event};
use crate::formats::{OccupiedBounds, decode_limits, occupied_bounds};
use crate::i18n::Language;
use crate::ui::material_assets::thumbnail_pixels;

pub(crate) const MAX_PACK_BYTES: usize = 128 * 1024 * 1024;
// Include first-use pixels and draw metadata. The browser can queue every
// transferred batch while the previous scene is still on the GPU.
const MAX_SCENE_BYTES: usize = 256 * 1024 * 1024;
const CHUNK_SIZE: u16 = 16;
// An 8192² color atlas alone would consume the entire scene budget.
const MAX_ATLAS_SIDE: u32 = 4096;

impl ShaderRules for wire::Shader<IdMap> {
    fn block(&self, name: &str, properties: &[(&str, &str)]) -> BlockRule {
        litematica_render::pack::block_rule(&self.blocks, name, properties)
    }

    fn entity(&self, name: &str) -> i32 {
        self.entities.entity(name).unwrap_or(-1)
    }
}

struct Document {
    source: DecodedSchematic,
    bounds: OccupiedBounds,
    file_bytes: usize,
    counts: OnceCell<Vec<(String, u64)>>,
}

impl Document {
    fn counts(&self) -> &[(String, u64)] {
        self.counts.get_or_init(|| self.source.block_counts())
    }
}

struct Cache {
    document: Option<Document>,
    packs: Packs,
}

#[derive(Default)]
struct Packs {
    colors: Option<ResourcePackSource>,
    vanilla: Option<ResourcePackSource>,
    merged: Option<ResourcePackSource>,
}

thread_local! {
    static CACHE: RefCell<Cache> = const { RefCell::new(Cache {
        document: None,
        packs: Packs {
            colors: None,
            vanilla: None,
            merged: None,
        },
    }) };
}

// A reused worker has its own WASM instance and may outlive a language change.
#[wasm_bindgen]
pub fn set_worker_language(chinese: bool) {
    if chinese != crate::i18n::is_chinese() {
        let language = if chinese {
            Language::SimplifiedChinese
        } else {
            Language::English
        };
        language.apply();
    }
}

fn preview_options() -> PreviewOptions {
    // Core meshes on the caller when thread_count is unset, including on WASM.
    PreviewOptions {
        chunk_size: Some(CHUNK_SIZE),
        ..PreviewOptions::default()
    }
}

fn with_document<T>(
    data: Option<Vec<u8>>,
    vanilla: Option<Vec<u8>>,
    run: impl FnOnce(&Document, &mut Packs, PreviewOptions) -> Result<T, JsValue>,
) -> Result<T, JsValue> {
    let options = preview_options();
    CACHE.with_borrow_mut(|cache| {
        if let Some(bytes) = data {
            // A failed replacement can replay the committed Blob on a fresh worker.
            cache.document = None;
            let source = decode_with_options(&bytes, &decode_limits(), options, || Ok(()))
                .map_err(|error| {
                    wire::failure(
                        "model",
                        &t!("web_worker.model.decode_failed", error = error),
                    )
                })?;
            let bounds =
                occupied_bounds(&source).map_err(|error| wire::failure("model", &error))?;
            cache.document = Some(Document {
                source,
                bounds,
                file_bytes: bytes.len(),
                counts: OnceCell::new(),
            });
        }
        let document = cache
            .document
            .as_ref()
            .ok_or_else(|| wire::failure("model", t!("web_worker.model.none")))?;
        cache.packs.update(vanilla)?;
        run(document, &mut cache.packs, options)
    })
}

#[wasm_bindgen]
pub fn materials(data: Option<Vec<u8>>, vanilla: Option<Vec<u8>>) -> Result<Uint8Array, JsValue> {
    with_document(data, vanilla, |document, packs, _| {
        // Never use the color stand-ins or a user overlay for item artwork.
        let pack = packs.vanilla.as_ref().map(ResourcePackSource::pack);
        wire::encode_materials(document.counts(), |id| {
            pack.and_then(|pack| thumbnail_pixels(pack, id))
        })
        .map_err(|error| wire::failure("materials", &error))
    })
}

/// Omit data to remesh the last completed document. A new base resets its
/// overlay. Omit the overlay to reuse it or send an empty one to clear it.
/// Shader rules apply only to this request, even on a reused worker.
#[wasm_bindgen]
pub fn mesh(
    data: Option<Vec<u8>>,
    vanilla: Option<Vec<u8>>,
    overlay: Option<Vec<u8>>,
    max_side: u32,
    need_bounds: bool,
    shader: Option<Vec<u8>>,
    emit: &Function,
) -> Result<(), JsValue> {
    with_document(data, vanilla, |document, packs, options| {
        let mut output = packs.prepare(overlay, max_side, shader, emit)?;
        output
            .stream(document, options, need_bounds)
            .map_err(|error| output.failure(error))
    })
}

impl Packs {
    fn update(&mut self, vanilla: Option<Vec<u8>>) -> Result<(), JsValue> {
        if let Some(bytes) = vanilla {
            self.colors = None;
            self.merged = None;
            self.vanilla =
                Some(vanilla_pack(&bytes).map_err(|error| wire::failure("vanilla", &error))?);
        }
        Ok(())
    }

    fn prepare<'a>(
        &'a mut self,
        overlay: Option<Vec<u8>>,
        max_side: u32,
        shader: Option<Vec<u8>>,
        emit: &'a Function,
    ) -> Result<Output<'a>, JsValue> {
        if self.vanilla.is_none() && self.colors.is_none() {
            self.colors = Some(colors::pack().map_err(|error| wire::failure("model", &error))?);
        }
        let base = self
            .vanilla
            .as_ref()
            .or(self.colors.as_ref())
            .expect("base pack initialized");
        if let Some(bytes) = overlay {
            self.merged = None;
            if bytes.len() > MAX_PACK_BYTES {
                return Err(wire::failure(
                    "overlay",
                    &t!("web_worker.pack.too_large", limit = MAX_PACK_BYTES >> 20),
                ));
            }
            if !bytes.is_empty() {
                self.merged = Some(resource_pack_overlay(base, &bytes).map_err(|error| {
                    wire::failure("overlay", &t!("web_worker.pack.invalid", error = error))
                })?);
            }
        }
        let rules = shader
            .map(|bytes| bincode::DefaultOptions::new().deserialize(&bytes))
            .transpose()
            .map_err(|error| wire::failure("model", &error.to_string()))?;
        let (pack, texture_kind) = match &self.merged {
            Some(pack) => (pack, "overlay"),
            None => (base, "model"),
        };
        Ok(Output {
            pack,
            rules,
            texture_kind,
            remaining: MAX_SCENE_BYTES,
            geometry_bytes: 0,
            atlas_side: mesh_config().atlas_max_size,
            max_side,
            texture_limit: false,
            emit,
        })
    }
}

impl Output<'_> {
    fn failure(&self, error: String) -> JsValue {
        let texture_kind = self.texture_kind;
        if error.contains("Atlas building error: Failed to pack ") {
            let side = self.atlas_side;
            wire::failure(
                texture_kind,
                &t!("preview.atlas.limit", error = error, side = side),
            )
        } else if self.texture_limit {
            wire::failure(texture_kind, &error)
        } else {
            wire::failure("model", &error)
        }
    }
}

fn vanilla_pack(bytes: &[u8]) -> Result<ResourcePackSource, String> {
    let pack = ResourcePackSource::from_bytes(bytes)
        .map_err(|error| t!("web_worker.pack.vanilla_read_failed", error = error))?;
    if pack.pack().texture_count() == 0 {
        return Err(t!("web_worker.pack.no_textures").into());
    }
    Ok(pack)
}

struct Output<'a> {
    pack: &'a ResourcePackSource,
    rules: Option<wire::Shader<IdMap>>,
    texture_kind: &'static str,
    remaining: usize,
    geometry_bytes: u64,
    max_side: u32,
    atlas_side: u32,
    texture_limit: bool,
    emit: &'a Function,
}

impl Output<'_> {
    fn transfer(&mut self, bytes: Uint8Array) -> Result<(), String> {
        self.remaining -= bytes.length() as usize;
        self.emit
            .call1(&JsValue::UNDEFINED, &bytes)
            .map(|_| ())
            .map_err(|_| t!("web_worker.transfer_failed").to_owned())
    }

    fn send(&mut self, event: Event) -> Result<(), String> {
        let bytes = wire::encode(&event, self.remaining)?
            .ok_or_else(|| t!("web_io.wire.mesh_too_large").to_owned())?;
        self.transfer(bytes)
    }

    fn batch(&mut self, batch: MeshBatch) -> Result<(), String> {
        if self.try_batch(batch)? {
            Ok(())
        } else {
            Err(t!("web_io.wire.mesh_too_large").into())
        }
    }

    fn try_batch(&mut self, batch: MeshBatch) -> Result<bool, String> {
        if batch
            .textures
            .iter()
            .any(|texture| texture.width.max(texture.height) > self.max_side)
        {
            self.texture_limit = true;
            return Err(t!("web_worker.pack.gpu_limit", limit = self.max_side));
        }
        // The compact rows and a two-sided cut can coexist with queued wire data.
        let retained = batch.shaded_caps.as_ref().map_or(0, |caps| {
            caps.largest_cut()
                .into_iter()
                .fold(caps.byte_length(), usize::saturating_add)
        });
        let geometry = batch.geometry.len() as u64;
        let Some(budget) = self.remaining.checked_sub(retained) else {
            return Ok(false);
        };
        if batch.geometry.len() > budget {
            return Ok(false);
        }
        let Some(bytes) = wire::encode(&Event::Batch(batch), budget)? else {
            return Ok(false);
        };
        self.remaining -= retained;
        self.geometry_bytes += geometry;
        self.transfer(bytes)?;
        Ok(true)
    }

    fn shader_assets(
        &mut self,
        pack: &ResourcePackSource,
        paths: Vec<String>,
        mut maps: MaterialMaps,
    ) -> Result<(), String> {
        self.transfer(wire::encode_resources(
            pack,
            paths,
            self.max_side,
            self.remaining,
        )?)?;
        let bytes = maps
            .normal
            .iter()
            .chain(&maps.specular)
            .map(|texture| texture.pixels.len())
            .sum::<usize>();
        if bytes > self.remaining {
            return Err(t!("web_io.wire.mesh_too_large").into());
        }
        if maps.normal.is_some() {
            self.send(Event::Materials(Box::new(MaterialMaps {
                normal: maps.normal.take(),
                specular: None,
            })))?;
        }
        if maps.specular.is_some() {
            self.send(Event::Materials(Box::new(maps)))?;
        }
        Ok(())
    }

    fn stream(
        &mut self,
        document: &Document,
        options: PreviewOptions,
        need_bounds: bool,
    ) -> Result<(), String> {
        let bounds = &document.bounds;
        if need_bounds {
            self.send(Event::Bounds {
                min: bounds.min,
                max: bounds.max,
            })?;
        }
        let pack = self.pack;
        let info = if let Some(rules) = self.rules.take() {
            self.shaded(&document.source, pack, rules)?
        } else {
            load_decoded_chunks(
                &document.source,
                pack,
                options,
                |batch| self.batch(batch),
                |_, _| Ok(()),
                || Ok(()),
            )?
        };
        self.send(Event::Done {
            info,
            details: need_bounds.then(|| {
                Box::new(Details::new(
                    &document.source,
                    document.file_bytes,
                    document.counts(),
                ))
            }),
            geometry_bytes: self.geometry_bytes,
            min_layer: bounds.min_layer,
            max_layer: bounds.max_layer,
        })
    }

    fn shaded(
        &mut self,
        source: &DecodedSchematic,
        pack: &ResourcePackSource,
        rules: wire::Shader<IdMap>,
    ) -> Result<PreviewInfo, String> {
        let config = mesh_config().with_atlas_max_size(self.max_side.min(MAX_ATLAS_SIDE));
        self.atlas_side = config.atlas_max_size;
        let current = || Ok(());
        let mut stream = MeshStream::with_rules(source, pack, &config, &rules, 1, &current)?;
        let mut resources = Some(rules.resources);
        let mut info = PreviewInfo {
            block_count: source.block_count(),
            block_entity_count: source.block_entity_count(),
            min: [f32::INFINITY; 3],
            max: [f32::NEG_INFINITY; 3],
            ..PreviewInfo::default()
        };
        while let Some(batch) = stream.next(&current)? {
            if batch.parts.is_empty() && batch.shaded_caps.is_none() {
                continue;
            }
            info.triangle_count += batch.info.triangle_count;
            info.part_count += batch.info.part_count;
            info.texture_count = batch.info.texture_count;
            for axis in 0..3 {
                info.min[axis] = info.min[axis].min(batch.info.min[axis]);
                info.max[axis] = info.max[axis].max(batch.info.max[axis]);
            }
            self.batch(batch)?;
            if info.part_count != 0
                && let Some(paths) = resources.take()
            {
                self.shader_assets(pack, paths, stream.material_maps())?;
            }
        }
        if info.part_count == 0 {
            return Err(t!("web.no_geometry").into());
        }
        Ok(info)
    }
}
