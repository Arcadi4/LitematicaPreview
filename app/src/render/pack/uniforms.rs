//! The uniforms Iris and OptiFine provide to every program, and their std140 encoding.
//!
//! Matrices are column-major and follow OpenGL: y up, clip z in -w..w. World positions are
//! core positions plus 0.5; player space is relative to `cameraPosition` and unrotated.

use std::f32::consts::{PI, TAU};

use litematica_shaderpack::expr::{self, CustomUniforms, Inputs};
use litematica_shaderpack::source::World;
use litematica_shaderpack::types::{Scalar, ShadowSettings, UniformField, UniformType};

use crate::render::camera::Camera;
use crate::render::math::{Mat4, Vec3, cross3, dot3, mul3, normalize3};

const NEAR: f32 = 0.05;
/// Shortest `far`, which is always a multiple of [`FAR_STEP`].
const MIN_FAR: f32 = 256.0;
/// Part of `far` that a build takes up. Packs hide what lies beyond in fog.
const CLEAR_VIEW: f32 = 0.6;
const FAR_STEP: f32 = 16.0;
/// Shadow depth range and light distance that packs are tuned for.
const SHADOW_FAR: f32 = 256.0;
const SHADOW_LIGHT: f32 = 100.0;
/// Length of `sunPosition` and the other view-space directions.
const CELESTIAL: f32 = 100.0;
const DAY_TICKS: f32 = 24_000.0;

/// Clear-weather plains colours at noon.
const SKY: Vec3 = [120.0 / 255.0, 167.0 / 255.0, 1.0];
const FOG: Vec3 = [192.0 / 255.0, 216.0 / 255.0, 1.0];
/// Fog of the dimensions without a daylight cycle.
const NETHER_FOG: Vec3 = [51.0 / 255.0, 8.0 / 255.0, 8.0 / 255.0];
const END_FOG: Vec3 = [24.0 / 255.0, 19.0 / 255.0, 24.0 / 255.0];

pub(crate) struct FrameInput<'a> {
    /// An orthographic camera is drawn in perspective from the same eye, because packs assume
    /// a perspective view.
    pub camera: &'a Camera,
    /// In pixels.
    pub size: (u32, u32),
    /// Minute of the day; 720 is noon.
    pub minute: f32,
    pub seconds: f32,
    pub frame_seconds: f32,
    pub frame_index: u32,
    pub shadow: &'a ShadowSettings,
    /// Core position the shadow map is centred on.
    pub shadow_centre: [f64; 3],
    /// Lowest and highest core y of the build. The dimension's height limits widen to hold them.
    pub layers: (i32, i32),
    /// Blocks by which the build stands higher in the world than its core positions say.
    pub lift: i32,
    pub world: World,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Value {
    Scalar(expr::Value),
    Mat3([f32; 9]),
    Mat4(Mat4),
}

/// A matrix and its inverse.
type Invertible = [Mat4; 2];

/// Rotates into the frame spanned by `axes`, then translates.
fn rigid(axes: [Vec3; 3], translation: Vec3) -> Invertible {
    let mut matrix = [0.0; 16];
    let mut inverse = [0.0; 16];
    for (row, axis) in axes.iter().enumerate() {
        for (column, value) in axis.iter().enumerate() {
            matrix[column * 4 + row] = *value;
            inverse[row * 4 + column] = *value;
        }
    }
    matrix[12..15].copy_from_slice(&translation);
    let back = rotate(&inverse, mul3(translation, -1.0));
    inverse[12..15].copy_from_slice(&back);
    matrix[15] = 1.0;
    inverse[15] = 1.0;
    [matrix, inverse]
}

/// `focal` holds the cotangents of half the horizontal and vertical field of view.
fn perspective(focal: [f32; 2], near: f32, far: f32) -> Invertible {
    let mut matrix = [0.0; 16];
    matrix[0] = focal[0];
    matrix[5] = focal[1];
    matrix[10] = -(far + near) / (far - near);
    matrix[11] = -1.0;
    matrix[14] = -2.0 * far * near / (far - near);
    let mut inverse = [0.0; 16];
    inverse[0] = 1.0 / focal[0];
    inverse[5] = 1.0 / focal[1];
    inverse[11] = -(far - near) / (2.0 * far * near);
    inverse[14] = -1.0;
    inverse[15] = (far + near) / (2.0 * far * near);
    [matrix, inverse]
}

/// Covers `half` blocks to each side of the view axis.
fn orthographic(half: f32, near: f32, far: f32) -> Invertible {
    let mut matrix = [0.0; 16];
    matrix[0] = 1.0 / half;
    matrix[5] = 1.0 / half;
    matrix[10] = -2.0 / (far - near);
    matrix[14] = -(far + near) / (far - near);
    matrix[15] = 1.0;
    let mut inverse = [0.0; 16];
    inverse[0] = half;
    inverse[5] = half;
    inverse[10] = -(far - near) * 0.5;
    inverse[14] = -(far + near) * 0.5;
    inverse[15] = 1.0;
    [matrix, inverse]
}

