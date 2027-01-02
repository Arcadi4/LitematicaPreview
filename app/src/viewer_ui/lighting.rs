//! Lighting controls for the preview and the shader settings page.

use litematica_shaderpack::source::World;
use rune::{Align, El, icon, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, Menu, MenuItem, Placement, Slider};

use crate::app::App;
use crate::preference_controls::{
    SLIDER_WIDTH, TIME_DRAG_STEP, TIME_KEY_STEP, time_label, with_readout, world_time_description,
};
use crate::preferences::{MAX_SHADER_TIME, WorldSettings};
use crate::resources::{DIMENSIONS, dimension_name};
use crate::viewport::{Viewport, viewport_overlay};

#[derive(Clone, Copy)]
pub(crate) enum Clock {
    Shader,
    World,
}

impl Clock {
    pub(crate) fn minute(self, s: &App) -> u32 {
        match self {
            Self::Shader => s.preferences.shader_time,
            Self::World => s.preferences.world.sun_minute,
        }
    }

    fn change(self, s: &mut App, minute: u32, done: bool) {
        let previous = self.minute(s);
        if minute != previous {
            match self {
                Self::Shader => s.preferences.set_shader_time(minute),
                Self::World => s.preferences.world.sun_minute = minute,
            }
            s.refresh_lighting();
        }
        if done {
            // Rune commits the exact starting value on cancellation, even off the drag grid.
            if s.time_start.take().unwrap_or(previous) != minute {
                s.save_preferences();
            }
        } else {
            s.time_start.get_or_insert(previous);
        }
    }

    pub(crate) fn slider(self, s: &App, kit: &Kit, preview_width: Option<f32>) -> El {
        let (first, last, description) = match self {
            Self::Shader => (0, MAX_SHADER_TIME, t!("shaders.time_description")),
            Self::World => (
                WorldSettings::MIN_SUN_MINUTE,
                WorldSettings::MAX_SUN_MINUTE,
                world_time_description(),
            ),
        };
        let minute = self.minute(s);
        let (key, width, size, time) = match preview_width {
            Some(width) => (
                "preview-time",
                width,
                ControlSize::Small,
                format!("{:02}:{:02}", minute / 60, minute % 60),
            ),
            None => (
                "shader-time",
                SLIDER_WIDTH,
                ControlSize::Regular,
                format!("{}:{:02}", minute / 60, minute % 60),
            ),
        };
        let slider = Slider::new(key, minute as f32)
            .range(first as f32..=last as f32)
            .step(TIME_DRAG_STEP as f32)
            .keyboard_step(TIME_KEY_STEP as f32)
            .label(time_label())
            .hide_label()
            .value_text(time.as_str())
            .width(width)
            .control_size(size)
            .on_change(move |s: &mut App, minute, done| self.change(s, minute as u32, done))
            .build(kit)
            .description(description);
        if preview_width.is_none() {
            return with_readout(kit, slider, &time);
        }
        // Switching between clocks must cancel a held drag rather than retarget it.
        row()
            .key(match self {
                Self::Shader => "shader-clock",
                Self::World => "world-clock",
            })
            .gap(6.0)
            .center_y()
            .child(slider)
            .child(
                text(time)
                    .key("readout")
                    .w(40.0)
                    .align(Align::End)
                    .font(kit.ty.small.features("'tnum' 1"))
                    .color(kit.c.text_base)
                    .a11y_hidden(),
            )
    }
}

pub(crate) fn preview_time(s: &App, kit: &Kit, width: f32, dimension: World) -> Option<El> {
    if s.spectator || dimension != World::Overworld {
        return None;
    }
    let clock = if s.world_sun().is_some() {
        Clock::World
    } else if s.pack_lights_view() {
        Clock::Shader
    } else {
        return None;
    };
    Some(
        viewport_overlay(kit)
            .key("time-controls")
            .self_start()
            .child(clock.slider(s, kit, Some(width))),
    )
}

pub(crate) fn dimension_menu(s: &App, kit: &Kit, layers: &mut Vec<El>, current: World) -> El {
    let trigger = Button::new(dimension_name(current))
        .variant(ButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .trailing(icon(kit.glyph.chevron_down, 12.0).color(kit.c.icon_muted))
        .help(t!("view.dimension.choose"))
        .expanded(s.dimension_menu.is_open())
        .build(kit);
    let mut menu = Menu::new("dimension-menu")
        .label(t!("view.dimension.title"))
        .placement(Placement::BottomEnd)
        .trigger(trigger)
        .open_state(&s.dimension_menu, |s: &mut App| &mut s.dimension_menu);
    if s.dimension_menu.is_open() {
        for dimension in DIMENSIONS {
            let key = match dimension {
                World::Overworld => "dimension-overworld",
                World::Nether => "dimension-nether",
                World::End => "dimension-end",
            };
            menu = menu.item(
                MenuItem::new(dimension_name(dimension))
                    .key(key)
                    .radio(dimension == current)
                    .on_select_tx(move |s: &mut App, tx| s.select_dimension(dimension, tx)),
            );
        }
    }
    menu.build(kit, layers)
}

/// Keep appearance options open for multiple changes. Switching preview mode reloads the view.
pub(crate) fn world_options(s: &App, mut menu: Menu, grouped: bool) -> Menu {
    if s.camera().is_some_and(|camera| camera.is_world()) && !s.pack_lights_view() {
        menu = menu.separator().item(
            MenuItem::new(t!("view.options.highlight_cut"))
                .key("highlight-cut")
                .checked(s.preferences.world.highlight_cut)
                .close_on_select(false)
                .on_select(|s: &mut App| {
                    s.edit_preferences(true, |p| p.world.highlight_cut ^= true)
                }),
        );
    }
    if grouped {
        menu = menu.separator().item(
            MenuItem::new(t!("view.options.save_previews"))
                .key("save-previews")
                .checked(s.preferences.world.enabled)
                .on_select(|s: &mut App| {
                    s.edit_preferences(true, |p| p.set_world_enabled(!p.world.enabled))
                }),
        );
    }
    menu
}
