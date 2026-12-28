use std::borrow::Cow;
use std::collections::HashMap;

use lz4_flex::block::{compress_prepend_size, decompress_into, uncompressed_size};
use rayon::prelude::*;
use schematic_mesher::resource_pack::{
    AnimFrame, AnimationMeta, BlockModel, BlockstateDefinition, ModelVariant, MultipartCase,
    ResourcePack, TextureData,
};
use serde::{Deserialize, Serialize};
use wincode::{SchemaRead, SchemaWrite, config::DefaultConfig, serialize_into};

type Error = Box<dyn std::error::Error + Send + Sync>;

const MAX_ARCHIVE: usize = 256 << 20;
const MAX_EXPANDED: usize = 512 << 20;
const MAX_TEXTURE: usize = 128 << 20;
const MAX_JSON: usize = 4 << 20;
const MAX_PATH: usize = 4096;
const MAX_NAMESPACES: usize = 4096;
const MAX_ENTRIES: usize = 262_144;
const MAX_FRAMES: usize = 65_536;
const CHUNK: usize = 64;

#[derive(Serialize, Deserialize)]
enum Definition<'a> {
    Model(Cow<'a, BlockModel>),
    Variants(Cow<'a, HashMap<String, Vec<ModelVariant>>>),
    Multipart(Cow<'a, [MultipartCase]>),
}

#[derive(SchemaWrite, SchemaRead)]
struct Texture<'a, Frames> {
    path: &'a str,
    width: u32,
    height: u32,
    is_animated: bool,
    frame_count: u32,
    animation: Option<Animation<Frames>>,
}

#[derive(SchemaWrite, SchemaRead, Debug, PartialEq)]
pub(super) struct Animation<Frames = Vec<(u32, Option<u32>)>> {
    frametime: u32,
    interpolate: bool,
    frame_width: Option<u32>,
    frame_height: Option<u32>,
    frames: Option<Frames>,
}

impl From<&AnimationMeta> for Animation {
    fn from(meta: &AnimationMeta) -> Self {
        Self {
            frametime: meta.frametime,
            interpolate: meta.interpolate,
            frame_width: meta.frame_width,
            frame_height: meta.frame_height,
            frames: meta
                .frames
                .as_ref()
                .map(|frames| frames.iter().map(|f| (f.index, f.time)).collect()),
        }
    }
}

struct Budget {
    expanded: usize,
    json: usize,
    entries: usize,
    frames: usize,
}

impl Budget {
    fn new() -> Self {
        Self {
            expanded: MAX_EXPANDED,
            json: 64 << 20,
            entries: MAX_ENTRIES,
            frames: 1 << 20,
        }
    }

    fn entries(&mut self, count: usize) -> Result<(), Error> {
        self.entries = self
            .entries
            .checked_sub(count)
            .ok_or("too many pack entries")?;
        Ok(())
    }

    fn block(&mut self, size: usize, limit: usize) -> Result<(), Error> {
        if size == 0 || size > limit {
            return Err("invalid pack block size".into());
        }
        // JSON can expand further into many small allocations in the model maps.
        if limit == MAX_JSON {
            self.json = self
                .json
                .checked_sub(size)
                .ok_or("pack definitions too large")?;
        }
        self.expanded = self.expanded.checked_sub(size).ok_or("pack too large")?;
        Ok(())
    }

    fn frames(&mut self, count: usize) -> Result<(), Error> {
        if count > MAX_FRAMES {
            return Err("animation too long".into());
        }
        self.frames = self
            .frames
            .checked_sub(count)
            .ok_or("too many animation frames")?;
        Ok(())
    }
}

fn check_texture(
    width: u32,
    height: u32,
    animated: bool,
    count: u32,
    animation: Option<&AnimationMeta>,
    bytes: usize,
) -> Result<(), Error> {
    if bytes == 0
        || width.checked_mul(height).and_then(|n| n.checked_mul(4)) != Some(bytes.try_into()?)
        || count == 0
        || count > height
        || animated != (count > 1)
    {
        return Err("invalid texture dimensions or frame count".into());
    }
    if let Some(meta) = animation {
        let w = meta.frame_width.unwrap_or(width);
        let h = meta.frame_height.unwrap_or(w);
        if w == 0
            || h == 0
            || w > width
            || h > height
            || count != height / h
            || meta.frametime == 0
            || meta
                .frames
                .iter()
                .flatten()
                .any(|frame| frame.index >= (width / w) * (height / h) || frame.time == Some(0))
        {
            return Err("invalid texture animation".into());
        }
    }
    Ok(())
}

fn read_record<'a, T: SchemaRead<'a, DefaultConfig, Dst = T>>(
    input: &mut &'a [u8],
) -> Result<T, Error> {
    Ok(T::get(input)?)
}

fn write_block(out: &mut Vec<u8>, data: &[u8]) -> Result<(), Error> {
    let compressed = compress_prepend_size(data);
    serialize_into(&mut *out, &compressed.len())?;
    if out.len() + compressed.len() > MAX_ARCHIVE {
        return Err("pack archive too large".into());
    }
    out.extend_from_slice(&compressed);
    Ok(())
}

pub fn encode(pack: &ResourcePack) -> Result<Vec<u8>, Error> {
    let mut budget = Budget::new();
    budget.entries(pack.model_count())?;
    budget.entries(pack.blockstate_count())?;
    budget.entries(pack.texture_count())?;
    let names = pack.namespaces();
    if names.len() > MAX_NAMESPACES {
        return Err("too many namespaces".into());
    }
    let mut out = Vec::new();
    serialize_into(&mut out, &names.len())?;
    let mut json = Vec::new();
    for name in names {
        let models = pack.models.get(name).into_iter().flatten();
        let states = pack.blockstates.get(name).into_iter().flatten();
        let textures = pack.textures.get(name).into_iter().flatten();
        let mut entries: Vec<_> = models
            .map(|(path, model)| (path, Definition::Model(Cow::Borrowed(model))))
            .chain(states.map(|(path, state)| {
                let definition = match state {
                    BlockstateDefinition::Variants(v) => Definition::Variants(Cow::Borrowed(v)),
                    BlockstateDefinition::Multipart(c) => Definition::Multipart(Cow::Borrowed(c)),
                };
                (path, definition)
            }))
            .collect();
        let mut textures: Vec<_> = textures.collect();
        if name.len() > MAX_PATH {
            return Err("namespace too long".into());
        }
        serialize_into(&mut out, &(name, entries.len(), textures.len()))?;
        entries.sort_by_key(|(path, _)| *path);
        for chunk in entries.chunks(CHUNK) {
            // Bound the intermediate JSON before canonicalizing nested hash maps.
            json.resize(MAX_JSON, 0);
            let mut writer = &mut json[..];
            serde_json::to_writer(&mut writer, chunk)?;
            let len = MAX_JSON - writer.len();
            let mut value: serde_json::Value = serde_json::from_slice(&json[..len])?;
            value.sort_all_objects();
            let mut writer = &mut json[..];
            serde_json::to_writer(&mut writer, &value)?;
            let len = MAX_JSON - writer.len();
            budget.block(len, MAX_JSON)?;
            write_block(&mut out, &json[..len])?;
        }
        textures.sort_unstable_by_key(|(path, _)| *path);
        for (path, data) in textures {
            budget.block(data.pixels.len(), MAX_TEXTURE)?;
            if path.len() > MAX_PATH {
                return Err("texture path too long".into());
            }
            if let Some(frames) = data.animation.as_ref().and_then(|a| a.frames.as_ref()) {
                budget.frames(frames.len())?;
            }
            check_texture(
                data.width,
                data.height,
                data.is_animated,
                data.frame_count,
                data.animation.as_ref(),
                data.pixels.len(),
            )?;
            let texture = Texture {
                path,
                width: data.width,
                height: data.height,
                is_animated: data.is_animated,
                frame_count: data.frame_count,
                animation: data.animation.as_ref().map(Animation::from),
            };
            serialize_into(&mut out, &texture)?;
            write_block(&mut out, &data.pixels)?;
        }
        if out.len() > MAX_ARCHIVE {
            return Err("pack archive too large".into());
        }
    }
    Ok(out)
}

struct Block<'a> {
    size: usize,
    compressed: &'a [u8],
}