fn rotate(matrix: &Mat4, v: Vec3) -> Vec3 {
    std::array::from_fn(|row| dot3([matrix[row], matrix[4 + row], matrix[8 + row]], v))
}

/// `sunAngle` at a world time. Vanilla eases the sun's motion, so it crosses the horizon at
/// 12785 and 23215 instead of 12000 and 0.
fn sun_angle(ticks: f32) -> f32 {
    let day = (ticks / DAY_TICKS - 0.25).rem_euclid(1.0);
    let eased = 0.5 - (day * PI).cos() * 0.5;
    (day + (eased - day) / 3.0 + 0.25) % 1.0
}

/// Unit vector toward the sun at `angle` turns past sunrise. `tilt` is `sunPathRotation` in
/// degrees; negative values lean the path south.
fn celestial(angle: f32, tilt: f32) -> Vec3 {
    let (sin, cos) = (angle * TAU).sin_cos();
    let (tilt_sin, tilt_cos) = tilt.to_radians().sin_cos();
    [cos, sin * tilt_cos, -sin * tilt_sin]
}

#[derive(Clone, Copy, Default)]
struct View {
    /// World position of the eye.
    eye: [f64; 3],
    model_view: Invertible,
    projection: Invertible,
}

/// Block corners have whole coordinates in the world, unlike in core.
fn world_position([x, y, z]: [f64; 3], lift: i32) -> [f64; 3] {
    [x + 0.5, y + 0.5 + f64::from(lift), z + 0.5]
}

impl View {
    fn new(camera: &Camera, lift: i32, far: f32) -> Self {
        let [right, up] = camera.lens().map(normalize3);
        let focal = 1.0 / (camera.fov_degrees().to_radians() * 0.5).tan();
        Self {
            eye: world_position(camera.eye64(), lift),
            model_view: rigid([right, up, mul3(camera.forward(), -1.0)], [0.0; 3]),
            projection: perspective([focal / camera.aspect(), focal], NEAR, far),
        }
    }

    fn position(&self) -> Vec3 {
        self.eye.map(|x| x as f32)
    }

    fn position_int(&self) -> Vec3 {
        self.eye.map(|x| x.floor() as f32)
    }

    fn position_fract(&self) -> Vec3 {
        self.eye.map(|x| (x - x.floor()) as f32)
    }
}

/// `shadowModelView` and `shadowProjection`.
///
/// They map player space like the game's, but the map is centred on
/// [`FrameInput::shadow_centre`], snapped to `interval`, instead of on the camera: this camera
/// orbits outside the build, where a map around it would miss most of the blocks in view.
///
/// Planes set by the pack are used as they are. Otherwise the light moves back and the far
/// plane out as far as the build needs.
#[derive(Clone, Copy, Default)]
struct Shadow {
    model_view: Invertible,
    projection: Invertible,
    fade_distance: f32,
}

impl Shadow {
    /// `angle` is `shadowAngle`, `eye` the camera's world position.
    fn new(input: &FrameInput<'_>, angle: f32, eye: [f64; 3]) -> Self {
        let settings = input.shadow;
        let camera = input.camera;
        let is_world = camera.is_world();
        let interval = f64::from(settings.interval);
        let centre = world_position(input.shadow_centre, input.lift).map(|x| {
            if interval > 0.0 {
                (x / interval).round() * interval
            } else {
                x
            }
        });
        let planes = settings.planes.filter(|[near, far]| near < far);
        let (light, [near, far]) = planes.map_or_else(
            || {
                let [x, y, z] = centre.map(|x| x - 0.5);
                let reach = camera.reach_from([x, y - f64::from(input.lift), z]);
                let light = SHADOW_LIGHT.max(reach + NEAR);
                (light, [NEAR, SHADOW_FAR.max(light + reach)])
            },
            |planes| (SHADOW_LIGHT, planes),
        );

        let (tilt_sin, tilt_cos) = settings.sun_path_rotation.to_radians().sin_cos();
        let toward = celestial(angle, settings.sun_path_rotation);
        let up = [0.0, -tilt_sin, -tilt_cos];
        let axes = [cross3(up, toward), up, toward];
        let offset: Vec3 = std::array::from_fn(|i| (eye[i] - centre[i]) as f32);
        let mut translation = axes.map(|axis| dot3(axis, offset));
        translation[2] -= light;

        // A build is lit whole, however large. A world has shadows around the focus.
        let own = settings.distance.max(1.0);
        let half = if is_world {
            own
        } else {
            own.max(camera.reach_from(input.shadow_centre))
        };
        let farthest = if is_world {
            dot3(offset, offset).sqrt() + half
        } else {
            camera.reach_from(camera.eye64())
        };
        Self {
            fade_distance: fade_distance(own, farthest),
            model_view: rigid(axes, translation),
            projection: match settings.fov {
                Some(fov) => {
                    let focal = 1.0 / (fov.to_radians() * 0.5).tan();
                    let near = near.max(NEAR);
                    perspective([focal; 2], near, far.max(near + 1.0))
                }
                None => orthographic(half, near, far),
            },
        }
    }
}

