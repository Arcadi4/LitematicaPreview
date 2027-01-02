//! Synchronous entry points of the dedicated browser worker, never the UI thread.

use std::cell::{OnceCell, RefCell};

use bincode::Options;
use js_sys::{Function, Uint8Array};
use litematica_preview_core::{
    BlockRule, DecodedSchematic, MaterialMaps, MeshBatch, MeshStream, PreviewInfo, PreviewOptions,
    ShaderRules, decode_with_options, load_decoded_chunks, mesh_config, resource_pack_overlay,
};
use litematica_shaderpack::ids::IdMap;
use nucleation::meshing::ResourcePackSource;
use wasm_bindgen::prelude::*;

use super::colors;
use super::wire::{self, Event};
use crate::formats::{OccupiedBounds, decode_limits, occupied_bounds};
use crate::i18n::Language;
use crate::information::Details;
use crate::material_assets::thumbnail_pixels;

pub(crate) const MAX_PACK_BYTES: usize = 128 * 1024 * 1024;
// Include first-use pixels and draw metadata. The browser can queue every
// transferred batch while the previous scene is still on the GPU.
const MAX_SCENE_BYTES: usize = 256 * 1024 * 1024;
const CHUNK_SIZE: u16 = 16;
// An 8192² color atlas alone would consume the entire scene budget.
const MAX_SHADER_ATLAS_SIDE: u32 = 4096;

impl ShaderRules for wire::Shader<IdMap> {
    fn block(&self, name: &str, properties: &[(&str, &str)]) -> BlockRule {
        crate::render::pack::block_rule(&self.blocks, name, properties)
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

fn with_document<T>(
    data: Option<Vec<u8>>,
    vanilla: Option<Vec<u8>>,
    run: impl FnOnce(&Document, &mut Packs, PreviewOptions) -> Result<T, JsValue>,
) -> Result<T, JsValue> {
    let options = PreviewOptions {
        chunk_size: Some(CHUNK_SIZE),
        ..PreviewOptions::default()
    };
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
        if let Some(bytes) = vanilla {
            cache.packs.colors = None;
            cache.packs.merged = None;
            cache.packs.vanilla =
                Some(vanilla_pack(&bytes).map_err(|error| wire::failure("vanilla", &error))?);
        }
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
        if packs.vanilla.is_none() && packs.colors.is_none() {
            packs.colors = Some(colors::pack().map_err(|error| wire::failure("model", &error))?);
        }
        let base = packs
            .vanilla
            .as_ref()
            .or(packs.colors.as_ref())
            .expect("base pack initialized");
        if let Some(bytes) = overlay {
            packs.merged = None;
            if bytes.len() > MAX_PACK_BYTES {
                return Err(wire::failure(
                    "overlay",
                    &t!("web_worker.pack.too_large", limit = MAX_PACK_BYTES >> 20),
                ));
            }
            if !bytes.is_empty() {
                packs.merged = Some(resource_pack_overlay(base, &bytes).map_err(|error| {
                    wire::failure("overlay", &t!("web_worker.pack.invalid", error = error))
                })?);
            }
        }
        let (pack, texture_kind) = match &packs.merged {
            Some(pack) => (pack, "overlay"),
            None => (base, "model"),
        };
        let mut output = Output {
            remaining: MAX_SCENE_BYTES,
            geometry_bytes: 0,
            atlas_side: mesh_config().atlas_max_size,
            max_side,
            texture_limit: false,
            emit,
        };
        output
            .stream(document, pack, options, need_bounds, shader)
            .map_err(|error| {
                if error.contains("Atlas building error: Failed to pack ") {
                    let side = output.atlas_side;
                    wire::failure(
                        texture_kind,
                        &t!("preview.atlas.limit", error = error, side = side),
                    )
                } else {
                    wire::failure(
                        if output.texture_limit {
                            texture_kind
                        } else {
                            "model"
                        },
                        &error,
                    )
                }
            })
    })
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
        self.transfer(wire::encode(&event, self.remaining)?)
    }

    fn batch(&mut self, batch: MeshBatch) -> Result<(), String> {
        if batch
            .textures
            .iter()
            .any(|texture| texture.width.max(texture.height) > self.max_side)
        {
            self.texture_limit = true;
            return Err(t!("web_worker.pack.gpu_limit", limit = self.max_side));
        }
        if let Some(caps) = &batch.shaded_caps {
            // The compact rows and a two-sided cut can coexist with queued wire data.
            let retained = caps
                .largest_cut()
                .into_iter()
                .fold(caps.byte_length(), usize::saturating_add);
            self.remaining = self
                .remaining
                .checked_sub(retained)
                .ok_or_else(|| t!("web_io.wire.mesh_too_large").to_owned())?;
        }
        self.geometry_bytes += batch.geometry.len() as u64;
        self.send(Event::Batch(batch))
    }

    fn materials(&mut self, mut maps: MaterialMaps) -> Result<(), String> {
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
        pack: &ResourcePackSource,
        options: PreviewOptions,
        need_bounds: bool,
        shader: Option<Vec<u8>>,
    ) -> Result<(), String> {
        let bounds = &document.bounds;
        if need_bounds {
            self.send(Event::Bounds {
                min: bounds.min,
                max: bounds.max,
            })?;
        }
        let info = if let Some(bytes) = shader {
            let rules = bincode::DefaultOptions::new()
                .deserialize(&bytes)
                .map_err(|error| error.to_string())?;
            drop(bytes);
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
        let config = mesh_config().with_atlas_max_size(self.max_side.min(MAX_SHADER_ATLAS_SIDE));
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
                self.transfer(wire::encode_resources(
                    pack,
                    paths,
                    self.max_side,
                    self.remaining,
                )?)?;
                self.materials(stream.material_maps())?;
            }
        }
        if info.part_count == 0 {
            return Err(t!("web.no_geometry").into());
        }
        Ok(info)
    }
}
