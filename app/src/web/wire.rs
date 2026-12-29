//! Private protocol between two instances of the same WASM module. Records
//! go through bincode. RGBA and packed vertex/index data travel as raw bytes
//! in the same transferable buffer.

use std::sync::Arc;

use bincode::Options;
use js_sys::{Object, Reflect, Uint8Array};
use litematica_preview_core::{
    CapRange, CutGroup, CutSide, Liquid, MeshBatch, MeshPart, PartClass, PreviewInfo, ShadedCaps,
    Texture,
};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use wasm_bindgen::JsValue;

use crate::formats::decode_limits;
use crate::material_assets::THUMBNAIL_BYTES;

#[derive(Serialize, Deserialize)]
pub(crate) enum Event {
    Bounds {
        min: [f32; 3],
        max: [f32; 3],
    },
    Batch(#[serde(with = "Batch")] MeshBatch),
    Done {
        #[serde(with = "Info")]
        info: PreviewInfo,
        min_layer: i32,
        max_layer: i32,
    },
}

pub(crate) struct MaterialRow {
    pub id: String,
    pub count: u64,
    pub icon: Option<Vec<u8>>,
}

// Independent of the mesh budget: the scene may still be on the GPU. Encode
// one row at a time so we never retain a second collection of thumbnail pixels.
const MAX_MATERIALS_BYTES: usize = 16 * 1024 * 1024;

/// Row count followed by (ID, block count, has icon) and optional fixed-size RGBA.
pub(super) fn encode_materials(
    rows: impl ExactSizeIterator<Item = MaterialRow>,
) -> Result<Uint8Array, String> {
    if rows.len() > decode_limits().max_palette_entries {
        return Err(t!("web_io.wire.materials_too_large").into());
    }
    let mut bytes = Vec::new();
    let codec = bincode::DefaultOptions::new();
    codec
        .serialize_into(&mut bytes, &rows.len())
        .map_err(|error| error.to_string())?;
    for row in rows {
        codec
            .serialize_into(&mut bytes, &(row.id, row.count, row.icon.is_some()))
            .map_err(|error| error.to_string())?;
        if let Some(icon) = row.icon {
            bytes.extend_from_slice(&icon);
        }
        if bytes.len() > MAX_MATERIALS_BYTES {
            return Err(t!("web_io.wire.materials_too_large").into());
        }
    }
    Ok(Uint8Array::from(bytes.as_slice()))
}

pub(super) fn decode_materials(bytes: &Uint8Array) -> Result<Vec<MaterialRow>, String> {
    if bytes.length() as usize > MAX_MATERIALS_BYTES {
        return Err(t!("web_io.wire.materials_too_large").into());
    }
    let invalid = || t!("web_io.wire.incomplete_materials");
    let data = bytes.to_vec();
    let mut input = data.as_slice();
    let codec = bincode::DefaultOptions::new().with_limit(MAX_MATERIALS_BYTES as u64);
    let len: usize = codec.deserialize_from(&mut input).map_err(|_| invalid())?;
    if len > decode_limits().max_palette_entries {
        return Err(t!("web_io.wire.materials_too_large").into());
    }
    let mut rows = Vec::with_capacity(len);
    for _ in 0..len {
        let (id, count, has_icon): (String, u64, bool) = bincode::DefaultOptions::new()
            .with_limit(input.len() as u64)
            .deserialize_from(&mut input)
            .map_err(|_| invalid())?;
        let icon = if has_icon {
            let pixels = input.split_off(..THUMBNAIL_BYTES).ok_or_else(invalid)?;
            Some(pixels.to_vec())
        } else {
            None
        };
        rows.push(MaterialRow { id, count, icon });
    }
    if !input.is_empty() {
        return Err(invalid().into());
    }
    Ok(rows)
}

pub(super) fn failure(kind: &str, message: &str) -> JsValue {
    let error = Object::new();
    Reflect::set(&error, &"kind".into(), &kind.into()).unwrap();
    Reflect::set(&error, &"message".into(), &message.into()).unwrap();
    error.into()
}

/// [header end: u32 LE][metadata][RGBA planes in texture order][geometry]
pub(super) fn encode(event: &Event, budget: usize) -> Result<Uint8Array, String> {
    let mut header = vec![0; 4];
    bincode::DefaultOptions::new()
        .serialize_into(&mut header, event)
        .map_err(|error| error.to_string())?;
    let end = header.len() as u32;
    header[..4].copy_from_slice(&end.to_le_bytes());
    let mut size = header.len();
    if let Event::Batch(batch) = event {
        size = size.saturating_add(batch.geometry.len());
        for texture in &batch.textures {
            size = size.saturating_add(texture.pixels.len());
        }
    }
    if size > budget {
        return Err(t!("web_io.wire.mesh_too_large").into());
    }
    let bytes = Uint8Array::new_with_length(size as u32);
    bytes.subarray(0, end).copy_from(&header);
    if let Event::Batch(batch) = event {
        let mut offset = end;
        for texture in &batch.textures {
            let next = offset + texture.pixels.len() as u32;
            bytes.subarray(offset, next).copy_from(&texture.pixels);
            offset = next;
        }
        bytes
            .subarray(offset, bytes.length())
            .copy_from(&batch.geometry);
    }
    Ok(bytes)
}

pub(crate) fn decode(bytes: &Uint8Array) -> Result<Event, String> {
    let invalid = || t!("web_io.wire.incomplete_mesh");
    let mut offset = 0u32;
    let mut take = |length| {
        let end = offset.checked_add(length).ok_or_else(invalid)?;
        if end > bytes.length() {
            return Err(invalid());
        }
        let view = bytes.subarray(offset, end);
        offset = end;
        Ok(view)
    };
    let mut prefix = [0; 4];
    take(4)?.copy_to(&mut prefix);
    let length = u32::from_le_bytes(prefix)
        .checked_sub(4)
        .ok_or_else(invalid)?;
    let mut event: Event = bincode::DefaultOptions::new()
        .deserialize(&take(length)?.to_vec())
        .map_err(|error| error.to_string())?;
    if let Event::Batch(batch) = &mut event {
        for texture in &mut batch.textures {
            let length = texture
                .width
                .checked_mul(texture.height)
                .and_then(|pixels| pixels.checked_mul(4))
                .ok_or_else(invalid)?;
            texture.pixels = take(length)?.to_vec();
        }
        batch.geometry = bytes.subarray(offset, bytes.length()).to_vec();
    }
    Ok(event)
}

// Serde remote derives keep Core as the only in-memory representation. A
// change to a Core record also changes the fields required by its initializer.
#[derive(Serialize, Deserialize)]
#[serde(remote = "PreviewInfo")]
struct Info {
    block_count: i64,
    block_entity_count: i64,
    triangle_count: u64,
    part_count: u32,
    texture_count: u32,
    min: [f32; 3],
    max: [f32; 3],
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "MeshBatch")]
struct Batch {
    #[serde(skip)]
    geometry: Vec<u8>,
    vertex_stride: u32,
    #[serde(with = "parts")]
    parts: Vec<MeshPart>,
    #[serde(with = "caps")]
    caps: Vec<CapRange>,
    // The browser only requests the classic (non-shader) mesh layout.
    #[serde(skip)]
    shaded_caps: Option<Arc<ShadedCaps>>,
    #[serde(with = "textures")]
    textures: Vec<Texture>,
    origin: [f32; 3],
    extent: [f32; 3],
    source_min: [f32; 3],
    source_max: [f32; 3],
    chunk_coord: Option<(i32, i32, i32)>,
    vertex_count: u32,
    index_count: u32,
    #[serde(with = "Info")]
    info: PreviewInfo,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "Texture")]
