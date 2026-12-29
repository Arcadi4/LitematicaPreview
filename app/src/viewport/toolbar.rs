use rune::{El, Tx, icon, row, text};
use rune_kit::{
    Button, ButtonVariant, ControlSize, Divider, IconButton, IconButtonVariant, Kit, Menu,
    MenuItem, Placement,
};

use super::{VIEWPORT, Viewport, ZOOM_STEP, viewport_overlay};
use crate::app::App;
use crate::icons::Icon;
use crate::preferences::Action;
use crate::render::camera::{Camera, Preset};

pub(crate) struct ShaderControls {
    pub control: El,
    pub active: bool,
}

pub(crate) struct Toolbar<'a> {
    pub camera: Option<&'a Camera>,
    pub loaded: bool,
    pub compact: bool,
    pub grid: Option<bool>,
    pub options: El,
    pub textures: El,
    pub shaders: Option<ShaderControls>,
}

impl Toolbar<'_> {
    pub(crate) fn build(self, s: &App, kit: &Kit, layers: &mut Vec<El>) -> El {
        let shortcut = |action| s.preferences.binding(action).label();
        let mut camera = viewport_overlay(kit)
            .key("view-controls")
            .role("group")
            .label(t!("view.camera.controls"))
            .gap(2.0);
        if !(self.compact && kit.touch_controls()) {
            let world = self.camera.is_some_and(Camera::is_world);
            camera = camera_controls(camera, kit, world, shortcut).child(control_divider(kit));
        }
        let camera = camera
            .child(camera_menu(s, kit, layers, &self))
            .child(spectator_button(
                kit,
                self.loaded,
                shortcut(Action::ToggleSpectator),
            ));
        let appearance = viewport_overlay(kit)
            .key("appearance-controls")
            .role("group")
            .label(t!("view.appearance"))
            .gap(2.0)
            .children(self.grid.map(|grid| grid_toggle(kit, grid)))
            .child(self.options)
            .child(control_divider(kit))
            .child(self.textures)
            .children(self.shaders.map(|shaders| shaders.control));
        footer()
            .child(camera)
            .child(rune::el().grow(1.0).inert())
            .child(appearance)
    }
}

fn control_divider(kit: &Kit) -> El {
    Divider::vertical().build(kit).h(14.0).ml(4.0).mr(4.0)
}

fn footer() -> El {
    row().key("preview-footer").center_y().w_full()
}

pub(crate) fn flight_controls(
    kit: &Kit,
    camera: &Camera,
    shortcut: impl Fn(Action) -> String,
    #[cfg(target_arch = "wasm32")] pointer_locked: bool,
) -> El {
    #[cfg(target_arch = "wasm32")]
    let (look, escape) = if pointer_locked {
        ("", t!("view.spectator.release"))
    } else {
        (
            t!("view.spectator.click_to_look"),
            t!("view.spectator.exit"),
        )
    };
    #[cfg(not(target_arch = "wasm32"))]
    let (look, escape) = ("", t!("view.spectator.exit"));
    let binding = |action| {
        let keys = shortcut(action);
        if keys.is_empty() {
            t!("view.spectator.not_bound").to_owned()
        } else {
            keys
        }
    };
    footer().child(
        viewport_overlay(kit)
            .key("flight-controls")
            .shrink()
            .gap(8.0)
            .center_y()
            .child(
                IconButton::new(Icon::Person.glyph())
                    .variant(IconButtonVariant::GhostMuted)
                    .control_size(ControlSize::Small)
                    .label(t!("view.spectator.leave"))
                    .shortcut(shortcut(Action::FlyExit))
                    .on_press(App::toggle_flying)
                    .build(kit)
                    .key("spectator"),
            )
            .child(
                text(t!(
                    "view.spectator.controls",
                    look = look,
                    speed = format_args!("{:.1}", camera.flight_speed()),
                    rise = binding(Action::FlyUp),
                    descend = binding(Action::FlyDown),
                    escape = escape,
                ))
                .wrap()
                .shrink()
                .font(kit.ty.small)
                .color(kit.c.text_base),
            ),
    )
}

fn camera_controls(
    controls: El,
    kit: &Kit,
    world: bool,
    shortcut: impl Fn(Action) -> String,
) -> El {
    let zoom_out = t!("view.camera.zoom_out");
    let zoom_in = t!("view.camera.zoom_in");
    controls
        .child(
            IconButton::new(Icon::FullScreen.glyph())
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .label(if world {
                    t!("view.camera.home")
                } else {
                    t!("view.camera.fit")
                })
                .help(if world {
                    t!("view.camera.home_help")
                } else {
                    t!("view.camera.fit_help")
                })
                .shortcut(shortcut(Action::Fit))
                .on_press(|s: &mut App, tx: &mut Tx| s.fit_camera(tx))
                .build(kit)
                .key("fit"),
        )
        .child(
            IconButton::new(Icon::ZoomOut.glyph())
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .label(zoom_out)
                .help(zoom_out)
                .shortcut(shortcut(Action::ZoomOut))
                .on_press(|s: &mut App, tx: &mut Tx| s.zoom_camera(ZOOM_STEP.recip(), tx))
                .build(kit)
                .key("zoom-out"),
        )
        .child(
            IconButton::new(Icon::ZoomIn.glyph())
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .label(zoom_in)
                .help(zoom_in)
                .shortcut(shortcut(Action::ZoomIn))
                .on_press(|s: &mut App, tx: &mut Tx| s.zoom_camera(ZOOM_STEP, tx))
                .build(kit)
                .key("zoom-in"),
        )
}

