use std::sync::{Arc, LazyLock};

use rune::{Image, ImageCache};
use schematic_mesher::mesher::tint::TintProvider;
use schematic_mesher::resolver::{ModelResolver, StateResolver};
use schematic_mesher::resource_pack::{BlockModel, ModelElement, ResourcePack, TextureData};
use schematic_mesher::{Direction, InputBlock};

#[cfg(not(target_arch = "wasm32"))]
use crate::desktop::preview::vanilla_pack;

pub(crate) fn display_name(id: &str) -> String {
    static NAMES: LazyLock<Vec<(&str, &str)>> = LazyLock::new(|| {
        wincode::deserialize(include_bytes!(concat!(env!("OUT_DIR"), "/block_names.bin")))
            .expect("decode bundled block names")
    });
    let (namespace, path) = id.split_once(':').unwrap_or(("minecraft", id));
    if namespace == "minecraft"
        && let Ok(index) = NAMES.binary_search_by_key(&path, |&(key, _)| key)
    {
        return NAMES[index].1.to_owned();
    }

    let mut name = String::with_capacity(path.len());
    for word in path.split(['_', '-', '/', '.']) {
        let mut chars = word.chars();
        if let Some(first) = chars.next() {
            if !name.is_empty() {
                name.push(' ');
            }
            name.extend(first.to_uppercase());
            name.push_str(chars.as_str());
        }
    }
    if name.is_empty() { id.to_owned() } else { name }
}

