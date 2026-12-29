//! Synchronous entry point of the dedicated browser worker, never the UI thread.

use std::cell::RefCell;

use js_sys::Function;
use litematica_preview_core::{
    DecodedSchematic, PreviewOptions, decode_with_options, load_decoded_chunks,
    resource_pack_overlay,
};
use nucleation::meshing::ResourcePackSource;
use wasm_bindgen::prelude::*;

use super::colors;
use super::wire::{self, Event};
use crate::formats::{OccupiedBounds, decode_limits, occupied_bounds};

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
    base: Option<ResourcePackSource>,
    merged: Option<ResourcePackSource>,
}

thread_local! {
    static CACHE: RefCell<Cache> = const { RefCell::new(Cache {
        document: None,
        base: None,
        merged: None,
    }) };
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
    let options = PreviewOptions {
        chunk_size: Some(16),
        ..PreviewOptions::default()
    };
    let pending = data
        .map(|bytes| {
            let source = decode_with_options(&bytes, &decode_limits(), options, || Ok(()))
                .map_err(|error| wire::failure("model", &error.to_string()))?;
            let bounds =
                occupied_bounds(&source).map_err(|error| wire::failure("model", &error))?;
            Ok::<_, JsValue>(Document { source, bounds })
        })
        .transpose()?;
    CACHE.with_borrow_mut(|cache| {
        let document = pending
            .as_ref()
            .or(cache.document.as_ref())
            .ok_or_else(|| wire::failure("model", "No schematic is open."))?;
        if let Some(bytes) = vanilla {
            cache.merged = None;
            cache.base =
                Some(vanilla_pack(&bytes).map_err(|error| wire::failure("vanilla", &error))?);
        } else if cache.base.is_none() {
            cache.base = Some(colors::pack().map_err(|error| wire::failure("model", &error))?);
        }
        let base = cache.base.as_ref().expect("base pack initialized");
        if let Some(bytes) = overlay {
            cache.merged = None;
            if bytes.len() > MAX_PACK_BYTES {
                return Err(wire::failure(
                    "overlay",
                    "Choose a texture pack no larger than 128 MiB.",
                ));
            }
            if !bytes.is_empty() {
                cache.merged = Some(
                    resource_pack_overlay(base, &bytes)
                        .map_err(|error| wire::failure("overlay", &error))?,
                );
            }
        }
        let pack = cache.merged.as_ref().unwrap_or(base);
        stream(document, pack, options, max_side, need_bounds, emit)
            .map_err(|error| wire::failure("model", &error))?;
        if pending.is_some() {
            cache.document = pending;
        }
        Ok(())
    })
}

fn vanilla_pack(bytes: &[u8]) -> Result<ResourcePackSource, String> {
    let pack = ResourcePackSource::from_bytes(bytes)
        .map_err(|error| format!("Could not read pack.zip: {error}"))?;
    if pack.pack().texture_count() == 0 {
        return Err("No block textures in pack.zip.".into());
    }
    Ok(pack)
}

fn stream(
    document: &Document,
    pack: &ResourcePackSource,
    options: PreviewOptions,
    max_side: u32,
    need_bounds: bool,
    emit: &Function,
) -> Result<(), String> {
    let mut remaining = MAX_SCENE_BYTES;
    let mut send = |event| {
        let bytes = wire::encode(&event, remaining)?;
        remaining -= bytes.length() as usize;
        emit.call1(&JsValue::UNDEFINED, &bytes)
            .map(|_| ())
            .map_err(|_| "Could not transfer preview data to the viewer.".to_owned())
    };
    let bounds = &document.bounds;
    if need_bounds {
        send(Event::Bounds {
            min: bounds.min,
            max: bounds.max,
        })?;
    }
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
                return Err(format!(
                    "A texture exceeds the GPU limit of {max_side} pixels."
                ));
            }
            send(Event::Batch(batch))
        },
        |_, _| Ok(()),
        || Ok(()),
    )?;
    send(Event::Done {
        info,
        min_layer: bounds.min_layer,
        max_layer: bounds.max_layer,
    })
}
