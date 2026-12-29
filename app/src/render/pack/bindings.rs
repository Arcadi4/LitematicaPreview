//! What the modules of a pack bind, and the textures that the game itself would bind to them.

use std::sync::Arc;

use litematica_shaderpack::pack::{Pack, SceneSlot, sampler_name};
use litematica_shaderpack::textures::{PackTexture, TextureOrigin};
use litematica_shaderpack::types::{Access, Dimension, Format, Layout, Sampling, TextureSlot};
use nucleation::meshing::ResourcePackSource;
use rune::wgpu;

use super::targets::{self, Buffers, Resource, Side, Targets, Usage, gpu_format, resolve};
#[cfg(not(target_arch = "wasm32"))]
use crate::preview::vanilla_pack;
use crate::render::math::Vec3;
#[cfg(target_arch = "wasm32")]
use crate::render::upload::OwnedView;

/// The format of the game's textures. Packs decode sRGB themselves.
const GAME_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
/// Texels along each side of the light map.
pub(super) const LIGHTMAP_SIDE: u32 = 16;
const LIGHTMAP_BYTES: usize = (LIGHTMAP_SIDE * LIGHTMAP_SIDE * 4) as usize;
/// Texels along each side of a [`disc`].
const DISC_SIDE: u32 = 32;

/// Bytes of the `HostFrame` block.
pub(super) const HOST_FRAME_BYTES: u64 = 32;
/// Bytes of the `HostDraw` block.
pub(super) const HOST_DRAW_BYTES: usize = 80;

/// The `HostDraw` block of a translated scene program.
pub(super) struct HostDraw {
    /// Relative to the render origin.
    pub origin: Vec3,
    /// Blocks the geometry is displaced downward.
    pub drop: f32,
    pub extent: Vec3,
    pub opacity: f32,
    pub is_liquid: bool,
    /// An `MC_RENDER_STAGE_*` value.
    pub stage: i32,
    /// Size of the bound texture.
    pub atlas: [u32; 2],
    /// Core y of `origin`, for layer cuts. `None` exempts the draw from them.
    pub height: Option<f32>,
}

impl HostDraw {
    pub(super) fn bytes(&self) -> [u8; HOST_DRAW_BYTES] {
        let ([x, y, z], [width, height, depth]) = (self.origin, self.extent);
        let is_exempt = f32::from(u8::from(self.height.is_none()));
        let floats = [
            (0, [x, y, z, self.drop]),
            (4, [width, height, depth, 1.0 - self.opacity]),
            (16, [self.height.unwrap_or(0.0), is_exempt, 0.0, 0.0]),
        ];
        let liquid = if self.is_liquid { 1 } else { -1 };
        let [columns, rows] = self.atlas.map(u32::cast_signed);

        let mut bytes = [0; HOST_DRAW_BYTES];
        let words = bytes.as_chunks_mut::<4>().0;
        for (first, values) in floats {
            for (word, value) in words[first..].iter_mut().zip(values) {
                *word = value.to_le_bytes();
            }
        }
        for (word, value) in words[8..]
            .iter_mut()
            .zip([liquid, self.stage, columns, rows])
        {
            *word = value.to_le_bytes();
        }
        bytes
    }
}

/// What a sampler reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Source {
    /// A buffer or map of [`Targets`].
    Buffer(Resource),
    /// A custom image of [`Targets`], by the name of its sampler.
    Image,
    /// The entry of [`Pack::textures`] at this position.
    Custom(usize),
    /// The texture of the geometry being drawn, or the block atlas in full-screen programs.
    Draw,
    Atlas,
    Lightmap,
    Normals,
    Specular,
    /// Zeros, for a sampler without a texture that its declaration can read.
    Blank,
}

