//! Synchronous entry point of the dedicated browser worker, never the UI thread.

use std::cell::RefCell;

use js_sys::Function;
use litematica_preview_core::{
    PreviewOptions, decode_with_options, load_chunks, resource_pack_overlay,
};
use nucleation::meshing::ResourcePackSource;
use wasm_bindgen::prelude::*;

use super::colors;
use super::wire::{self, Event};

pub(crate) const MAX_SCHEMATIC_BYTES: usize = 64 * 1024 * 1024;
pub(crate) const MAX_PACK_BYTES: usize = 128 * 1024 * 1024;
// Include first-use pixels and draw metadata. The browser can queue every
// transferred batch while the previous scene is still on the GPU.
const MAX_SCENE_BYTES: usize = 256 * 1024 * 1024;

struct Packs {
    base: ResourcePackSource,
    merged: Option<ResourcePackSource>,
}

thread_local! {
    static PACKS: RefCell<Option<Packs>> = const { RefCell::new(None) };
}

/// Only changed ZIPs cross the worker boundary. A new base invalidates its
/// overlay. An omitted overlay reuses the current one; an empty one clears it.
/// Terminating the worker cancels a synchronous job and discards this cache.
#[wasm_bindgen]
pub fn mesh(
    data: &[u8],
    vanilla: Option<Vec<u8>>,
    overlay: Option<Vec<u8>>,
    max_side: u32,
    need_bounds: bool,
    emit: &Function,
) -> Result<(), JsValue> {
    if data.len() > MAX_SCHEMATIC_BYTES {
        return Err("Choose a schematic no larger than 64 MiB.".into());
    }
    PACKS.with_borrow_mut(|cache| {
        if vanilla.is_some() || cache.is_none() {
            *cache = None;
            let base = match vanilla {
                Some(bytes) => {
                    // worker.js distinguishes a bad download (retryable) from
                    // errors in the user's schematic or texture pack.
                    let pack = ResourcePackSource::from_bytes(&bytes).map_err(|error| {
                        js_sys::Error::new(&format!("Could not read pack.zip: {error}"))
                    })?;
                    if pack.pack().texture_count() == 0 {
                        return Err(js_sys::Error::new("No block textures in pack.zip.").into());
                    }
                    pack
                }
                None => colors::pack()?,
            };
            *cache = Some(Packs { base, merged: None });
        }
        let packs = cache.as_mut().expect("base pack initialized");
        if let Some(bytes) = overlay {
            packs.merged = None;
            if bytes.len() > MAX_PACK_BYTES {
                return Err("Choose a texture pack no larger than 128 MiB.".into());
            }
            if !bytes.is_empty() {
                packs.merged = Some(resource_pack_overlay(&packs.base, &bytes)?);
            }
        }
        let pack = packs.merged.as_ref().unwrap_or(&packs.base);
        stream(data, pack, max_side, need_bounds, emit).map_err(JsValue::from)
    })
}

fn stream(
    data: &[u8],
    pack: &ResourcePackSource,
    max_side: u32,
    need_bounds: bool,
    emit: &Function,
) -> Result<(), String> {
    // Core's pull stream starts a native thread even for a one-job window.
    // The push API with thread_count=None meshes inline, one compact chunk at
    // a time. Core includes the atlas in the first nonempty batch.
    let options = PreviewOptions {
        chunk_size: Some(16),
        thread_count: None,
        ..PreviewOptions::default()
    };
    let mut remaining = MAX_SCENE_BYTES;
    let mut send = |event| {
        let bytes = wire::encode(&event, remaining)?;
        remaining -= bytes.length() as usize;
        emit.call1(&JsValue::UNDEFINED, &bytes)
            .map(|_| ())
            .map_err(|_| "Could not transfer preview data to the viewer.".to_owned())
    };
    if need_bounds {
        // Core's inline stream only returns bounds at completion. Drop the compact
        // source before meshing so the first chunk can use the full model's frame.
        let source =
            decode_with_options(data, &crate::formats::decode_limits(), options, || Ok(()))
                .map_err(|error| error.to_string())?;
        let (x, y, z) = source.content_origin();
        let (w, h, d) = source.content_dimensions();
        let min = [x, y, z].map(|v| v as f32 - 0.5);
        let max = [min[0] + w as f32, min[1] + h as f32, min[2] + d as f32];
        send(Event::Bounds { min, max })?;
    }
    let info = load_chunks(
        data,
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
    // Coordinates are block centers. The outer half-block faces belong to
    // the adjacent occupied layer, not the next (empty) one.
    let min_layer = (info.min[1] + 0.5).floor() as i32;
    let max_layer = ((info.max[1] - 0.5).ceil() as i32).max(min_layer);
    send(Event::Done {
        info,
        min_layer,
        max_layer,
    })
}
