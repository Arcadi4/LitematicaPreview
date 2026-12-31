//! Synchronous entry points of the dedicated browser worker, never the UI thread.

use std::cell::RefCell;

use js_sys::{Function, Uint8Array};
use litematica_preview_core::{
    DecodedSchematic, PreviewOptions, decode_with_options, load_decoded_chunks,
    resource_pack_overlay,
};
use nucleation::meshing::ResourcePackSource;
use wasm_bindgen::prelude::*;

use super::colors;
use super::wire::{self, Event};
use crate::formats::{OccupiedBounds, decode_limits, occupied_bounds};
use crate::i18n::Language;
use crate::material_assets::thumbnail_pixels;

pub(crate) const MAX_PACK_BYTES: usize = 128 * 1024 * 1024;
// Include first-use pixels and draw metadata. The browser can queue every
// transferred batch while the previous scene is still on the GPU.
const MAX_SCENE_BYTES: usize = 256 * 1024 * 1024;

struct Document {
    source: DecodedSchematic,
    bounds: OccupiedBounds,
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
        chunk_size: Some(16),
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
            cache.document = Some(Document { source, bounds });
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
        let counts = document.source.block_counts();
        // Never use the color stand-ins or a user overlay for item artwork.
        let pack = packs.vanilla.as_ref().map(ResourcePackSource::pack);
        wire::encode_materials(counts.into_iter().map(|(id, count)| wire::MaterialRow {
            icon: pack.and_then(|pack| thumbnail_pixels(pack, &id)),
            id,
            count,
        }))
        .map_err(|error| wire::failure("materials", &error))
    })
}

/// Omit data to remesh the last completed document. A new base resets its
/// overlay. Omit the overlay to reuse it or send an empty one to clear it.
#[wasm_bindgen]
pub fn mesh(
    data: Option<Vec<u8>>,
    vanilla: Option<Vec<u8>>,
    overlay: Option<Vec<u8>>,
    max_side: u32,
    need_bounds: bool,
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
        stream(
            document,
            pack,
            texture_kind,
            options,
            max_side,
            need_bounds,
            emit,
        )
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

fn stream(
    document: &Document,
    pack: &ResourcePackSource,
    texture_kind: &str,
    options: PreviewOptions,
    max_side: u32,
    need_bounds: bool,
    emit: &Function,
) -> Result<(), JsValue> {
    let model_error = |error: String| wire::failure("model", &error);
    let mut remaining = MAX_SCENE_BYTES;
    let mut send = |event| {
        let bytes = wire::encode(&event, remaining)?;
        remaining -= bytes.length() as usize;
        emit.call1(&JsValue::UNDEFINED, &bytes)
            .map(|_| ())
            .map_err(|_| t!("web_worker.transfer_failed").to_owned())
    };
    let bounds = &document.bounds;
    if need_bounds {
        send(Event::Bounds {
            min: bounds.min,
            max: bounds.max,
        })
        .map_err(model_error)?;
    }
    let mut failure_kind = "model";
    let info = load_decoded_chunks(
        &document.source,
        pack,
        options,
        |batch| {
            if batch
                .textures
                .iter()
                .any(|texture| texture.width.max(texture.height) > max_side)
            {
                failure_kind = texture_kind;
                return Err(t!("web_worker.pack.gpu_limit", limit = max_side));
            }
            send(Event::Batch(batch))
        },
        |_, _| Ok(()),
        || Ok(()),
    )
    .map_err(|error| {
        // The core builds the shared atlas before delivering any batches.
        if error.contains("Atlas building error: Failed to pack ") {
            let side = litematica_preview_core::mesh_config().atlas_max_size;
            wire::failure(
                texture_kind,
                &t!("preview.atlas.limit", error = error, side = side),
            )
        } else {
            wire::failure(failure_kind, &error)
        }
    })?;
    send(Event::Done {
        info,
        min_layer: bounds.min_layer,
        max_layer: bounds.max_layer,
    })
    .map_err(model_error)
}