impl Source {
    /// The pack's own textures win over its images, and those over the tables of shaders.txt.
    /// See [`resolve`] for `water_shadow`.
    pub(super) fn of(
        pack: &Pack,
        program: &str,
        slot: &TextureSlot,
        water_shadow: bool,
        written: Buffers,
    ) -> Self {
        let resource = resolve(sampler_name(program, &slot.name), water_shadow);
        let replaced = slot.dimension == Dimension::D2
            && matches!(resource, Some(Resource::Target(target)) if written.contains(target));
        if !replaced && let Some(origin) = pack.texture(program, slot) {
            return match **origin {
                TextureOrigin::Pixels(_) | TextureOrigin::Resource { .. } => {
                    let mut textures = pack.textures.iter();
                    let index = textures.position(|bound| Arc::ptr_eq(&bound.texture, origin));
                    Self::Custom(index.expect("Pack::texture searches this list"))
                }
                TextureOrigin::Lightmap => Self::Lightmap,
                TextureOrigin::BlockAtlas => Self::Atlas,
                TextureOrigin::BlockNormals => Self::Normals,
                TextureOrigin::BlockSpecular => Self::Specular,
            };
        }
        if pack.images.iter().any(|image| image.sampler == slot.name) {
            return Self::Image;
        }
        match resource {
            Some(Resource::Atlas) => Self::Draw,
            Some(Resource::Lightmap) => Self::Lightmap,
            Some(Resource::Normals) => Self::Normals,
            Some(Resource::Specular) => Self::Specular,
            Some(Resource::Noise) | None => Self::Blank,
            Some(buffer) => Self::Buffer(buffer),
        }
    }
}

/// The bind group layouts of a module set and what its samplers read, in slot order.
pub(super) struct Bindings {
    pub sources: Vec<Source>,
    /// Group 0.
    pub frame: wgpu::BindGroupLayout,
    /// Group 2.
    pub textures: wgpu::BindGroupLayout,
    /// Group 3.
    pub storage: wgpu::BindGroupLayout,
}