/// `shadowDistance`, by which packs fade shadows out around the eye, for shadows up to `farthest`
/// blocks away. Some derive the layout of the shadow map from it, so it moves in few steps.
fn fade_distance(own: f32, farthest: f32) -> f32 {
    /// Packs fade over the last tenth or the last 16 blocks.
    const MARGIN: f32 = 20.0;
    let mut distance = own;
    while distance < farthest * 1.1 + MARGIN {
        distance *= 2.0;
    }
    distance
}

#[derive(Clone, Copy, Default)]
struct Dimension {
    fog: Vec3,
    sky: Vec3,
    ambient_light: f32,
    skylight: bool,
    ceiling: bool,
    bedrock: i32,
    height: i32,
    logical_height: i32,
}

impl Dimension {
    fn new(world: &World, sun_angle: f32, (low, high): (i32, i32)) -> Self {
        let (fog, sky) = match world {
            World::Overworld => {
                let light = ((sun_angle * TAU).sin() * 2.0 + 0.5).clamp(0.0, 1.0);
                let fog = [
                    FOG[0] * (light * 0.94 + 0.06),
                    FOG[1] * (light * 0.94 + 0.06),
                    FOG[2] * (light * 0.91 + 0.09),
                ];
                (fog, mul3(SKY, light))
            }
            World::Nether => (NETHER_FOG, [0.0; 3]),
            World::End => (END_FOG, [0.0; 3]),
        };
        let (floor, height, logical_height) = match world {
            World::Overworld => (-64, 384, 384),
            World::Nether => (0, 256, 128),
            World::End => (0, 256, 256),
        };
        let nether = matches!(world, World::Nether);
        let bedrock = low.min(floor);
        Self {
            fog,
            sky,
            ambient_light: if nether { 0.1 } else { 0.0 },
            skylight: matches!(world, World::Overworld),
            ceiling: nether,
            bedrock,
            height: (high + 1).max(floor + height) - bedrock,
            logical_height,
        }
    }
}

/// Every uniform the game itself would set, for the frame last passed to [`Self::advance`].
///
/// Uniforms about players, items, weather and effects hold neutral constants. Uniforms that
/// change per draw, such as `entityId`, hold their value outside of draws.
/// `centerDepthSmooth` is 1; the renderer replaces it.
#[derive(Default)]
pub(crate) struct StandardUniforms {
    started: bool,
    view: View,
    /// The last frame's, or the current one on the first frame.
    previous: View,
    shadow: Shadow,
    dimension: Dimension,
    forward: Vec3,
    /// In view space.
    sun: Vec3,
    up: Vec3,
    sun_angle: f32,
    world_time: i32,
    far: f32,
    size: [f32; 2],
    seconds: f32,
    frame_seconds: f32,
    frame: i32,
}

impl StandardUniforms {
    pub(crate) fn advance(&mut self, input: &FrameInput<'_>) {
        let camera = input.camera;
        let reach = camera.reach_from(camera.eye64());
        let reach = if camera.is_world() {
            reach
        } else {
            reach / CLEAR_VIEW
        };
        self.far = (reach.max(MIN_FAR) / FAR_STEP).ceil() * FAR_STEP;
        let view = View::new(camera, input.lift, self.far);
        self.previous = if self.started { self.view } else { view };
        self.view = view;
        self.started = true;

        let ticks = (input.minute * 1000.0 / 60.0 + 18_000.0).rem_euclid(DAY_TICKS);
        self.world_time = ticks as i32;
        self.sun_angle = sun_angle(ticks);
        let sun = celestial(self.sun_angle, input.shadow.sun_path_rotation);
        let model_view = &view.model_view[0];
        self.sun = mul3(rotate(model_view, sun), CELESTIAL);
        self.up = mul3(rotate(model_view, [0.0, 1.0, 0.0]), CELESTIAL);
        self.forward = camera.forward();
        self.shadow = Shadow::new(input, self.shadow_angle(), view.eye);
        let (low, high) = input.layers;
        let layers = (low + input.lift, high + input.lift);
        self.dimension = Dimension::new(&input.world, self.sun_angle, layers);

        self.size = [input.size.0 as f32, input.size.1 as f32];
        self.seconds = input.seconds.rem_euclid(3600.0);
        self.frame_seconds = input.frame_seconds;
        self.frame = (input.frame_index % 720_720) as i32;
    }

