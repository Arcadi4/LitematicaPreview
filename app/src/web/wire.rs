//! Private protocol between two instances of the same WASM module. Records
//! go through bincode. RGBA and packed vertex/index data travel as raw bytes
//! in the same transferable buffer.

use std::sync::Arc;

use bincode::Options;
use js_sys::{Object, Reflect, Uint8Array};
use litematica_preview_core::{
    CapRange, CutGroup, CutSide, Liquid, MaterialMaps, MeshBatch, MeshPart, PartClass, PreviewInfo,
    ShadedCaps, Texture,
};
use litematica_viewer::Details;
use nucleation::meshing::ResourcePackSource;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use wasm_bindgen::JsValue;

use crate::formats::decode_limits;
use crate::ui::material_assets::THUMBNAIL_BYTES;

#[derive(Serialize, Deserialize)]
pub(super) struct Shader<I> {
    pub blocks: I,
    pub entities: I,
    pub resources: Vec<String>,
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Event {
    Bounds {
        min: [f32; 3],
        max: [f32; 3],
    },
    Resources(Resources),
    Batch(#[serde(with = "Batch")] MeshBatch),
    Materials(#[serde(with = "maps")] Box<MaterialMaps>),
    Done {
        #[serde(with = "Info")]
        info: PreviewInfo,
        // Cached remeshes and world windows only replace mesh statistics.
        details: Option<Box<Details>>,
        geometry_bytes: u64,
        min_layer: i32,
        max_layer: i32,
    },
    Release(Vec<(i32, i32, i32)>),
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Resources(Vec<Resource>);

#[derive(Serialize, Deserialize)]
struct Resource {
    path: String,
    width: u32,
    height: u32,
    #[serde(skip)]
    pixels: Vec<u8>,
}

impl Resources {
    pub(crate) fn into_pack(self) -> Result<Arc<ResourcePackSource>, String> {
        let mut pack = ResourcePackSource::from_resource_pack(Default::default());
        for file in self.0 {
            pack.add_texture(&file.path, file.width, file.height, file.pixels)
                .map_err(|error| error.to_string())?;
        }
        Ok(Arc::new(pack))
    }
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
    rows: &[(String, u64)],
    thumbnail: impl Fn(&str) -> Option<Vec<u8>>,
) -> Result<Uint8Array, String> {
    if rows.len() > decode_limits().max_palette_entries {
        return Err(t!("web_io.wire.materials_too_large").into());
    }
    let mut bytes = Vec::new();
    let codec = bincode::DefaultOptions::new();
    codec
        .serialize_into(&mut bytes, &rows.len())
        .map_err(|error| error.to_string())?;
    for (id, count) in rows {
        let icon = thumbnail(id);
        codec
            .serialize_into(&mut bytes, &(id, count, icon.is_some()))
            .map_err(|error| error.to_string())?;
        if let Some(icon) = icon {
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

pub(super) fn encode_resources(
    pack: &ResourcePackSource,
    paths: Vec<String>,
    max_side: u32,
    budget: usize,
) -> Result<Uint8Array, String> {
    let mut files = Vec::new();
    let mut pixels = Vec::new();
    for path in paths {
        if let Some(texture) = pack.pack().get_texture(&path) {
            if texture.width.max(texture.height) > max_side {
                return Err(t!("web_worker.pack.gpu_limit", limit = max_side));
            }
            files.push(Resource {
                path,
                width: texture.width,
                height: texture.height,
                pixels: Vec::new(),
            });
            pixels.push(texture.pixels.as_slice());
        }
    }
    encode_payload(
        &Event::Resources(Resources(files)),
        pixels.iter().copied(),
        budget,
    )?
    .ok_or_else(|| t!("web_io.wire.mesh_too_large").to_owned())
}

/// A world can stop at the last complete column when the next one does not fit.
pub(super) fn encode(event: &Event, budget: usize) -> Result<Option<Uint8Array>, String> {
    fn pixels(texture: &Texture) -> &[u8] {
        &texture.pixels
    }
    match event {
        Event::Batch(batch) => encode_payload(
            event,
            batch
                .textures
                .iter()
                .map(pixels)
                .chain([batch.geometry.as_slice()]),
            budget,
        ),
        Event::Materials(maps) => encode_payload(
            event,
            maps.normal.iter().chain(&maps.specular).map(pixels),
            budget,
        ),
        _ => encode_payload(event, std::iter::empty(), budget),
    }
}

/// [header end: u32 LE][metadata][RGBA planes in texture order][geometry]
fn encode_payload<'a>(
    event: &Event,
    payload: impl Iterator<Item = &'a [u8]> + Clone,
    budget: usize,
) -> Result<Option<Uint8Array>, String> {
    let mut header = vec![0; 4];
    bincode::DefaultOptions::new()
        .serialize_into(&mut header, event)
        .map_err(|error| error.to_string())?;
    let end = header.len() as u32;
    header[..4].copy_from_slice(&end.to_le_bytes());
    let size = payload
        .clone()
        .fold(header.len(), |size, data| size.saturating_add(data.len()));
    if size > budget {
        return Ok(None);
    }
    let bytes = Uint8Array::new_with_length(size as u32);
    bytes.subarray(0, end).copy_from(&header);
    let mut offset = end;
    for data in payload {
        let next = offset + data.len() as u32;
        bytes.subarray(offset, next).copy_from(data);
        offset = next;
    }
    Ok(Some(bytes))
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
    let mut pixels = |width: u32, height: u32| {
        let length = width
            .checked_mul(height)
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or_else(invalid)?;
        Ok::<_, String>(take(length)?.to_vec())
    };
    match &mut event {
        Event::Batch(batch) => {
            for texture in &mut batch.textures {
                texture.pixels = pixels(texture.width, texture.height)?;
            }
            batch.geometry = bytes.subarray(offset, bytes.length()).to_vec();
        }
        Event::Materials(maps) => {
            for texture in maps.normal.iter_mut().chain(&mut maps.specular) {
                texture.pixels = pixels(texture.width, texture.height)?;
            }
        }
        Event::Resources(files) => {
            for file in &mut files.0 {
                file.pixels = pixels(file.width, file.height)?;
            }
        }
        _ => {}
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

mod maps {
    use super::*;

    #[derive(Serialize)]
    struct Borrowed<'a>(#[serde(with = "Image")] &'a Texture);
    #[derive(Deserialize)]
    struct Owned(#[serde(with = "Image")] Texture);

    pub(super) fn serialize<S: Serializer>(maps: &MaterialMaps, out: S) -> Result<S::Ok, S::Error> {
        (
            maps.normal.as_ref().map(Borrowed),
            maps.specular.as_ref().map(Borrowed),
        )
            .serialize(out)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        input: D,
    ) -> Result<Box<MaterialMaps>, D::Error> {
        let (normal, specular) = <(Option<Owned>, Option<Owned>)>::deserialize(input)?;
        Ok(Box::new(MaterialMaps {
            normal: normal.map(|image| image.0),
            specular: specular.map(|image| image.0),
        }))
    }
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
    #[serde(with = "Side")]
    cut_side: CutSide,
    #[serde(with = "Group")]
    cut_group: CutGroup,
    #[serde(with = "liquid")]
    liquid: Option<Liquid>,
    cap: bool,
    #[serde(with = "Class")]
    class: PartClass,
    min: [f32; 3],
    max: [f32; 3],
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "CutSide")]
enum Side {
    None,
    NegX,
    PosX,
    NegZ,
    PosZ,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "CutGroup")]
enum Group {
    None,
    Water,
    Glass,
    StainedGlass,
    TintedGlass,
    Ice,
    PackedIce,
    BlueIce,
    FrostedIce,
    SlimeBlock,
    HoneyBlock,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "PartClass")]
enum Class {
    Terrain,
    BlockEntity,
    Entity,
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
