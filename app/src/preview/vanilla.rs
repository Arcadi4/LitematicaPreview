use std::collections::HashMap;

use schematic_mesher::resource_pack::{
    AnimFrame, AnimationMeta, BlockModel, ModelVariant, MultipartCase,
};
use serde::{Deserialize, Serialize};

// The build owns the compressed blocks. The loader borrows them from the executable.
#[derive(Serialize, Deserialize)]
pub struct Namespace<Bytes> {
    pub name: String,
    pub definitions: Vec<Bytes>,
    pub textures: Vec<Texture<Bytes>>,
}

#[derive(Serialize, Deserialize)]
pub enum Definition {
    Model(BlockModel),
    Variants(HashMap<String, Vec<ModelVariant>>),
    Multipart(Vec<MultipartCase>),
}

#[derive(Serialize, Deserialize)]
pub struct Texture<Bytes> {
    pub path: String,
    pub width: u32,
    pub height: u32,
    pub is_animated: bool,
    pub frame_count: u32,
    pub animation: Option<Animation>,
    pub pixels: Bytes,
}

#[derive(Serialize, Deserialize, Debug, PartialEq)]
pub struct Animation {
    pub frametime: u32,
    pub interpolate: bool,
    pub frames: Option<Vec<(u32, Option<u32>)>>,
    pub frame_width: Option<u32>,
    pub frame_height: Option<u32>,
}

impl From<AnimationMeta> for Animation {
    fn from(meta: AnimationMeta) -> Self {
        Self {
            frametime: meta.frametime,
            interpolate: meta.interpolate,
            frames: meta
                .frames
                .map(|frames| frames.into_iter().map(|f| (f.index, f.time)).collect()),
            frame_width: meta.frame_width,
            frame_height: meta.frame_height,
        }
    }
}

impl From<Animation> for AnimationMeta {
    fn from(meta: Animation) -> Self {
        Self {
            frametime: meta.frametime,
            interpolate: meta.interpolate,
            frames: meta.frames.map(|frames| {
                frames
                    .into_iter()
                    .map(|(index, time)| AnimFrame { index, time })
                    .collect()
            }),
            frame_width: meta.frame_width,
            frame_height: meta.frame_height,
        }
    }
}