    /// `None` for names the game does not define.
    pub(crate) fn get(&self, name: &str) -> Option<Value> {
        if let Some(value) = self.scalar(name) {
            return Some(Value::Scalar(value));
        }
        if name == "normalMatrix" {
            let m = &self.view.model_view[0];
            return Some(Value::Mat3([
                m[0], m[1], m[2], m[4], m[5], m[6], m[8], m[9], m[10],
            ]));
        }
        self.mat4(name).map(Value::Mat4)
    }

    fn is_day(&self) -> bool {
        self.sun_angle < 0.5
    }

    fn shadow_angle(&self) -> f32 {
        if self.is_day() {
            self.sun_angle
        } else {
            self.sun_angle - 0.5
        }
    }

    /// The unprefixed names of the core profile hold the values that world geometry uses.
    fn mat4(&self, name: &str) -> Option<Mat4> {
        Some(match name {
            "gbufferModelView" | "modelViewMatrix" => self.view.model_view[0],
            "gbufferModelViewInverse" | "modelViewMatrixInverse" => self.view.model_view[1],
            "gbufferProjection" | "projectionMatrix" => self.view.projection[0],
            "gbufferProjectionInverse" | "projectionMatrixInverse" => self.view.projection[1],
            "gbufferPreviousModelView" => self.previous.model_view[0],
            "gbufferPreviousProjection" => self.previous.projection[0],
            "shadowModelView" => self.shadow.model_view[0],
            "shadowModelViewInverse" => self.shadow.model_view[1],
            "shadowProjection" => self.shadow.projection[0],
            "shadowProjectionInverse" => self.shadow.projection[1],
            "textureMatrix" => [
                1.0, 0.0, 0.0, 0.0, //
                0.0, 1.0, 0.0, 0.0, //
                0.0, 0.0, 1.0, 0.0, //
                0.0, 0.0, 0.0, 1.0,
            ],
            _ => return None,
        })
    }