/// WGSL by the stage it runs in.
pub(super) type Stages<'a> = &'a [(wgpu::ShaderStages, &'a str)];

/// The stages that declare a binding. Backends count binding slots per stage, and some allow only
/// 16 samplers.
fn visibility(stages: Stages<'_>, group: u32, binding: u32) -> wgpu::ShaderStages {
    let attributes = format!("@group({group}) @binding({binding})");
    stages
        .iter()
        .filter(|(_, wgsl)| wgsl.contains(&attributes))
        .fold(wgpu::ShaderStages::NONE, |all, (stage, _)| all | *stage)
}

#[cfg(target_arch = "wasm32")]
pub(super) fn validate_layout(
    name: &str,
    layout: &Layout,
    stages: Stages<'_>,
    limits: &wgpu::Limits,
) -> Result<(), String> {
    use targets::check_limit;

    check_limit(
        name,
        "maxUniformBufferBindingSize",
        u64::from(layout.uniform_size),
        limits.max_uniform_buffer_binding_size,
    )?;
    let highest = layout
        .textures
        .iter()
        .map(|slot| slot.binding + 1)
        .chain(layout.images.iter().map(|slot| slot.binding))
        .chain(layout.buffers.iter().map(|slot| slot.binding))
        .max();
    if let Some(binding) = highest {
        check_limit(
            name,
            "maxBindingsPerBindGroup",
            binding + 1,
            limits.max_bindings_per_bind_group,
        )?;
    }
    // A shared layout can exceed the per-stage limit even when each stage fits.
    let peak = |group, count: usize, slot: &dyn Fn(usize) -> u32, limit: u32| {
        if count <= limit as usize {
            return count as u32;
        }
        let mut used = [0u32; 2];
        for index in 0..count {
            let visible = visibility(stages, group, slot(index));
            for (count, (stage, _)) in used.iter_mut().zip(stages) {
                *count += u32::from(visible.contains(*stage));
            }
        }
        used[0].max(used[1])
    };
    let textures = &layout.textures;
    let images = &layout.images;
    let buffers = &layout.buffers;
    let limit = limits.max_sampled_textures_per_shader_stage;
    check_limit(
        name,
        "maxSampledTexturesPerShaderStage",
        peak(2, textures.len(), &|i| textures[i].binding, limit),
        limit,
    )?;
    let limit = limits.max_samplers_per_shader_stage;
    check_limit(
        name,
        "maxSamplersPerShaderStage",
        peak(2, textures.len(), &|i| textures[i].binding + 1, limit),
        limit,
    )?;
    let limit = limits.max_storage_textures_per_shader_stage;
    check_limit(
        name,
        "maxStorageTexturesPerShaderStage",
        peak(3, images.len(), &|i| images[i].binding, limit),
        limit,
    )?;
    let limit = limits.max_storage_buffers_per_shader_stage;
    check_limit(
        name,
        "maxStorageBuffersPerShaderStage",
        peak(3, buffers.len(), &|i| buffers[i].binding, limit),
        limit,
    )
}

fn view_dimension(dimension: Dimension) -> wgpu::TextureViewDimension {
    match dimension {
        Dimension::D1 | Dimension::D2 => wgpu::TextureViewDimension::D2,
        Dimension::D3 => wgpu::TextureViewDimension::D3,
        Dimension::Slices => wgpu::TextureViewDimension::D2Array,
    }
}

/// Whether WGSL generated for `sampling` can declare a texture of this type.
fn is_readable(texture: wgpu::TextureSampleType, sampling: Sampling) -> bool {
    use wgpu::TextureSampleType as Sample;
    matches!(
        (texture, sampling),
        (Sample::Float { .. }, Sampling::Float)
            | (Sample::Depth, Sampling::Compare)
            | (Sample::Sint, Sampling::Int)
            | (Sample::Uint, Sampling::Uint)
    )
}

fn blank_format(sampling: Sampling) -> wgpu::TextureFormat {
    match sampling {
        Sampling::Float => GAME_FORMAT,
        Sampling::Compare => wgpu::TextureFormat::Depth32Float,
        Sampling::Int => wgpu::TextureFormat::Rgba8Sint,
        Sampling::Uint => wgpu::TextureFormat::Rgba8Uint,
    }
}

/// What the bindings of a pack's modules refer to.
pub(super) struct Host<'a> {
    pub device: &'a wgpu::Device,
    pub pack: &'a Pack,
    pub targets: &'a Targets,
    pub textures: &'a Textures,
    pub water_shadow: bool,
}

impl Host<'_> {
    pub(super) fn bind(
        &self,
        program: &str,
        layout: &Layout,
        stages: Stages<'_>,
        written: Buffers,
    ) -> Result<Bindings, String> {
        let create = |group: u32, types: &[(u32, wgpu::BindingType)]| {
            let entries: Vec<_> = types
                .iter()
                .map(|&(binding, ty)| wgpu::BindGroupLayoutEntry {
                    binding,
                    visibility: visibility(stages, group, binding),
                    ty,
                    count: None,
                })
                .collect();
            self.device
                .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: Some(program),
                    entries: &entries,
                })
        };

        let uniform = wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let has_uniforms = layout.uniform_size > 0;
        let blocks = [(1, uniform), (0, uniform)];
        let frame = create(0, &blocks[..1 + usize::from(has_uniforms)]);

        let mut sources = Vec::with_capacity(layout.textures.len());
        let mut types = Vec::with_capacity(2 * layout.textures.len());
        for slot in &layout.textures {
            let (source, binding) = self.source(program, slot, written);
            sources.push(source);
            let texture = wgpu::BindingType::Texture {
                sample_type: binding.texture,
                view_dimension: view_dimension(slot.dimension),
                multisampled: false,
            };
            types.push((slot.binding, texture));
            types.push((
                slot.binding + 1,
                wgpu::BindingType::Sampler(binding.sampler),
            ));
        }
        let textures = create(2, &types);

        types.clear();
        for slot in &layout.images {
            let format = gpu_format(slot.format, self.device.features(), Usage::Storage).format;
            let image = self.targets.image(&slot.name, Side::A).ok_or_else(|| {
                t!(
                    "graphics.pack.undefined_image",
                    program = program,
                    image = &slot.name
                )
            })?;
            let allocated = image.texture().format();
            if allocated != format {
                return Err(t!(
                    "graphics.pack.image_format",
                    program = program,
                    image = &slot.name,
                    allocated = format_args!("{allocated:?}"),
                    declared = format_args!("{format:?}")
                ));
            }
            let storage = wgpu::BindingType::StorageTexture {
                access: match slot.access {
                    Access::Read => wgpu::StorageTextureAccess::ReadOnly,
                    Access::Write => wgpu::StorageTextureAccess::WriteOnly,
                    Access::ReadWrite => wgpu::StorageTextureAccess::ReadWrite,
                },
                format,
                view_dimension: view_dimension(slot.dimension),
            };
            types.push((slot.binding, storage));
        }
        types.extend(layout.buffers.iter().map(|slot| {
            let buffer = wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage {
                    read_only: slot.read_only,
                },
                has_dynamic_offset: false,
                min_binding_size: None,
            };
            (slot.binding, buffer)
        }));
        let storage = create(3, &types);

        Ok(Bindings {
            sources,
            frame,
            textures,
            storage,
        })
    }

    fn source(
        &self,
        program: &str,
        slot: &TextureSlot,
        written: Buffers,
    ) -> (Source, targets::Binding) {
        let source = Source::of(self.pack, program, slot, self.water_shadow, written);
        let features = self.device.features();
        let of_format = |format| targets::binding(format, slot.sampling, features);
        let flat = wgpu::TextureViewDimension::D2;
        let found = match source {
            Source::Blank => None,
            Source::Buffer(_) => self
                .targets
                .binding(&slot.name, slot.sampling)
                .map(|binding| (binding, flat)),
            Source::Image => {
                let mut images = self.pack.images.iter();
                let image = images.find(|image| image.sampler == slot.name);
                self.targets
                    .binding(&slot.name, slot.sampling)
                    .zip(image.map(|image| view_dimension(image.dimension)))
            }
            Source::Custom(index) => {
                let bound = &self.pack.textures[index];
                Some(match (&*bound.texture, &self.textures.custom[index]) {
                    (TextureOrigin::Pixels(pixels), Some((view, _))) => {
                        let is_volume = pixels.dimension == Dimension::D3;
                        let shape = if is_volume {
                            view_dimension(bound.dimension)
                        } else {
                            flat
                        };
                        (of_format(view.texture().format()), shape)
                    }
                    _ => (of_format(GAME_FORMAT), flat),
                })
            }
            Source::Draw
            | Source::Atlas
            | Source::Lightmap
            | Source::Normals
            | Source::Specular => Some((of_format(GAME_FORMAT), flat)),
        };
        match found {
            Some((binding, shape))
                if is_readable(binding.texture, slot.sampling)
                    && shape == view_dimension(slot.dimension) =>
            {
                (source, binding)
            }
            _ => (Source::Blank, of_format(blank_format(slot.sampling))),
        }
    }
}