impl<'a> Block<'a> {
    fn read(bytes: &'a [u8], budget: &mut Budget, limit: usize) -> Result<Self, Error> {
        let (size, compressed) = uncompressed_size(bytes)?;
        budget.block(size, limit)?;
        Ok(Self { size, compressed })
    }

    fn expand(self) -> Result<Vec<u8>, Error> {
        let mut data = vec![0; self.size];
        if decompress_into(self.compressed, &mut data)? != self.size {
            return Err("pack block length mismatch".into());
        }
        Ok(data)
    }
}

struct Namespace<'a> {
    name: &'a str,
    definitions: Vec<(usize, Block<'a>)>,
    textures: Vec<(&'a str, TextureData, Block<'a>)>,
}

// Read sequence lengths before reserving memory so the archive budget applies first.
fn index(bytes: &[u8]) -> Result<Vec<Namespace<'_>>, Error> {
    if bytes.len() > MAX_ARCHIVE {
        return Err("pack archive too large".into());
    }
    let mut budget = Budget::new();
    let mut input = bytes;
    let count: usize = read_record(&mut input)?;
    if count > MAX_NAMESPACES {
        return Err("too many namespaces".into());
    }
    let mut namespaces = Vec::with_capacity(count);
    for _ in 0..count {
        let (name, entries, textures): (&str, usize, usize) = read_record(&mut input)?;
        if name.len() > MAX_PATH {
            return Err("namespace too long".into());
        }
        budget.entries(entries)?;
        budget.entries(textures)?;
        let mut namespace = Namespace {
            name,
            definitions: Vec::with_capacity(entries.div_ceil(CHUNK)),
            textures: Vec::with_capacity(textures.min(4096)),
        };
        for start in (0..entries).step_by(CHUNK) {
            let block = Block::read(read_record(&mut input)?, &mut budget, MAX_JSON)?;
            namespace
                .definitions
                .push(((entries - start).min(CHUNK), block));
        }
        for _ in 0..textures {
            let texture: Texture<usize> = read_record(&mut input)?;
            if texture.path.len() > 4096 {
                return Err("texture path too long".into());
            }
            let animation = if let Some(meta) = texture.animation {
                let frames = if let Some(n) = meta.frames {
                    budget.frames(n)?;
                    let mut frames = Vec::with_capacity(n);
                    for _ in 0..n {
                        let (index, time) = read_record(&mut input)?;
                        frames.push(AnimFrame { index, time });
                    }
                    Some(frames)
                } else {
                    None
                };
                Some(AnimationMeta {
                    frametime: meta.frametime,
                    interpolate: meta.interpolate,
                    frame_width: meta.frame_width,
                    frame_height: meta.frame_height,
                    frames,
                })
            } else {
                None
            };
            let block = Block::read(read_record(&mut input)?, &mut budget, MAX_TEXTURE)?;
            check_texture(
                texture.width,
                texture.height,
                texture.is_animated,
                texture.frame_count,
                animation.as_ref(),
                block.size,
            )?;
            let data = TextureData {
                width: texture.width,
                height: texture.height,
                is_animated: texture.is_animated,
                frame_count: texture.frame_count,
                animation,
                pixels: Vec::new(),
            };
            namespace.textures.push((texture.path, data, block));
        }
        namespaces.push(namespace);
    }
    if !input.is_empty() {
        return Err("trailing pack data".into());
    }
    Ok(namespaces)
}