struct Image {
    index: u32,
    #[serde(skip)]
    pixels: Vec<u8>,
    width: u32,
    height: u32,
    repeat: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "CapRange")]
struct Cap {
    part: usize,
    layer: i32,
    first_index: u32,
    index_count: u32,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "MeshPart")]
struct Part {
    vertex_offset: usize,
    index_offset: usize,
    vertex_count: u32,
    index_count: u32,
    index_size: u32,
    alpha_mode: u32,
    texture_index: u32,
    // Column seams and shader classes are only present in world and shader
    // streams. Ordinary section caps and liquid visibility are independent.
    #[serde(skip)]
    cut_side: CutSide,
    #[serde(skip)]
    cut_group: CutGroup,
    #[serde(with = "liquid")]
    liquid: Option<Liquid>,
    cap: bool,
    #[serde(skip)]
    class: PartClass,
    min: [f32; 3],
    max: [f32; 3],
}

mod liquid {
    use super::*;

    pub(super) fn serialize<S: Serializer>(
        value: &Option<Liquid>,
        out: S,
    ) -> Result<S::Ok, S::Error> {
        value.map(|kind| kind == Liquid::Water).serialize(out)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        input: D,
    ) -> Result<Option<Liquid>, D::Error> {
        Ok(Option::<bool>::deserialize(input)?
            .map(|water| if water { Liquid::Water } else { Liquid::Lava }))
    }
}

// A remote derive applies to one record. Adapt slices without cloning any
// records or their backing buffers into an intermediate serializable vector.
macro_rules! records {
    ($module:ident, $ty:ty, $codec:literal) => {
        mod $module {
            use super::*;

            #[derive(Serialize)]
            struct Borrowed<'a>(#[serde(with = $codec)] &'a $ty);
            #[derive(Deserialize)]
            struct Owned(#[serde(with = $codec)] $ty);

            pub(super) fn serialize<S: Serializer>(
                items: &[$ty],
                out: S,
            ) -> Result<S::Ok, S::Error> {
                out.collect_seq(items.iter().map(Borrowed))
            }

            pub(super) fn deserialize<'de, D: Deserializer<'de>>(
                input: D,
            ) -> Result<Vec<$ty>, D::Error> {
                Ok(Vec::<Owned>::deserialize(input)?
                    .into_iter()
                    .map(|item| item.0)
                    .collect())
            }
        }
    };
}

records!(parts, MeshPart, "Part");
records!(caps, CapRange, "Cap");
records!(textures, Texture, "Image");