/// Textures that stay the same for as long as a pack is loaded.
pub(super) struct Textures {
    /// By position in [`Pack::textures`]. `None` for what is no decoded texture, and for all but
    /// the first of several entries that share one.
    pub custom: Vec<Option<(wgpu::TextureView, wgpu::Sampler)>>,
    pub white: wgpu::TextureView,
    /// Stands in for the normals of a scene without any.
    pub normals: wgpu::TextureView,
    /// Stands in for the specular map of a scene without one.
    pub specular: wgpu::TextureView,
    pub nearest: wgpu::Sampler,
    /// How the game samples the files of a resource pack.
    pub repeating: wgpu::Sampler,
    pub linear: wgpu::Sampler,
    comparing: wgpu::Sampler,
    #[cfg(target_arch = "wasm32")]
    blanks: std::cell::RefCell<Vec<(Sampling, Dimension, OwnedView)>>,
}

#[cfg(target_arch = "wasm32")]
impl Drop for Textures {
    fn drop(&mut self) {
        for (view, _) in self.custom.iter().flatten() {
            view.texture().destroy();
        }
        for view in [&self.white, &self.normals, &self.specular] {
            view.texture().destroy();
        }
    }
}

pub(super) fn first_use(pack: &Pack, index: usize) -> bool {
    let origin = &pack.textures[index].texture;
    !pack.textures[..index]
        .iter()
        .any(|earlier| Arc::ptr_eq(&earlier.texture, origin))
}

