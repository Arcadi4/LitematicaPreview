//! Rune's interactive scene and camera controls, shared by both window hosts.

use rune::{
    El, GesturePhase, Key, KeyEvent, Phase, PhysicalInput, PhysicalKeyCode, PointerButton, Tx,
    WheelEvent, col, icon, row, text,
};
use rune_kit::{
    Button, ButtonVariant, ControlSize, Divider, IconButton, IconButtonVariant, Kit, Menu,
    MenuItem, Placement,
};

use crate::app::App;
use crate::icons::Icon;
use crate::layer_rail::RAIL_INSET;
use crate::preferences::{Action, HoldKey, Preferences};
use crate::render::camera::{Camera, Preset};
use crate::section;

pub(crate) const SCENE_EFFECT: u32 = 1;
pub(crate) const VIEWPORT: &str = "schematic-viewport";
pub(crate) const ZOOM_STEP: f32 = 0.88;
pub(crate) const CAPTION_INSET: f32 = 8.0;
pub(crate) const OVERLAY_PADDING: f32 = 4.0;

/// Hosts select the active camera. Streamed terrain can also anchor gestures to a picked point.
pub(crate) trait Viewport {
    fn camera_mut(&mut self) -> Option<&mut Camera>;
    fn preferences(&self) -> &Preferences;
    fn drag_previous(&mut self) -> &mut [f32; 2];
    fn reduced_motion(&self) -> bool;
    fn prepare_orbit(&mut self, fitting: bool);
    fn set_projection(&mut self, orthographic: bool);

    fn fit_camera(&mut self, tx: &mut Tx) {
        self.prepare_orbit(true);
        let reduced = self.reduced_motion();
        let Some(camera) = self.camera_mut() else {
            return;
        };
        if reduced {
            camera.fit();
        } else {
            camera.animate_fit(tx.clock());
            tx.wake_after(std::time::Duration::from_millis(16));
        }
    }

    fn zoom_camera(&mut self, factor: f32, tx: &mut Tx) {
        self.prepare_orbit(false);
        let reduced = self.reduced_motion();
        let Some(camera) = self.camera_mut() else {
            return;
        };
        if reduced {
            camera.zoom(factor);
        } else {
            camera.animate_zoom(factor, tx.clock());
            tx.wake_after(std::time::Duration::from_millis(16));
        }
    }

    fn start_drag(&mut self, point: [f32; 2], _panning: bool) {
        *self.drag_previous() = point;
    }

    fn pan_camera(&mut self, dx: f32, dy: f32) {
        if let Some(camera) = self.camera_mut() {
            camera.pan(dx, dy);
        }
    }