pub fn decode(bytes: &[u8]) -> Result<ResourcePack, Error> {
    let mut pack = ResourcePack::new();
    for namespace in index(bytes)? {
        let (definitions, textures) = rayon::join(
            || {
                namespace
                    .definitions
                    .into_par_iter()
                    .map(|(count, block)| {
                        let entries: Vec<(String, Definition)> =
                            serde_json::from_slice(&block.expand()?)?;
                        if entries.len() != count {
                            return Err("wrong number of pack definitions".into());
                        }
                        Ok(entries)
                    })
                    .collect::<Result<Vec<_>, Error>>()
            },
            || {
                namespace
                    .textures
                    .into_par_iter()
                    .map(|(path, mut data, block)| {
                        data.pixels = block.expand()?;
                        Ok((path.to_owned(), data))
                    })
                    .collect::<Result<HashMap<_, _>, Error>>()
            },
        );
        let mut models = HashMap::new();
        let mut states = HashMap::new();
        for (path, definition) in definitions?.into_iter().flatten() {
            match definition {
                Definition::Model(model) => {
                    models.insert(path, model.into_owned());
                }
                Definition::Variants(v) => {
                    states.insert(path, BlockstateDefinition::Variants(v.into_owned()));
                }
                Definition::Multipart(c) => {
                    states.insert(path, BlockstateDefinition::Multipart(c.into_owned()));
                }
            }
        }
        if !models.is_empty() {
            pack.models.insert(namespace.name.to_owned(), models);
        }
        if !states.is_empty() {
            pack.blockstates.insert(namespace.name.to_owned(), states);
        }
        let textures = textures?;
        if !textures.is_empty() {
            pack.textures.insert(namespace.name.to_owned(), textures);
        }
    }
    Ok(pack)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_models_and_animation_keep_their_values() {
        let mut pack = ResourcePack::new();
        let model = serde_json::from_str(
            r##"{
            "parent": "example:block/parent",
            "textures": {"bottom": "#side", "side": "example:block/side"},
            "display": {"fixed": {"rotation": [0, 0.1234567890123456, 0]}},
            "ambientocclusion": false,
            "elements": [{
                "from": [0, 1.2345678, 0], "to": [16, 16, 16],
                "rotation": {"origin": [8, 8, 8], "x": 15, "y": -22.5, "rescale": true},
                "shade": false,
                "faces": {"up": {"texture": "#side", "tintindex": 2, "uv": [1,2,3,4]}}
            }]
        }"##,
        )
        .unwrap();
        pack.add_model("example", "block/custom", model);
        let mut texture = TextureData::new(1, 2, vec![1, 2, 3, 4, 5, 6, 7, 8]);
        texture.apply_mcmeta(AnimationMeta {
            frametime: 2,
            interpolate: true,
            frame_width: Some(1),
            frame_height: Some(1),
            frames: Some(vec![
                AnimFrame {
                    index: 1,
                    time: Some(3),
                },
                AnimFrame {
                    index: 0,
                    time: None,
                },
            ]),
        });
        pack.add_texture("example", "block/side", texture);
        let archive = encode(&pack).unwrap();
        let loaded = decode(&archive).unwrap();
        assert_eq!(
            serde_json::to_value(loaded.get_model("example:block/custom").unwrap()).unwrap(),
            serde_json::to_value(pack.get_model("example:block/custom").unwrap()).unwrap(),
        );
        let texture = loaded.get_texture("example:block/side").unwrap();
        assert_eq!(texture.first_frame().pixels, [5, 6, 7, 8]);
        assert_eq!(encode(&loaded).unwrap(), archive);
    }

    #[test]
    fn rejects_invalid_lengths_before_expanding_blocks() {
        assert!(decode(&u64::MAX.to_le_bytes()).is_err());
        let header = (1usize, "example", 0usize, 1usize);
        let mut bytes = Vec::new();
        serialize_into(&mut bytes, &header).unwrap();
        let texture = Texture {
            path: "block/side",
            width: 1,
            height: 1,
            is_animated: false,
            frame_count: 1,
            animation: None::<Animation<usize>>,
        };
        serialize_into(&mut bytes, &texture).unwrap();
        let start = bytes.len();
        bytes.extend_from_slice(&u64::MAX.to_le_bytes());
        assert!(decode(&bytes).is_err());
        bytes.truncate(start);
        write_block(&mut bytes, &[0; 4]).unwrap();
        assert!(decode(&bytes[..bytes.len() - 1]).is_err());
        bytes[start + 8..start + 12].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(decode(&bytes).is_err());
        bytes.truncate(start);
        write_block(&mut bytes, &[0; 3]).unwrap();
        assert!(decode(&bytes).is_err());
    }

    #[test]
    fn refuses_oversized_frame_lists_and_inconsistent_pixel_data() {
        let texture = Texture {
            path: "block/side",
            width: 1,
            height: 1,
            is_animated: false,
            frame_count: 1,
            animation: Some(Animation {
                frametime: 1,
                interpolate: false,
                frame_width: None,
                frame_height: None,
                frames: Some(usize::MAX),
            }),
        };
        let mut bytes = Vec::new();
        serialize_into(&mut bytes, &(1usize, "example", 0usize, 1usize, texture)).unwrap();
        assert!(decode(&bytes).is_err());
        let mut pack = ResourcePack::new();
        pack.add_texture(
            "example",
            "block/side",
            TextureData::new(u32::MAX, 4, vec![0; 4]),
        );
        assert!(encode(&pack).is_err());
    }

    #[test]
    fn expansion_budget_is_shared_across_namespaces() {
        let mut bytes = Vec::new();
        serialize_into(&mut bytes, &5usize).unwrap();
        for name in ["a", "b", "c", "d", "e"] {
            let texture = Texture {
                path: "block/large",
                width: 8192,
                height: 4096,
                is_animated: false,
                frame_count: 1,
                animation: None::<Animation<usize>>,
            };
            serialize_into(&mut bytes, &(name, 0usize, 1usize, texture)).unwrap();
            serialize_into(&mut bytes, &(4usize, 128u32 << 20)).unwrap();
        }
        // Only inspect the declared sizes, without allocating any pixel buffers.
        assert!(index(&bytes).is_err());
    }
}