impl Textures {
    pub(super) fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pack: &Pack,
    ) -> Result<Self, String> {
        let custom = pack
            .textures
            .iter()
            .enumerate()
            .map(|(index, bound)| match &*bound.texture {
                TextureOrigin::Pixels(texture) if first_use(pack, index) => {
                    upload(device, queue, &bound.sampler, bound.dimension, texture).map(Some)
                }
                _ => Ok(None),
            })
            .collect::<Result<_, String>>()?;
        let texel = |label, color: [u8; 4]| image(device, queue, label, [1, 1], &color);
        Ok(Self {
            custom,
            white: texel("pack white texture", [255; 4]),
            normals: texel("pack flat normals", [128, 128, 255, 255]),
            specular: texel("pack flat specular", [0; 4]),
            nearest: sampler(device, false, true),
            repeating: sampler(device, false, false),
            linear: sampler(device, true, true),
            comparing: device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("pack blank comparison sampler"),
                compare: Some(wgpu::CompareFunction::LessEqual),
                ..Default::default()
            }),
            #[cfg(target_arch = "wasm32")]
            blanks: Default::default(),
        })
    }

    /// What [`Source::Blank`] binds.
    pub(super) fn blank(
        &self,
        device: &wgpu::Device,
        slot: &TextureSlot,
    ) -> (wgpu::TextureView, wgpu::Sampler) {
        let is_depth = slot.sampling == Sampling::Compare;
        let sampler = if is_depth {
            &self.comparing
        } else {
            &self.nearest
        };
        #[cfg(target_arch = "wasm32")]
        if let Some((_, _, view)) = self
            .blanks
            .borrow()
            .iter()
            .find(|(sampling, dimension, _)| {
                *sampling == slot.sampling && *dimension == slot.dimension
            })
        {
            return (view.0.clone(), sampler.clone());
        }
        let mut usage = wgpu::TextureUsages::TEXTURE_BINDING;
        usage.set(wgpu::TextureUsages::RENDER_ATTACHMENT, is_depth);
        let dimension = view_dimension(slot.dimension);
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("pack blank texture"),
            size: wgpu::Extent3d::default(),
            mip_level_count: 1,
            sample_count: 1,
            dimension: dimension.compatible_texture_dimension(),
            format: blank_format(slot.sampling),
            usage,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(dimension),
            ..Default::default()
        });
        #[cfg(target_arch = "wasm32")]
        self.blanks
            .borrow_mut()
            .push((slot.sampling, slot.dimension, OwnedView(view.clone())));
        (view, sampler.clone())
    }
}

fn sampler(device: &wgpu::Device, linear: bool, clamp: bool) -> wgpu::Sampler {
    let address = if clamp {
        wgpu::AddressMode::ClampToEdge
    } else {
        wgpu::AddressMode::Repeat
    };
    let filter = if linear {
        wgpu::FilterMode::Linear
    } else {
        wgpu::FilterMode::Nearest
    };
    device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("pack texture sampler"),
        address_mode_u: address,
        address_mode_v: address,
        address_mode_w: address,
        mag_filter: filter,
        min_filter: filter,
        ..Default::default()
    })
}