    fn zoom_at(&mut self, point: [f32; 2], factor: f32) {
        if let Some(camera) = self.camera_mut() {
            camera.zoom_at(factor, point, None);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum FlightKey {
    Key(Option<PhysicalKeyCode>),
    Modifier(HoldKey),
}

/// Count discrete notches before applying the control's scale to continuous motion.
/// Consume momentum without stepping, but let horizontal-only events bubble.
pub(crate) fn vertical_steps(wheel: &WheelEvent, points: impl FnOnce(f32) -> f32) -> Option<f32> {
    if wheel.momentum {
        return Some(0.0);
    }
    let dy = wheel.unrouted_dy.unwrap_or(wheel.dy);
    if wheel.ticks.unwrap_or(dy) == 0.0 {
        return None;
    }
    Some(if let Some(ticks) = wheel.ticks {
        // Browsers can report several lines for a single notch (e.g. Firefox's ±3).
        if cfg!(target_arch = "wasm32") && wheel.notch && !wheel.page && ticks.fract() == 0.0 {
            ticks.signum()
        } else {
            ticks
        }
    } else if wheel.notch {
        dy.signum()
    } else {
        points(dy)
    })
}

fn flight_steps(wheel: &WheelEvent) -> f32 {
    vertical_steps(wheel, |dy| dy / 48.0).unwrap_or_default()
}

impl App {
    fn mouse_sign(&self) -> f32 {
        if self.preferences().invert_mouse {
            -1.0
        } else {
            1.0
        }
    }

    /// Rune reports wheel-up as positive, for zooming in and stepping layers up.
    pub(crate) fn scroll_sign(&self) -> i32 {
        if self.preferences().invert_scroll {
            -1
        } else {
            1
        }
    }

    pub(crate) fn drag_camera(&mut self, dx: f32, dy: f32, panning: bool) {
        let sign = self.mouse_sign();
        if panning {
            self.pan_camera(dx * sign, dy * sign);
        } else if let Some(camera) = self.camera_mut() {
            camera.orbit(dx * sign, dy * sign);
        }
    }

    /// Turn the active spectator camera by a mouse-look delta in pixels.
    pub(crate) fn look_camera(&mut self, dx: f32, dy: f32) {
        let sign = self.mouse_sign();
        if let Some(camera) = self.camera_mut() {
            camera.fly_look(dx * sign, dy * sign);
        }
    }

    pub(crate) fn wheel_camera(&mut self, wheel: &WheelEvent) {
        let sign = self.scroll_sign() as f32;
        if self.spectator {
            let steps = flight_steps(wheel);
            if steps != 0.0
                && let Some(camera) = self.camera_mut()
            {
                camera.adjust_speed(steps * sign);
            }
        } else if wheel.touch {
            let point = [wheel.x, wheel.y];
            match wheel.phase {
                GesturePhase::Began => self.start_drag(point, true),
                GesturePhase::Moved => {
                    self.pan_camera(wheel.dx, wheel.dy);
                    *self.drag_previous() = point;
                }
                GesturePhase::Ended => *self.drag_previous() = [0.0; 2],
            }
        } else {
            self.zoom_at([wheel.x, wheel.y], Camera::wheel_factor(-wheel.dy * sign));
        }
    }

    pub(crate) fn release_flight(&mut self, _tx: &mut Tx) {
        if self.spectator {
            self.stop_flying();
            #[cfg(not(target_arch = "wasm32"))]
            _tx.set_pointer_mode(rune::PointerMode::FREE);
        }
    }

    pub(crate) fn poll_flight(&mut self, dt: f64, tx: &mut Tx) -> bool {
        if !self.spectator {
            #[cfg(not(target_arch = "wasm32"))]
            tx.set_pointer_mode(rune::PointerMode::FREE);
            return false;
        }
        let mut changed = false;
        #[cfg(not(target_arch = "wasm32"))]
        {
            tx.set_pointer_mode(rune::PointerMode::locked());
            let [dx, dy] = tx.take_raw_pointer_motion();
            if dx != 0.0 || dy != 0.0 {
                self.look_camera(dx, dy);
                changed = true;
            }
            let _ = tx.take_raw_pointer_buttons();
        }
        if !self.movement.is_empty() || self.camera_mut().is_some_and(|camera| camera.coasting()) {
            use Action::*;
            let held = |action| self.movement.iter().any(|(key, _)| *key == action);
            let axis = |plus, minus| f32::from(held(plus)) - f32::from(held(minus));
            let (forward, right, up) = (
                axis(FlyForward, FlyBackward),
                axis(FlyRight, FlyLeft),
                axis(FlyUp, FlyDown),
            );
            if let Some(camera) = self.camera_mut() {
                camera.fly_move(forward, right, up, dt as f32);
                changed = true;
            }
            tx.wake_after(std::time::Duration::from_millis(16));
        }
        changed
    }

    fn press_flight_key(&mut self, action: Action, key: FlightKey, tx: &mut Tx) {
        if action == Action::FlyExit {
            self.release_flight(tx);
        } else if !tx.key_repeat() {
            if self.movement.is_empty() {
                self.last_poll = Some(tx.clock());
            }
            self.movement.insert((action, key));
        }
    }

    fn flight_chord(
        &mut self,
        event: &KeyEvent,
        physical: Option<PhysicalKeyCode>,
        tx: &mut Tx,
    ) -> bool {
        let Some(action) = self.preferences().flight_action(event, tx) else {
            return false;
        };
        self.press_flight_key(action, FlightKey::Key(physical), tx);
        true
    }

    fn flight_modifier(&mut self, hold: HoldKey, down: bool, tx: &mut Tx) -> bool {
        let Some(action) = self.preferences().flight_modifier(hold) else {
            return false;
        };
        let key = FlightKey::Modifier(hold);
        if down {
            self.press_flight_key(action, key, tx);
            true
        } else {
            self.movement.remove(&(action, key))
        }
    }

    pub(crate) fn flight_input(&mut self, input: &PhysicalInput, tx: &mut Tx) -> bool {
        if !self.spectator {
            return false;
        }
        match input {
            PhysicalInput::FocusLost => {
                self.release_flight(tx);
                true
            }
            PhysicalInput::Modifiers(mods) => {
                // A flags-only change need not have a corresponding modifier key press.
                let mut changed = false;
                for hold in [
                    HoldKey::Control,
                    HoldKey::Shift,
                    HoldKey::Alt,
                    HoldKey::Super,
                ] {
                    let down = hold.held(*mods);
                    let held = self
                        .movement
                        .iter()
                        .any(|&(_, key)| key == FlightKey::Modifier(hold));
                    if held != down {
                        changed |= self.flight_modifier(hold, down, tx);
                        if !self.spectator {
                            break;
                        }
                    }
                }
                changed
            }
            PhysicalInput::Key {
                key,
                pressed: false,
                ..
            } => {
                let before = self.movement.len();
                self.movement
                    .retain(|&(_, held)| held != FlightKey::Key(Some(*key)));
                self.movement.len() != before
            }
            PhysicalInput::Key {
                key: PhysicalKeyCode::Space,
                mods,
                text: None,
                ..
            } => {
                let event = KeyEvent {
                    key: Key::Text(" ".into()),
                    mods: *mods,
                };
                self.flight_chord(&event, Some(PhysicalKeyCode::Space), tx)
            }
            _ => false,
        }
    }

    pub(crate) fn flight_key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        if !self.spectator {
            return false;
        }
        if let Key::Modifier { modifier, pressed } = event.key {
            return HoldKey::from_modifier(modifier).is_some_and(|hold| {
                self.flight_modifier(hold, pressed || hold.held(event.mods), tx)
            });
        }
        self.flight_chord(event, tx.physical_key(), tx)
    }

    pub(crate) fn key_up(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        if let Key::Modifier {
            modifier,
            pressed: false,
        } = event.key
        {
            return HoldKey::from_modifier(modifier).is_some_and(|hold| {
                !hold.held(event.mods) && self.flight_modifier(hold, false, tx)
            });
        }
        let before = self.movement.len();
        let physical = tx.physical_key();
        self.movement
            .retain(|&(action, held)| match (held, physical) {
                (FlightKey::Modifier(_), _) => true,
                (FlightKey::Key(Some(down)), Some(up)) => down != up,
                (FlightKey::Key(_), _) => !self.preferences.matches_release(action, event),
            });
        self.movement.len() != before
    }
}

/// Host shortcuts and text editing get first refusal before camera navigation.
pub(crate) fn key(s: &mut App, event: &KeyEvent, tx: &mut Tx) -> bool {
    use Action::*;
    let bound = |action| s.preferences().matches_binding(action, event, tx);
    if bound(ToggleSpectator) {
        s.toggle_flying(tx);
        return true;
    }
    if bound(Fit) {
        s.fit_camera(tx);
        return true;
    }
    if bound(ZoomIn) || bound(ZoomOut) {
        let factor = if bound(ZoomIn) {
            ZOOM_STEP
        } else {
            ZOOM_STEP.recip()
        };
        s.zoom_camera(factor, tx);
        return true;
    }
    if tx.focused().is_some_and(|key| key != VIEWPORT) {
        return false;
    }
    if bound(LayerUp) || bound(LayerDown) {
        let step = if event.mods.shift { 8 } else { 1 };
        s.step_section(if bound(LayerUp) { step } else { -step });
        return true;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if bound(PreviousFile) {
            return s.browse_step(-1, tx);
        }
        if bound(NextFile) {
            return s.browse_step(1, tx);
        }
    }
    for (action, dx, dy) in [
        (OrbitLeft, -18.0, 0.0),
        (OrbitRight, 18.0, 0.0),
        (OrbitUp, 0.0, -18.0),
        (OrbitDown, 0.0, 18.0),
    ] {
        if bound(action) {
            if let Some(camera) = s.camera_mut() {
                camera.arrow(dx, dy, event.mods.shift);
            }
            return true;
        }
    }
    false
}

pub(crate) fn stage(spectator: bool) -> El {
    let model = rune::effect(SCENE_EFFECT)
        .key(VIEWPORT)
        .label(t!("view.viewport"))
        .role("region")
        .focusable(true)
        // Rune handles Space as focused-control activation before the window's key handler.
        .on_key(App::flight_key)
        .on_physical_input(App::flight_input)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .pointer_buttons([PointerButton::Middle, PointerButton::Secondary])
        .on_drag(|s: &mut App, drag, tx| {
            let now = [drag.x, drag.y];
            let pan = tx.button() == PointerButton::Middle
                || tx.button() == PointerButton::Secondary
                || tx.mods().shift;
            match drag.phase {
                Phase::Down => {
                    s.start_drag(now, pan);
                    tx.focus(VIEWPORT, false);
                }
                Phase::Move => {
                    let [x, y] = *s.drag_previous();
                    if !s.spectator {
                        s.drag_camera(now[0] - x, now[1] - y, pan);
                    } else if cfg!(target_arch = "wasm32") {
                        // Rune suppresses absolute moves while locked. Touch and refused
                        // lock requests keep sending drags instead of relative motion.
                        s.look_camera(now[0] - x, now[1] - y);
                    }
                    *s.drag_previous() = now;
                }
                Phase::Up => *s.drag_previous() = [0.0; 2],
            }
        })
        .on_magnify(|s: &mut App, event, _| {
            if s.spectator {
                return false;
            }
            s.zoom_at([event.x, event.y], (1.0 + event.delta).recip());
            true
        });
    let model = if spectator {
        #[cfg(target_arch = "wasm32")]
        let model = model.pointer_lock(|s: &mut App, [dx, dy], _| s.look_camera(dx, dy));
        #[cfg(not(target_arch = "wasm32"))]
        let model = model.on_pointer_move_local(|s: &mut App, point, tx| {
            if !s.spectator || tx.pointer_mode() != rune::PointerMode::FREE {
                return;
            }
            let now = [point.x, point.y];
            if let Some(last) = s.look_previous.replace(now) {
                s.look_camera(now[0] - last[0], now[1] - last[1]);
            }
        });
        model
    } else {
        model
    };
    col()
        .key("preview-scene")
        .w_full()
        .h_full()
        .min_h(0.0)
        // The viewport and this parent share an origin. Rail controls get first refusal.
        .on_wheel(|s: &mut App, wheel, _| {
            s.wheel_camera(&wheel);
            true
        })
        .child(model)
}

/// Keep the controls beside the scene in the event tree, so scrolling the list
/// (even at either end) never bubbles to the camera's wheel handler.
pub(crate) fn preview(
    scene: El,
    controls: El,
    rail: Option<El>,
    materials: Option<El>,
    footer: El,
) -> El {
    let mut space = col().w_full().h(0.0).grow(1.0).items_start();
    if rail.is_some() {
        space = space.pr(section::RAIL_WIDTH + RAIL_INSET);
    }
    let inset = Some(CAPTION_INSET);
    col()
        .key("preview")
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(scene.children(rail))
        .child(
            controls
                .pin(inset, inset, inset, inset)
                .gap(6.0)
                .child(space.children(materials))
                .child(footer),
        )
}

pub(crate) fn thumbnail(image: &rune::Image, size: f32) -> El {
    rune::el()
        .size(size, size)
        .radius(3.0)
        .pixels_fit(image.pixels(), rune::SurfaceFit::Fill)
}

pub(crate) fn viewport_overlay(kit: &Kit) -> El {
    row()
        .center_y()
        .padding(OVERLAY_PADDING)
        .radius(6.0)
        .fill(kit.alpha(kit.c.bg_base, 0.9))
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flight_notches_ignore_pixel_scale_and_respect_vertical_routing() {
        for dy in [100.0, 200.0] {
            let wheel = WheelEvent::new(0.0, dy).notch(true);
            assert_eq!(flight_steps(&wheel), 1.0);
            assert_eq!(flight_steps(&wheel.ticks(Some(-0.5))), -0.5);
        }
        let horizontal = WheelEvent::new(-200.0, 0.0).notch(true);
        assert_eq!(flight_steps(&horizontal), 0.0);
        assert_eq!(flight_steps(&horizontal.unrouted_dy(Some(-200.0))), -1.0);
    }

    #[test]
    fn continuous_flight_scroll_keeps_fractional_steps_but_not_momentum() {
        let wheel = WheelEvent::new(0.0, -12.0).precise(true);
        assert_eq!(flight_steps(&wheel), -0.25);
        assert_eq!(flight_steps(&wheel.momentum(true)), 0.0);
    }
}