    /// Everything but matrices. Integer vectors are held as floats.
    fn scalar(&self, name: &str) -> Option<expr::Value> {
        use expr::Value::{Bool, Float, Int, Vec2, Vec3, Vec4};

        Some(match name {
            "cameraPosition" | "eyePosition" => Vec3(self.view.position()),
            "cameraPositionInt" => Vec3(self.view.position_int()),
            "cameraPositionFract" => Vec3(self.view.position_fract()),
            "previousCameraPosition" => Vec3(self.previous.position()),
            "previousCameraPositionInt" => Vec3(self.previous.position_int()),
            "previousCameraPositionFract" => Vec3(self.previous.position_fract()),
            "eyeAltitude" => Float(self.view.eye[1] as f32),
            "playerLookVector" | "playerBodyVector" | "vehicleLookVector" => Vec3(self.forward),
            "relativeEyePosition" | "relativeVehiclePosition" => Vec3([0.0; 3]),
            "upPosition" => Vec3(self.up),
            "eyeBrightness" | "eyeBrightnessSmooth" => Vec2([0.0, 240.0]),
            "centerDepthSmooth" => Float(1.0),
            "firstPersonCamera" => Bool(true),

            "sunPosition" => Vec3(self.sun),
            "moonPosition" => Vec3(mul3(self.sun, -1.0)),
            "shadowLightPosition" | "endFlashPosition" => {
                Vec3(mul3(self.sun, if self.is_day() { 1.0 } else { -1.0 }))
            }
            "sunAngle" => Float(self.sun_angle),
            "shadowAngle" => Float(self.shadow_angle()),
            "shadowDistance" => Float(self.shadow.fade_distance),
            "worldTime" => Int(self.world_time),
            "worldDay" | "moonPhase" => Int(0),
            "rainStrength"
            | "wetness"
            | "thunderStrength"
            | "endFlashIntensity"
            | "previousEndFlashIntensity" => Float(0.0),
            "lightningBoltPosition" => Vec4([0.0; 4]),

            "viewWidth" => Float(self.size[0]),
            "viewHeight" => Float(self.size[1]),
            "aspectRatio" => Float(self.size[0] / self.size[1]),
            "screenBrightness" => Float(1.0),
            "frameCounter" => Int(self.frame),
            "frameTime" => Float(self.frame_seconds),
            "frameTimeCounter" => Float(self.seconds),
            "currentColorSpace" | "textureFilteringMode" => Int(0),
            "currentDate" => Vec3([2024.0, 6.0, 15.0]),
            "currentTime" => Vec3([12.0, 0.0, 0.0]),
            "currentYearTime" => Vec2([14_385_600.0, 17_236_800.0]),
            "isChangingRealtimeSetting" => Bool(false),

            "near" => Float(NEAR),
            "far" | "fogStart" | "fogEnd" => Float(self.far),
            "fogColor" => Vec3(self.dimension.fog),
            "skyColor" => Vec3(self.dimension.sky),
            "fogDensity" => Float(0.0),
            "fogMode" => Int(9729),
            "fogShape" => Int(0),
            "alphaTestRef" => Float(0.1),
            "chunkOffset" | "modelOffset" => Vec3([0.0; 3]),
            "entityColor" | "blendFunc" | "spriteBounds" => Vec4([0.0; 4]),
            "colorModulator" => Vec4([1.0; 4]),
            "atlasSize" | "gtextureSize" | "terrainTextureSize" => Vec2([0.0; 2]),
            "gtextureId" | "terrainIconSize" | "renderStage" | "instanceId" => Int(0),

            "biome" => Int(expr::biome_id("plains")?),
            // CAT_PLAINS and PPT_RAIN.
            "biome_category" => Int(5),
            "biome_precipitation" => Int(1),
            "rainfall" => Float(0.4),
            "temperature" => Float(0.8),
            "ambientLight" => Float(self.dimension.ambient_light),
            "hasSkylight" => Bool(self.dimension.skylight),
            "hasCeiling" => Bool(self.dimension.ceiling),
            "bedrockLevel" => Int(self.dimension.bedrock),
            "heightLimit" => Int(self.dimension.height),
            "logicalHeightLimit" => Int(self.dimension.logical_height),
            "cloudHeight" => Float(192.0),

            "heldItemId" | "heldItemId2" => Int(-1),
            "heldBlockLightValue"
            | "heldBlockLightValue2"
            | "entityId"
            | "blockEntityId"
            | "vehicleId"
            | "currentRenderedItemId"
            | "currentSelectedBlockId"
            | "bossBattle"
            | "isEyeInWater" => Int(0),
            "currentSelectedBlockPos" => Vec3([-256.0; 3]),

            "blindness"
            | "darknessFactor"
            | "darknessLightFactor"
            | "nightVision"
            | "playerMood"
            | "constantMood"
            | "currentPlayerArmor" => Float(0.0),
            "currentPlayerAir" | "currentPlayerHealth" | "currentPlayerHunger" => Float(1.0),
            "maxPlayerAir" => Float(300.0),
            "maxPlayerArmor" => Float(50.0),
            "maxPlayerHealth" | "maxPlayerHunger" => Float(20.0),
            "isRightHanded" | "is_alive" => Bool(true),
            "isSpectator"
            | "isRiding"
            | "isElytraFlying"
            | "inSwimmingAnimation"
            | "feetInWater"
            | "vehicleInWater"
            | "heavyFog"
            | "hideGUI"
            | "is_burning"
            | "is_child"
            | "is_glowing"
            | "is_hurt"
            | "is_in_lava"
            | "is_in_water"
            | "is_invisible"
            | "is_on_ground"
            | "is_ridden"
            | "is_riding"
            | "is_sneaking"
            | "is_sprinting"
            | "is_wet" => Bool(false),
            _ => return None,
        })
    }
}

impl Inputs for StandardUniforms {
    fn get(&self, name: &str) -> Option<expr::Value> {
        self.scalar(name)
    }

    fn matrix(&self, name: &str) -> Option<[f32; 16]> {
        self.mat4(name)
    }
}

/// Replaces `out` with a uniform block of `size` bytes.
///
/// The pack's own uniforms win over standard ones of the same name, and a name that is neither
/// takes its default, or zero without one. Values convert to the declared type as in GLSL.
/// Matrices declared as vectors, or the reverse, stay zero. Only the first element of an array
/// is written.
///
/// `alpha_reference` is the program's `alphaTestRef`, if it has one of its own.
pub(crate) fn encode(
    layout: &[UniformField],
    size: u32,
    standard: &StandardUniforms,
    custom: &CustomUniforms,
    alpha_reference: Option<f32>,
    out: &mut Vec<u8>,
) {
    out.clear();
    out.resize(size as usize, 0);
    for field in layout {
        let own = alpha_reference.filter(|_| field.name == "alphaTestRef");
        let value = custom
            .get(&field.name)
            .or(own.map(expr::Value::Float))
            .map(Value::Scalar)
            .or_else(|| standard.get(&field.name));
        let out = &mut out[field.offset as usize..];
        match (field.ty, value) {
            (UniformType::Vector(scalar, count), Some(Value::Scalar(value))) => {
                write_vector(out, components(value), scalar, count.into());
            }
            (UniformType::Vector(scalar, count), None) => {
                let parts = field.default.unwrap_or_default().map(f64::from);
                write_vector(out, parts, scalar, count.into());
            }
            (UniformType::Matrix(side), Some(Value::Mat3(matrix))) => {
                write_matrix(out, &matrix, 3, side.into());
            }
            (UniformType::Matrix(side), Some(Value::Mat4(matrix))) => {
                write_matrix(out, &matrix, 4, side.into());
            }
            _ => {}
        }
    }
}