const SIZE: usize = 20;
type Icon = [u8; SIZE * SIZE * 4];
#[cfg(target_arch = "wasm32")]
pub(crate) const THUMBNAIL_BYTES: usize = size_of::<Icon>();

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn thumbnail(id: &str) -> Option<Image> {
    let path = id.strip_prefix("minecraft:")?;
    let source = vanilla_pack().ok()?;
    let mut pixels = [0; SIZE * SIZE * 4];
    render_thumbnail(source.pack(), id, path, &mut pixels)?;
    Some(thumbnail_image(&pixels))
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn thumbnail_pixels(pack: &ResourcePack, id: &str) -> Option<Vec<u8>> {
    let path = id.strip_prefix("minecraft:")?;
    let mut pixels = Box::new([0; THUMBNAIL_BYTES]);
    render_thumbnail(pack, id, path, &mut pixels)?;
    let pixels: Box<[u8]> = pixels;
    Some(pixels.into_vec())
}

pub(crate) fn thumbnail_image(pixels: &[u8]) -> Image {
    static IMAGES: LazyLock<ImageCache> = LazyLock::new(|| ImageCache::new(Arc::new(|| ())));
    IMAGES.rgba(SIZE as u32, SIZE as u32, pixels)
}

fn render_thumbnail(pack: &ResourcePack, id: &str, path: &str, pixels: &mut Icon) -> Option<()> {
    static TINTS: LazyLock<TintProvider> = LazyLock::new(TintProvider::new);

    pack.get_blockstate(id)?;
    if let Some(item) = pack.get_texture(&format!("item/{path}")) {
        sprite(pixels, item, [1.0; 4]);
    } else {
        let block = InputBlock::new(id);
        let tint = TINTS.get_tint(&block, 0);
        let model = model(pack, &block);
        if !model
            .as_ref()
            .is_some_and(|m| project(pixels, pack, m, tint))
        {
            let texture = pack
                .get_texture(&format!("block/{path}"))
                .or_else(|| pack.get_texture(model.as_ref()?.resolve_texture("#particle")?))?;
            sprite(pixels, texture, tint);
        }
    }
    Some(())
}

fn model(pack: &ResourcePack, block: &InputBlock) -> Option<BlockModel> {
    let resolver = ModelResolver::new(pack);
    let path = block.block_id();
    let mut model = resolver
        .resolve(&format!("block/{path}"))
        .or_else(|_| resolver.resolve(&format!("block/{path}_inventory")))
        .ok()
        .or_else(|| {
            let variants = StateResolver::new(pack).resolve(block).ok()?;
            resolver.resolve(&variants.first()?.model).ok()
        })?;
    model.textures = resolver.resolve_textures(&model);
    Some(model)
}

fn sample(texture: &TextureData, u: f32, v: f32, tint: [f32; 4]) -> [u8; 4] {
    let texel = |p: f32, size: u32| ((p * size as f32) as u32).min(size - 1);
    let x = texel(u, texture.width);
    let y = texel(v, texture.height / texture.frame_count);
    let mut color = texture.get_pixel(x, y);
    for i in 0..3 {
        color[i] = (color[i] as f32 * tint[i]) as u8;
    }
    color
}

fn sprite(pixels: &mut Icon, texture: &TextureData, tint: [f32; 4]) {
    for (i, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let u = ((i % SIZE) as f32 + 0.5) / SIZE as f32;
        let v = ((i / SIZE) as f32 + 0.5) / SIZE as f32;
        pixel.copy_from_slice(&sample(texture, u, v, tint));
    }
}

fn project(pixels: &mut Icon, pack: &ResourcePack, model: &BlockModel, tint: [f32; 4]) -> bool {
    use Direction::{North, Up, West};

    let mut depth = [f32::INFINITY; SIZE * SIZE];
    let mut drawn = false;
    for element in &model.elements {
        if element.rotation.is_some() {
            continue;
        }
        for (direction, shade) in [(Up, 1.0), (North, 0.85), (West, 0.68)] {
            let Some(face) = element.faces.get(&direction) else {
                continue;
            };
            let Some(texture) = model
                .resolve_texture(&face.texture)
                .and_then(|path| pack.get_texture(path))
            else {
                continue;
            };
            let [u0, v0, u1, v1] = face.normalized_uv_auto(direction, &element.from, &element.to);
            let light = if face.has_tint() { tint } else { [1.0; 4] }.map(|c| c * shade);
            for (i, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let Some((x, u, v)) = hit(element, direction, i) else {
                    continue;
                };
                if x > depth[i] {
                    continue;
                }
                let (u, v) = match face.rotation {
                    90 => (v, 1.0 - u),
                    180 => (1.0 - u, 1.0 - v),
                    270 => (1.0 - v, u),
                    _ => (u, v),
                };
                let color = sample(texture, u0 + (u1 - u0) * u, v0 + (v1 - v0) * v, light);
                if color[3] != 0 {
                    pixel.copy_from_slice(&color);
                    depth[i] = x;
                    drawn = true;
                }
            }
        }
    }
    drawn
}

fn hit(element: &ModelElement, face: Direction, pixel: usize) -> Option<(f32, f32, f32)> {
    let [x0, y0, z0] = element.from;
    let [x1, y1, z1] = element.to;
    let scale = 32.0 / SIZE as f32;
    let dx = ((pixel % SIZE) as f32 + 0.5) * scale - 16.0;
    let h = 32.0 - ((pixel / SIZE) as f32 + 0.5) * scale - dx * 0.5;
    // The isometric ray is [x, h - x, x + dx], with smaller x nearer the viewer.
    let (x, u, v) = match face {
        Direction::Up => {
            let x = h - y1;
            (x, (x - x0) / (x1 - x0), (x + dx - z0) / (z1 - z0))
        }
        Direction::North => {
            let x = z0 - dx;
            (x, (x1 - x) / (x1 - x0), (y1 - h + x) / (y1 - y0))
        }
        Direction::West => (x0, (x0 + dx - z0) / (z1 - z0), (y1 - h + x0) / (y1 - y0)),
        _ => return None,
    };
    ((0.0..1.0).contains(&u) && (0.0..1.0).contains(&v)).then_some((x, u, v))
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn names_use_vanilla_spelling_only_for_vanilla_blocks() {
        assert_eq!(display_name("minecraft:jack_o_lantern"), "Jack o'Lantern");
        assert_eq!(display_name("mod:jack_o_lantern"), "Jack O Lantern");
        assert_eq!(display_name("mod:wood/frosted_pine"), "Wood Frosted Pine");
        assert!(thumbnail("mod:stone").is_none());
        assert!(thumbnail("minecraft:unlisted_block").is_none());
    }

    #[test]
    fn projected_models_use_inherited_faces_and_leave_cutouts_clear() {
        let source = vanilla_pack().unwrap();
        let texture = |path| source.pack().get_texture(path).unwrap().get_pixel(10, 10);
        for (id, top) in [
            ("minecraft:oak_stairs", "block/oak_planks"),
            ("minecraft:oak_log", "block/oak_log_top"),
        ] {
            let image = thumbnail(id).unwrap();
            image
                .with_mip(0, |width, height, rgba| {
                    assert_eq!((width, height), (20, 20));
                    let pixel = |x: usize, y: usize| {
                        let start = (y * SIZE + x) * 4;
                        &rgba[start..start + 4]
                    };
                    assert_eq!(pixel(10, 3), texture(top));
                    assert_eq!(pixel(0, 0)[3], 0);
                    assert_eq!(pixel(16, 6)[3] == 0, id.ends_with("stairs"));
                })
                .unwrap();
        }
    }
}