/// Fills a texture with tightly packed texels.
pub(super) fn write(queue: &wgpu::Queue, texture: &wgpu::Texture, pixels: &[u8]) {
    let size = texture.size();
    let texel = texture
        .format()
        .block_copy_size(None)
        .expect("colour formats have one texel size");
    queue.write_texture(
        texture.as_image_copy(),
        pixels,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(size.width * texel),
            rows_per_image: Some(size.height),
        },
        size,
    );
}

/// Uploads RGBA8 pixels.
pub(super) fn image(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    [width, height]: [u32; 2],
    pixels: &[u8],
) -> wgpu::TextureView {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: GAME_FORMAT,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    write(queue, &texture, pixels);
    texture.create_view(&wgpu::TextureViewDescriptor::default())
}

/// Uploads a pack's texture for samplers of `dimension`. It is filtered as it asks to be, unless
/// the device cannot filter its format.
fn upload(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    name: &str,
    dimension: Dimension,
    texture: &PackTexture,
) -> Result<(wgpu::TextureView, wgpu::Sampler), String> {
    let [width, height, depth] = texture.size;
    let layers = device.limits().max_texture_array_layers;
    if dimension == Dimension::Slices && depth > layers {
        return Err(t!(
            "graphics.pack.texture_layers",
            name = name,
            depth = depth,
            layers = layers
        ));
    }
    let features = device.features();
    let format = gpu_format(texture.format, features, Usage::Sample).format;
    let halves = (texture.format == Format::Rgba16 && format == wgpu::TextureFormat::Rgba16Float)
        .then(|| unorm16_to_half(&texture.pixels));
    let shape = view_dimension(dimension);
    let gpu = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(name),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: depth,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: shape.compatible_texture_dimension(),
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    write(queue, &gpu, halves.as_deref().unwrap_or(&texture.pixels));
    let view = gpu.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(shape),
        ..Default::default()
    });
    let binding = targets::binding(format, Sampling::Float, features);
    let linear = texture.linear && binding.sampler == wgpu::SamplerBindingType::Filtering;
    let sampler = sampler(device, linear, texture.clamp);
    Ok((view, sampler))
}

/// Converts normalized 16-bit channels for devices that only have 16-bit floats.
fn unorm16_to_half(channels: &[u8]) -> Vec<u8> {
    channels
        .as_chunks::<2>()
        .0
        .iter()
        .flat_map(|channel| half(f32::from(u16::from_le_bytes(*channel)) / 65535.0).to_le_bytes())
        .collect()
}

/// The nearest 16-bit float to a value in 0..=1.
fn half(value: f32) -> u16 {
    const SMALLEST_NORMAL: f32 = 1.0 / 16384.0;
    if value < SMALLEST_NORMAL {
        (value * 16_777_216.0).round() as u16
    } else {
        // Moves the exponent's bias from 127 to 15 and rounds 13 bits away.
        ((value.to_bits() - (112 << 23) + (1 << 12)) >> 13) as u16
    }
}

fn resource_path(origin: &TextureOrigin) -> Option<&str> {
    let TextureOrigin::Resource { path } = origin else {
        return None;
    };
    path.strip_prefix("textures/")?.strip_suffix(".png")
}

fn game_files(pack: &Pack) -> impl Iterator<Item = Option<&str>> + Clone {
    pack.textures.iter().enumerate().map(move |(index, bound)| {
        let path = resource_path(&bound.texture)?;
        first_use(pack, index).then_some(path)
    })
}

struct Body {
    path: &'static str,
    cells: [u32; 2],
    color: [u8; 3],
}

impl Body {
    fn size(&self) -> [u32; 2] {
        self.cells.map(|cells| cells * DISC_SIDE)
    }
}