/// Missing components are zero. `f64` holds every `i32` and `f32` exactly.
fn components(value: expr::Value) -> [f64; 4] {
    let mut parts = [0.0; 4];
    let mut fill = |values: &[f32]| {
        for (part, value) in parts.iter_mut().zip(values) {
            *part = f64::from(*value);
        }
    };
    match value {
        expr::Value::Bool(value) => parts[0] = f64::from(u8::from(value)),
        expr::Value::Int(value) => parts[0] = f64::from(value),
        expr::Value::Float(value) => fill(&[value]),
        expr::Value::Vec2(values) => fill(&values),
        expr::Value::Vec3(values) => fill(&values),
        expr::Value::Vec4(values) => fill(&values),
    }
    parts
}

fn convert(value: f64, scalar: Scalar) -> [u8; 4] {
    match scalar {
        Scalar::Float => (value as f32).to_le_bytes(),
        Scalar::Int => (value as i32).to_le_bytes(),
        // Through i64, so that negative integers wrap.
        Scalar::Uint => (value as i64 as u32).to_le_bytes(),
        Scalar::Bool => u32::from(value != 0.0).to_le_bytes(),
    }
}

fn write_vector(out: &mut [u8], parts: [f64; 4], scalar: Scalar, count: usize) {
    for (slot, part) in out.as_chunks_mut().0.iter_mut().zip(parts).take(count) {
        *slot = convert(part, scalar);
    }
}