fn spectator_button(kit: &Kit, loaded: bool, shortcut: String) -> El {
    IconButton::new(Icon::Person.glyph())
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .label(t!("view.spectator.title"))
        .help(t!("view.spectator.help"))
        .shortcut(shortcut)
        .disabled(!loaded)
        .on_press(App::toggle_flying)
        .build(kit)
        .key("spectator")
}

fn camera_menu(s: &App, kit: &Kit, layers: &mut Vec<El>, toolbar: &Toolbar<'_>) -> El {
    let world = toolbar.camera.is_some_and(Camera::is_world);
    let ortho = toolbar.camera.is_some_and(Camera::is_orthographic);
    let title = t!("view.camera.title");
    let trigger = if toolbar.compact {
        IconButton::new(Icon::Cube.glyph())
            .variant(IconButtonVariant::GhostMuted)
            .control_size(ControlSize::Small)
            .label(title)
            .help(t!("view.camera.choose"))
            .expanded(s.camera_menu.is_open())
            .disabled(!toolbar.loaded)
            .build(kit)
    } else {
        Button::new(title)
            .variant(ButtonVariant::GhostMuted)
            .control_size(ControlSize::Small)
            .icon(Icon::Cube.glyph())
            .trailing(icon(kit.glyph.chevron_up, 12.0).color(kit.c.icon_muted))
            .help(t!("view.camera.choose"))
            .expanded(s.camera_menu.is_open())
            .disabled(!toolbar.loaded)
            .build(kit)
    };
    let mut menu = Menu::new("camera-menu")
        .label(title)
        .placement(Placement::TopStart)
        .boundary(VIEWPORT)
        .trigger(trigger)
        .open_state(&s.camera_menu, |s: &mut App| &mut s.camera_menu);
    if s.camera_menu.is_open() {
        if toolbar.compact && kit.touch_controls() {
            menu = menu.item(
                MenuItem::new(if world {
                    t!("view.camera.home")
                } else {
                    t!("view.camera.fit")
                })
                .key("fit")
                .icon(Icon::FullScreen.glyph())
                .on_select_tx(|s: &mut App, tx| s.fit_camera(tx)),
            );
            for (key, label, glyph, factor) in [
                (
                    "zoom-in",
                    t!("view.camera.zoom_in"),
                    Icon::ZoomIn,
                    ZOOM_STEP,
                ),
                (
                    "zoom-out",
                    t!("view.camera.zoom_out"),
                    Icon::ZoomOut,
                    ZOOM_STEP.recip(),
                ),
            ] {
                menu = menu.item(
                    MenuItem::new(label)
                        .key(key)
                        .icon(glyph.glyph())
                        .close_on_select(false)
                        .on_select_tx(move |s: &mut App, tx| s.zoom_camera(factor, tx)),
                );
            }
            menu = menu.separator();
        }
        menu = menu.group_label(t!("view.camera.angle"));
        for (key, name, preset) in [
            (
                "view-Isometric",
                t!("view.camera.isometric"),
                Preset::Isometric,
            ),
            ("view-Top", t!("view.camera.top"), Preset::Top),
            ("view-Front", t!("view.camera.front"), Preset::Front),
        ] {
            if world && matches!(preset, Preset::Front) {
                continue;
            }
            menu = menu.item(
                MenuItem::new(name)
                    .key(key)
                    .on_select_tx(move |s: &mut App, tx| {
                        let reduced = s.reduced_motion.get();
                        let Some(camera) = s.camera_mut() else {
                            return;
                        };
                        if reduced {
                            camera.preset(preset);
                        } else {
                            camera.animate_preset(preset, tx.clock());
                            tx.wake_after(std::time::Duration::from_millis(16));
                        }
                    }),
            );
        }
        let projection = |name, key, enabled| {
            MenuItem::new(name)
                .key(key)
                .radio(ortho == enabled)
                .on_select(move |s: &mut App| s.set_projection(enabled))
        };
        let mut orthographic =
            projection(t!("view.camera.orthographic"), "view-orthographic", true);
        if toolbar
            .shaders
            .as_ref()
            .is_some_and(|shaders| shaders.active)
        {
            orthographic = orthographic.description(t!("view.camera.built_in_lighting"));
        }
        menu = menu
            .separator()
            .group_label(t!("view.camera.projection"))
            .item(projection(
                t!("view.camera.perspective"),
                "view-perspective",
                false,
            ))
            .item(orthographic);
    }
    menu.build(kit, layers)
}

fn grid_toggle(kit: &Kit, grid: bool) -> El {
    IconButton::new(Icon::Grid.glyph())
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .label(t!("view.grid.title"))
        .help(if grid {
            t!("view.grid.hide")
        } else {
            t!("view.grid.show")
        })
        .pressed(grid)
        .on_press(App::toggle_grid)
        .build(kit)
        .key("toggle-grid")
}