fn bodies(pack: &Pack) -> &'static [Body] {
    if !pack.scene.contains_key(&SceneSlot::SkyTextured) {
        return &[];
    }
    &[
        Body {
            path: "environment/sun",
            cells: [1, 1],
            color: [255, 250, 220],
        },
        Body {
            path: "environment/moon_phases",
            cells: [4, 2],
            color: [200, 205, 215],
        },
    ]
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn resource_paths(pack: &Pack) -> Vec<String> {
    let mut paths = std::collections::BTreeSet::new();
    paths.extend(game_files(pack).flatten());
    paths.extend(bodies(pack).iter().map(|body| body.path));
    paths.into_iter().map(str::to_owned).collect()
}

#[cfg(target_arch = "wasm32")]
pub(super) fn game_texture_bytes(pack: &Pack, source: Option<&Arc<ResourcePackSource>>) -> u64 {
    let bytes = |path: &str| {
        let texture = source?.pack().get_texture(path)?;
        Some(texture.pixels.len() as u64)
    };
    let files = game_files(pack).flatten().filter_map(bytes).sum::<u64>();
    let sky = bodies(pack).iter().map(|body| {
        bytes(body.path).unwrap_or_else(|| {
            let [width, height] = body.size();
            u64::from(width * height * 4)
        })
    });
    files + sky.sum::<u64>()
}

/// Textures from the resource pack that a scene was meshed with.
pub(super) struct GameTextures {
    pack: Option<Arc<ResourcePackSource>>,
    /// By position in [`Pack::textures`]. `None` for entries that name no file the resource pack
    /// has.
    pub files: Vec<Option<wgpu::TextureView>>,
    /// The sun, then the phases of the moon. Empty unless asked for.
    pub bodies: Vec<wgpu::TextureView>,
}

#[cfg(target_arch = "wasm32")]
impl Drop for GameTextures {
    fn drop(&mut self) {
        for view in self.files.iter().flatten().chain(&self.bodies) {
            view.texture().destroy();
        }
    }
}

impl GameTextures {
    /// On the web the mesh worker supplies just the files requested by the pack.
    pub(super) fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        shaders: &Pack,
        pack: Option<&Arc<ResourcePackSource>>,
    ) -> Self {
        let paths = game_files(shaders);
        let bodies = bodies(shaders);
        #[cfg(not(target_arch = "wasm32"))]
        let bundled = (pack.is_none()
            && (!bodies.is_empty() || paths.clone().any(|path| path.is_some())))
        .then(vanilla_pack)
        .and_then(Result::ok);
        #[cfg(not(target_arch = "wasm32"))]
        let source = pack.or(bundled.as_ref());
        #[cfg(target_arch = "wasm32")]
        let source = pack;
        let load = |path: &str| {
            let texture = source?.pack().get_texture(path)?;
            let size = [texture.width, texture.height];
            Some(image(device, queue, path, size, &texture.pixels))
        };
        let body = |body: &Body| {
            load(body.path).unwrap_or_else(|| {
                let pixels = disc(body.cells, body.color);
                image(device, queue, body.path, body.size(), &pixels)
            })
        };
        Self {
            pack: pack.cloned(),
            files: paths.map(|path| load(path?)).collect(),
            bodies: bodies.iter().map(body).collect(),
        }
    }

    pub(super) fn is_from(&self, pack: Option<&Arc<ResourcePackSource>>) -> bool {
        match (&self.pack, pack) {
            (Some(own), Some(pack)) => Arc::ptr_eq(own, pack),
            (own, pack) => own.is_none() && pack.is_none(),
        }
    }
}

/// A round body on black in every cell of a sprite sheet. Black adds nothing to the sky.
fn disc([columns, rows]: [u32; 2], [red, green, blue]: [u8; 3]) -> Vec<u8> {
    const RADIUS: f32 = DISC_SIDE as f32 / 6.0;
    let from_centre = |texel: u32| (texel % DISC_SIDE) as f32 + 0.5 - DISC_SIDE as f32 * 0.5;
    let (width, height) = (columns * DISC_SIDE, rows * DISC_SIDE);
    (0..height)
        .flat_map(|y| (0..width).map(move |x| from_centre(x).hypot(from_centre(y))))
        .flat_map(|distance| {
            if distance < RADIUS {
                [red, green, blue, 255]
            } else {
                [0, 0, 0, 255]
            }
        })
        .collect()
}