/// Writes the upper left `side` columns and rows of a matrix with `stride` rows.
fn write_matrix(out: &mut [u8], matrix: &[f32], stride: usize, side: usize) {
    for (slot, column) in out
        .chunks_mut(16)
        .zip(matrix.chunks_exact(stride))
        .take(side)
    {
        for (slot, value) in slot.as_chunks_mut().0.iter_mut().zip(column).take(side) {
            *slot = value.to_le_bytes();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::math::{add3, multiply4, sub3};

    const LOW: Vec3 = [-0.5, -0.5, -0.5];
    const HIGH: Vec3 = [99.5, 59.5, 79.5];

    fn camera(low: Vec3, high: Vec3) -> Camera {
        let mut camera = Camera::new();
        camera.resize(1280.0, 720.0);
        camera.set_model_bounds(low, high);
        camera
    }

    fn input<'a>(camera: &'a Camera, shadow: &'a ShadowSettings, minute: f32) -> FrameInput<'a> {
        FrameInput {
            camera,
            size: (1280, 720),
            minute,
            seconds: 0.0,
            frame_seconds: 0.016,
            frame_index: 0,
            shadow,
            shadow_centre: camera.focus(),
            layers: (0, 59),
            lift: 0,
            world: World::Overworld,
        }
    }

    fn uniforms(camera: &Camera, shadow: &ShadowSettings, minute: f32) -> StandardUniforms {
        let mut uniforms = StandardUniforms::default();
        uniforms.advance(&input(camera, shadow, minute));
        uniforms
    }

    fn mat4(uniforms: &StandardUniforms, name: &str) -> Mat4 {
        uniforms.mat4(name).unwrap()
    }

    fn vec3(uniforms: &StandardUniforms, name: &str) -> Vec3 {
        match uniforms.scalar(name) {
            Some(expr::Value::Vec3(value)) => value,
            other => panic!("{name}: {other:?}"),
        }
    }

    fn project(matrix: &Mat4, [x, y, z]: Vec3) -> Vec3 {
        let row = |i: usize| matrix[i] * x + matrix[4 + i] * y + matrix[8 + i] * z + matrix[12 + i];
        [row(0) / row(3), row(1) / row(3), row(2) / row(3)]
    }

    fn assert_near(left: &[f32], right: &[f32], tolerance: f32) {
        assert_eq!(left.len(), right.len());
        assert!(
            left.iter()
                .zip(right)
                .all(|(a, b)| (a - b).abs() <= tolerance),
            "{left:?} != {right:?}"
        );
    }

    fn corners(low: Vec3, high: Vec3) -> [Vec3; 8] {
        std::array::from_fn(|corner| {
            std::array::from_fn(|i| {
                if corner & (1 << i) == 0 {
                    low[i]
                } else {
                    high[i]
                }
            })
        })
    }

    #[test]
    fn points_land_where_the_camera_shows_them() {
        let mut camera = camera(LOW, HIGH);
        camera.orbit(120.0, -35.0);
        camera.pan(40.0, 25.0);
        let uniforms = uniforms(&camera, &ShadowSettings::default(), 720.0);
        let matrix = multiply4(
            &mat4(&uniforms, "gbufferProjection"),
            &mat4(&uniforms, "gbufferModelView"),
        );
        let eye = vec3(&uniforms, "cameraPosition");
        let frame = camera.frame_camera(false);
        for point in corners(LOW, HIGH) {
            let player = sub3(add3(point, [0.5; 3]), eye);
            let [x, y, depth] = project(&matrix, player);
            let [u, v, _] = project(&frame.view_projection, add3(point, frame.offset));
            assert_near(&[x, y], &[u, v], 1e-4);
            assert!((-1.0..=1.0).contains(&depth), "{point:?} at depth {depth}");
        }
    }

    #[test]
    fn depth_runs_from_near_to_far() {
        let camera = camera(LOW, HIGH);
        let uniforms = uniforms(&camera, &ShadowSettings::default(), 720.0);
        let projection = mat4(&uniforms, "gbufferProjection");
        let depth = |distance: f32| project(&projection, [0.0, 0.0, -distance])[2];
        assert_near(&[depth(NEAR), depth(uniforms.far)], &[-1.0, 1.0], 1e-4);
    }

    #[test]
    fn inverses_undo_their_matrices() {
        let mut camera = camera(LOW, HIGH);
        camera.orbit(77.0, 20.0);
        let mut identity = [0.0; 16];
        for i in 0..4 {
            identity[i * 5] = 1.0;
        }
        for fov in [None, Some(90.0)] {
            let shadow = ShadowSettings {
                fov,
                sun_path_rotation: -40.0,
                ..ShadowSettings::default()
            };
            let uniforms = uniforms(&camera, &shadow, 600.0);
            for name in [
                "gbufferModelView",
                "gbufferProjection",
                "shadowModelView",
                "shadowProjection",
            ] {
                let inverse = mat4(&uniforms, &format!("{name}Inverse"));
                let product = multiply4(&inverse, &mat4(&uniforms, name));
                assert_near(&product, &identity, 1e-3);
            }
        }
    }

    #[test]
    fn the_sun_is_overhead_at_noon_and_on_the_horizon_at_vanilla_sunset() {
        let camera = camera(LOW, HIGH);
        let uniforms = uniforms(&camera, &ShadowSettings::default(), 720.0);
        assert_eq!(uniforms.scalar("worldTime"), Some(expr::Value::Int(6000)));
        assert_near(
            &vec3(&uniforms, "sunPosition"),
            &vec3(&uniforms, "upPosition"),
            1e-3,
        );
        assert_near(&[sun_angle(12_785.0)], &[0.5], 1e-4);
    }

    #[test]
    fn shadows_fall_away_from_the_shadow_light() {
        let mut camera = camera(LOW, HIGH);
        camera.orbit(200.0, 10.0);
        let shadow = ShadowSettings {
            sun_path_rotation: -40.0,
            ..ShadowSettings::default()
        };
        for minute in [0.0, 420.0, 720.0, 1000.0, 1300.0] {
            let uniforms = uniforms(&camera, &shadow, minute);
            let light = rotate(
                &mat4(&uniforms, "gbufferModelViewInverse"),
                vec3(&uniforms, "shadowLightPosition"),
            );
            assert!(light[1] > 0.0, "{minute}: light below the horizon");
            let viewed = rotate(&mat4(&uniforms, "shadowModelView"), light);
            assert_near(&viewed, &[0.0, 0.0, CELESTIAL], 1e-3);
        }
    }

    #[test]
    fn the_shadow_map_holds_the_whole_build() {
        // The tower is deeper than the default planes allow and wider than the map of the pack.
        for (low, high) in [(LOW, HIGH), ([-20.0, -200.0, -20.0], [20.0, 200.0, 20.0])] {
            let mut camera = camera(low, high);
            camera.zoom(4.0);
            let shadow = ShadowSettings {
                distance: 64.0,
                sun_path_rotation: 25.0,
                ..ShadowSettings::default()
            };
            for minute in [0.0, 400.0, 720.0, 1000.0] {
                let uniforms = uniforms(&camera, &shadow, minute);
                let matrix = multiply4(
                    &mat4(&uniforms, "shadowProjection"),
                    &mat4(&uniforms, "shadowModelView"),
                );
                let eye = vec3(&uniforms, "cameraPosition");
                let faded = uniforms.shadow.fade_distance * 0.9;
                for point in corners(low, high) {
                    let player = sub3(add3(point, [0.5; 3]), eye);
                    assert!(dot3(player, player).sqrt() < faded, "{point:?} is faded");
                    let clip = project(&matrix, player);
                    assert!(
                        clip.iter().all(|x| x.abs() <= 1.0),
                        "{minute}: {point:?} at {clip:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_lifted_build_is_only_higher_in_the_world() {
        let camera = camera(LOW, HIGH);
        let shadow = ShadowSettings::default();
        let [low, high] = [0, 64].map(|lift| {
            let mut uniforms = StandardUniforms::default();
            uniforms.advance(&FrameInput {
                lift,
                ..input(&camera, &shadow, 600.0)
            });
            uniforms
        });
        let height = |uniforms| vec3(uniforms, "cameraPosition")[1];
        assert_near(&[height(&high) - height(&low)], &[64.0], 1e-3);
        for name in ["gbufferModelView", "shadowModelView", "shadowProjection"] {
            assert_near(&mat4(&high, name), &mat4(&low, name), 1e-3);
        }
    }

    #[test]
    fn previous_values_lag_one_frame() {
        let shadow = ShadowSettings::default();
        let mut camera = camera(LOW, HIGH);
        let mut uniforms = uniforms(&camera, &shadow, 720.0);
        let view = mat4(&uniforms, "gbufferModelView");
        let position = vec3(&uniforms, "cameraPosition");
        assert_eq!(mat4(&uniforms, "gbufferPreviousModelView"), view);
        assert_eq!(vec3(&uniforms, "previousCameraPosition"), position);

        camera.orbit(50.0, 0.0);
        uniforms.advance(&input(&camera, &shadow, 720.0));
        assert_ne!(mat4(&uniforms, "gbufferModelView"), view);
        assert_ne!(vec3(&uniforms, "cameraPosition"), position);
        assert_eq!(mat4(&uniforms, "gbufferPreviousModelView"), view);
        assert_eq!(vec3(&uniforms, "previousCameraPosition"), position);

        uniforms.advance(&input(&camera, &shadow, 720.0));
        assert_eq!(
            vec3(&uniforms, "previousCameraPosition"),
            vec3(&uniforms, "cameraPosition")
        );
    }

    #[test]
    fn blocks_follow_std140() {
        let camera = camera(LOW, HIGH);
        let uniforms = uniforms(&camera, &ShadowSettings::default(), 720.0);
        let (custom, errors) = CustomUniforms::compile([], []);
        assert!(errors.is_empty());
        let layout = [
            ("near", UniformType::Vector(Scalar::Float, 1), 0),
            ("cameraPosition", UniformType::Vector(Scalar::Float, 3), 16),
            ("worldTime", UniformType::Vector(Scalar::Float, 1), 28),
            ("normalMatrix", UniformType::Matrix(3), 32),
            ("gbufferProjection", UniformType::Matrix(4), 80),
            ("hasSkylight", UniformType::Vector(Scalar::Bool, 1), 144),
            ("eyeBrightness", UniformType::Vector(Scalar::Int, 2), 152),
            ("unset", UniformType::Vector(Scalar::Float, 4), 160),
            ("initialised", UniformType::Vector(Scalar::Int, 2), 176),
            ("alphaTestRef", UniformType::Vector(Scalar::Float, 1), 188),
        ]
        .map(|(name, ty, offset)| UniformField {
            name: name.into(),
            ty,
            offset,
            array: None,
            default: (name != "unset").then_some([3.0; 4]),
        });
        let mut bytes = vec![0xff; 300];
        encode(&layout, 192, &uniforms, &custom, Some(0.5), &mut bytes);

        let words = bytes.as_chunks::<4>().0;
        let floats: Vec<f32> = words.iter().copied().map(f32::from_le_bytes).collect();
        assert_eq!(words.len(), 48);
        assert_eq!(floats[..4], [NEAR, 0.0, 0.0, 0.0]);
        assert_eq!(floats[4..7], vec3(&uniforms, "cameraPosition"));
        assert_eq!(floats[7], 6000.0);
        let view = mat4(&uniforms, "gbufferModelView");
        for column in 0..3 {
            let at = 8 + column * 4;
            assert_eq!(floats[at..at + 3], view[column * 4..column * 4 + 3]);
            assert_eq!(floats[at + 3], 0.0);
        }
        assert_eq!(floats[20..36], mat4(&uniforms, "gbufferProjection"));
        assert_eq!(u32::from_le_bytes(words[36]), 1);
        assert_eq!([38, 39].map(|i| i32::from_le_bytes(words[i])), [0, 240]);
        assert_eq!(floats[40..44], [0.0; 4]);
        assert_eq!(
            [44, 45, 46].map(|i| i32::from_le_bytes(words[i])),
            [3, 3, 0]
        );
        assert_eq!(floats[47], 0.5);
    }
}
