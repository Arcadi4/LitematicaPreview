use super::scene::ColumnTransition;
use serde::{Deserialize, Serialize};

/// What streamed worlds are drawn against.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WorldBackground {
    /// The app's own surface, transparent in exported images.
    #[default]
    Original,
    /// Clouds overhead and haze below the horizon.
    Sky,
    /// A sky all around, with clouds above and below the terrain.
    FloatingIslands,
}

impl WorldBackground {
    pub const ALL: [Self; 3] = [Self::Original, Self::Sky, Self::FloatingIslands];
}

/// Streaming of a Minecraft world's region directory around the camera.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct WorldSettings {
    pub enabled: bool,
    /// Render radius in 16-block columns around the camera focus.
    pub render_distance: u32,
    pub fog: bool,
    pub background: WorldBackground,
    /// Minute of the day that places the sun.
    pub sun_minute: u32,
    /// Whether ground that a cut goes through gets an even tone and an outline.
    pub highlight_cut: bool,
    pub transition: ColumnTransition,
}

impl Default for WorldSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            render_distance: if cfg!(target_arch = "wasm32") { 8 } else { 24 },
            fog: true,
            background: WorldBackground::default(),
            sun_minute: 14 * 60 + 30,
            highlight_cut: true,
            transition: ColumnTransition::default(),
        }
    }
}

impl WorldSettings {
    /// Blocks covered by one render-distance column.
    pub const COLUMN_BLOCKS: u32 = 16;
    pub const MIN_DISTANCE: u32 = 2;
    pub const MAX_DISTANCE: u32 = 128;
    /// Closer to sunrise and sunset, shadows grow longer than the loaded terrain.
    pub const MIN_SUN_MINUTE: u32 = 7 * 60;
    pub const MAX_SUN_MINUTE: u32 = 17 * 60;

    /// Streaming radius in blocks.
    pub fn block_radius(&self) -> f32 {
        self.render_distance as f32 * Self::COLUMN_BLOCKS as f32
    }

    pub fn sanitized(mut self) -> Self {
        self.render_distance = self
            .render_distance
            .clamp(Self::MIN_DISTANCE, Self::MAX_DISTANCE);
        self.sun_minute = self
            .sun_minute
            .clamp(Self::MIN_SUN_MINUTE, Self::MAX_SUN_MINUTE);
        self
    }
}