/// Vanilla's light map at full brightness, with block light along the rows and sky light down the
/// columns. `sun_height` is the sine of the sun's altitude.
pub(super) fn lightmap(sun_height: f32) -> [u8; LIGHTMAP_BYTES] {
    let day = (sun_height * 2.0 + 0.2).clamp(0.0, 1.0) * 0.8 + 0.2;
    let brightness = |level: usize| {
        let level = level as f32 / 15.0;
        level / (4.0 - 3.0 * level)
    };
    let soften = |light: f32| light + (0.75 - light) * 0.04;
    // Moonlight is blue, daylight white.
    let pale = day * 0.65 + 0.35;
    let sky_color = [pale, pale, 1.0];

    let mut pixels = [255; LIGHTMAP_BYTES];
    for (index, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let block = brightness(index % LIGHTMAP_SIDE as usize) * 1.5;
        let sky = brightness(index / LIGHTMAP_SIDE as usize) * (day * 0.95 + 0.05);
        let block_color = [
            block,
            block * ((block * 0.6 + 0.4) * 0.6 + 0.4),
            block * (block * block * 0.6 + 0.4),
        ];
        for (channel, (warm, white)) in pixel.iter_mut().zip(block_color.into_iter().zip(sky_color))
        {
            let light = soften(warm + sky * white).clamp(0.0, 1.0);
            let bright = 1.0 - (1.0 - light).powi(4);
            *channel = (soften(bright) * 255.0) as u8;
        }
    }
    pixels
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_light_map_is_warm_by_block_light_and_follows_the_sun() {
        let texel = |map: &[u8], block: usize, sky: usize| -> [u8; 3] {
            let at = (sky * LIGHTMAP_SIDE as usize + block) * 4;
            map[at..at + 3].try_into().unwrap()
        };
        let (noon, midnight) = (lightmap(1.0), lightmap(-1.0));
        let [red, green, blue] = texel(&midnight, 9, 0);
        assert!(red > green && green > blue, "{red} {green} {blue}");
        let [red, green, blue] = texel(&noon, 0, 15);
        assert!(
            red == green && green == blue && red > 240,
            "{red} {green} {blue}"
        );
        assert!(texel(&midnight, 0, 15)[0] < texel(&noon, 0, 15)[0]);
        assert_eq!(texel(&midnight, 9, 0), texel(&noon, 9, 0));
    }

    #[test]
    fn halves_cover_subnormals_and_the_ends_of_the_range() {
        for (value, expected) in [
            (0.0, 0),
            (1.0 / 65535.0, 0x0100),
            (1.0 / 16384.0, 0x0400),
            (0.5, 0x3800),
            (65534.0 / 65535.0, 0x3c00),
            (1.0, 0x3c00),
        ] {
            assert_eq!(half(value), expected, "{value}");
        }
    }

    #[test]
    fn bindings_are_visible_only_to_the_stages_that_declare_them() {
        let vertex = "@group(2) @binding(1) \nvar a: sampler;";
        let fragment =
            "@group(2) @binding(1) var a: sampler;\n@group(2) @binding(11) var b: sampler;";
        let stages = [
            (wgpu::ShaderStages::VERTEX, vertex),
            (wgpu::ShaderStages::FRAGMENT, fragment),
        ];
        let stages_of = |binding| visibility(&stages, 2, binding);
        assert_eq!(stages_of(1), wgpu::ShaderStages::VERTEX_FRAGMENT);
        assert_eq!(stages_of(11), wgpu::ShaderStages::FRAGMENT);
        assert_eq!(stages_of(0), wgpu::ShaderStages::NONE);
    }
}
