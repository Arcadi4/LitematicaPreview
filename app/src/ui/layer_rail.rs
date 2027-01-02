use litematica_viewer::{Bounds, Edge, LayerRange, parse_layer};
use rune::{
    Cursor, Drag, El, Key, Live, Phase, TextEdit, TextStyle, Tx, WheelEvent, col, el, row, text,
};
use rune_kit::{Kit, TextInput};

use crate::app::App;
use crate::ui::motion;
use crate::ui::section::{self, Overlay, Rail};
use crate::ui::viewport::{VIEWPORT, vertical_steps};

pub(crate) const RAIL_INSET: f32 = 12.0;
pub(crate) const SECTION_ENTRY: &str = "section-entry";

pub(crate) struct RailInput {
    pub(crate) drag: Option<section::Drag>,
    pub(crate) entry: Option<SectionEntry>,
    hovered: bool,
    focused: bool,
    wheel_accum: f32,
    /// The drawn rect gives drag handlers a stable y mapping.
    rect: Live<[f32; 4]>,
}

impl RailInput {
    pub(crate) fn new() -> Self {
        Self {
            drag: None,
            entry: None,
            hovered: false,
            focused: false,
            wheel_accum: 0.0,
            rect: Live::new([0.0; 4]),
        }
    }

    pub(crate) fn reset(&mut self) {
        self.drag = None;
        self.entry = None;
        self.hovered = false;
        self.focused = false;
        self.wheel_accum = 0.0;
    }
}

/// A layer being typed into the rail's readout.
pub(crate) struct SectionEntry {
    pub edge: Edge,
    pub edit: TextEdit,
    pub invalid: bool,
}

impl App {
    fn section_bounds(&self) -> Option<Bounds> {
        self.rail().map(|rail| rail.bounds)
    }

    pub(crate) fn set_section(&mut self, range: LayerRange) {
        let Some(bounds) = self.section_bounds() else {
            return;
        };
        self.apply_section(bounds.section(range));
    }

    pub(crate) fn reset_section(&mut self) {
        self.apply_section(None);
        self.rail_input.drag = None;
    }

    pub(crate) fn adjust_section_edge(&mut self, edge: Edge, delta: i32) {
        if self.rail().is_some_and(Rail::is_ceiling) {
            self.step_section(delta);
        } else {
            self.move_section_edge(edge, |current, _| current.edge(edge) + delta);
        }
    }

    pub(crate) fn limit_section_edge(&mut self, edge: Edge, to_max: bool) {
        self.move_section_edge(edge, |current, bounds| match (edge, to_max) {
            (Edge::High, true) => bounds.max,
            (Edge::High, false) => current.low,
            (Edge::Low, true) => current.high,
            (Edge::Low, false) => bounds.min,
        });
    }

    pub(crate) fn set_section_edge(&mut self, edge: Edge, value: i32) {
        self.move_section_edge(edge, |_, _| value);
    }

    fn move_section_edge(&mut self, edge: Edge, target: impl FnOnce(LayerRange, Bounds) -> i32) {
        let Some(bounds) = self.section_bounds() else {
            return;
        };
        let current = self.section().unwrap_or_else(|| bounds.all());
        self.set_section(current.with_edge(edge, target(current, bounds), bounds));
    }

    pub(crate) fn edit_section_edge(&mut self, edge: Edge, tx: &mut Tx) {
        let Some(bounds) = self.section_bounds() else {
            return;
        };
        let range = self.section().unwrap_or_else(|| bounds.all());
        self.rail_input.entry = Some(SectionEntry {
            edge,
            edit: TextEdit::new(range.edge(edge).to_string()),
            invalid: false,
        });
        tx.focus_when_shown(SECTION_ENTRY, false);
    }

    pub(crate) fn submit_section_entry(&mut self, tx: &mut Tx) {
        let Some(entry) = &mut self.rail_input.entry else {
            return;
        };
        let Some(layer) = parse_layer(&entry.edit.text) else {
            entry.invalid = true;
            return;
        };
        let edge = entry.edge;
        self.set_section_edge(edge, layer);
        self.close_section_entry(tx);
    }

    pub(crate) fn close_section_entry(&mut self, tx: &mut Tx) {
        self.rail_input.entry = None;
        tx.focus(VIEWPORT, false);
    }

    pub(crate) fn step_section(&mut self, delta: i32) {
        if delta == 0 {
            return;
        }
        let Some(rail) = self.rail() else {
            return;
        };
        self.apply_section(rail.step(self.section(), delta));
    }

    pub(crate) fn section_drag(&mut self, drag: &mut Drag, tx: &mut Tx) {
        let Some(rail) = self.rail() else {
            return;
        };
        let [_, rail_y, _, rail_h] = self.rail_input.rect.get();
        if rail_h <= 0.0 {
            return;
        }
        let y = drag.window_point()[1] - rail_y;
        match drag.phase {
            Phase::Down => {
                if drag.clicks == 2 {
                    self.reset_section();
                } else {
                    let mut state = rail.drag(self.section(), y, rail_h);
                    if let Some(edge) = state.edge() {
                        tx.focus(
                            match edge {
                                Edge::High => "section-high",
                                Edge::Low => "section-low",
                            },
                            false,
                        );
                    }
                    if rail.is_ceiling() {
                        let precise = tx.mods().shift;
                        self.set_section(state.follow(y, precise, rail.bounds, rail_h));
                    }
                    self.rail_input.drag = Some(state);
                }
            }
            Phase::Move => {
                if let Some(state) = &mut self.rail_input.drag {
                    let range = state.follow(y, tx.mods().shift, rail.bounds, rail_h);
                    self.set_section(range);
                }
            }
            Phase::Up => {
                let cancelled = drag.cancelled();
                let restored = self.rail_input.drag.take().and_then(section::Drag::from);
                if cancelled {
                    self.apply_section(restored);
                }
            }
        }
        tx.instant();
    }

    pub(crate) fn section_wheel(&mut self, wheel: &WheelEvent) -> bool {
        if self.section_bounds().is_none() {
            return false;
        }
        let Some(steps) = wheel_steps(wheel, self.scroll_sign(), &mut self.rail_input.wheel_accum)
        else {
            return false;
        };
        self.step_section(steps);
        true
    }
}

fn wheel_steps(wheel: &WheelEvent, sign: i32, accumulated: &mut f32) -> Option<i32> {
    let steps = vertical_steps(wheel, |dy| {
        *accumulated += dy;
        let steps = (*accumulated / 24.0).trunc();
        *accumulated -= steps * 24.0;
        steps
    })?;
    Some(steps.round() as i32 * sign * if wheel.mods.shift { 8 } else { 1 })
}

fn section_handle(kit: &Kit, edge: Edge, top: f32, value: i32, range: LayerRange) -> El {
    let (key, label) = match edge {
        Edge::High => ("section-high", t!("view.layers.top")),
        Edge::Low => ("section-low", t!("view.layers.bottom")),
    };
    el().key(key)
        .absolute(section::TRACK_X - section::CAP_WIDTH * 0.5, top)
        .size(section::CAP_WIDTH, section::CAP_HEIGHT)
        .radius(section::CAP_HEIGHT * 0.5)
        .fill(kit.c.bg_accent)
        .hover(kit.alpha(kit.c.text_base, 0.18))
        .role("slider")
        .label(label)
        .help(label)
        .range_value(
            f64::from(value),
            f64::from(range.low),
            f64::from(range.high),
        )
        .a11y_value(format!("{value}"))
        .focusable(true)
        .focus_ring(3.0, 2.0, kit.c.border_focus)
        .on_key(move |s: &mut App, event, tx| {
            if event.key != Key::Enter {
                return false;
            }
            s.edit_section_edge(edge, tx);
            true
        })
        .on_step(move |s: &mut App, steps, _| s.adjust_section_edge(edge, steps))
        .on_step_limit(move |s: &mut App, to_max, _| s.limit_section_edge(edge, to_max))
        .on_set_value(move |s: &mut App, value, _| s.set_section_edge(edge, value as i32))
}

fn section_picker(kit: &Kit, bounds: Bounds, ruler: section::Ruler) -> El {
    let rows = section::ruler_rows(ruler.centre, bounds);
    let rows = &rows[ruler.trim..rows.len() - ruler.trim];
    let interactive = ruler.readout_top.is_some();
    let width = section::ruler_width(rows);
    let mut picker = col()
        .key("section-ruler")
        .transition(motion::fade())
        .absolute(section::ruler_left(width), ruler.top)
        .w(width)
        .h(ruler.height)
        .padding(section::RULER_PADDING)
        .radius(6.0)
        .fill(kit.c.bg_base)
        .border(1.0, kit.c.border_base);
    for (index, &layer) in rows.iter().enumerate() {
        let current = layer == Some(ruler.centre);
        let key = layer.map_or_else(
            || format!("section-row-{index}"),
            |layer| format!("section-pick-{layer}"),
        );
        let mut item = row()
            .key(key)
            .h(section::RULER_ROW_HEIGHT)
            .w_full()
            .items_center()
            .radius(4.0)
            .fill(if current {
                kit.alpha(kit.c.bg_accent, 0.16)
            } else {
                kit.c.bg_base
            })
            .child(
                text(layer.map_or_else(String::new, |layer| format!("{layer}")))
                    .font(TextStyle {
                        line_height: 16.0,
                        ..kit.ty.small
                    })
                    .color(if current {
                        kit.c.text_base
                    } else {
                        kit.c.text_muted
                    })
                    .a11y_hidden(),
            );
        if let Some(layer) = layer
            && interactive
        {
            item = item
                .hover(kit.alpha(kit.c.bg_accent, 0.14))
                .cursor(Cursor::Pointer)
                .role("button")
                .label(t!("view.layers.show", layer = layer))
                .focusable(true)
                .focus_on_press()
                .on_press(move |s: &mut App, tx: &mut Tx| {
                    s.set_section(LayerRange::new(layer, layer));
                    tx.focus(VIEWPORT, false);
                });
        }
        picker = picker.child(item);
    }
    if !interactive {
        picker = picker.inert();
    }
    picker
}

fn section_number(kit: &Kit, edge: Edge, label: String) -> El {
    let (key, help) = match edge {
        Edge::High => ("section-high-number", t!("view.layers.edit_top")),
        Edge::Low => ("section-low-number", t!("view.layers.edit_bottom")),
    };
    row()
        .key(key)
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .center()
        .radius(5.0)
        .hover(kit.alpha(kit.c.text_base, 0.1))
        .cursor(Cursor::Text)
        .role("button")
        .label(help)
        .help(help)
        .focusable(true)
        .focus_on_press()
        .on_press(move |s: &mut App, tx: &mut Tx| s.edit_section_edge(edge, tx))
        .child(
            text(label)
                .font(TextStyle {
                    line_height: 16.0,
                    ..kit.ty.small
                })
                .color(kit.c.text_base)
                .a11y_hidden(),
        )
}

fn section_entry(kit: &Kit, entry: &SectionEntry) -> El {
    let label = match entry.edge {
        Edge::High => t!("view.layers.top"),
        Edge::Low => t!("view.layers.bottom"),
    };
    let input = TextInput::new(&entry.edit)
        .label(label)
        .plain()
        .text_style(kit.ty.small)
        .height(24.0)
        .width(None)
        .invalid(entry.invalid)
        .select_all_on_focus(true)
        .on_edit_opt(|s: &mut App| s.rail_input.entry.as_mut().map(|entry| &mut entry.edit))
        .on_change(|s: &mut App, _| {
            if let Some(entry) = &mut s.rail_input.entry {
                entry.invalid = false;
            }
        })
        .on_submit(App::submit_section_entry)
        .on_key(|s: &mut App, event, tx| {
            let cancels = matches!(event.key, Key::Escape);
            if cancels {
                s.close_section_entry(tx);
            }
            cancels
        })
        .on_focus_change(|s: &mut App, focused, _| {
            if !focused {
                s.rail_input.entry = None;
            }
        })
        .build(kit)
        .key(SECTION_ENTRY);
    row().grow(1.0).min_w(0.0).h_full().center_y().child(input)
}

fn wheel_layers(s: &mut App, wheel: WheelEvent, _: &mut Tx) -> bool {
    !s.spectator && s.section_wheel(&wheel)
}

fn section_readout(s: &App, kit: &Kit, rail: Rail, range: LayerRange, top: f32) -> El {
    let entry = s.rail_input.entry.as_ref();
    let cell = |edge: Edge, label: String| match entry {
        Some(entry) if entry.edge == edge => section_entry(kit, entry),
        _ => section_number(kit, edge, label),
    };
    let border = match entry {
        Some(entry) if entry.invalid => kit.c.danger.fg,
        Some(_) => kit.c.border_focus,
        None => kit.c.border_base,
    };
    let mut readout = row()
        .key("section-readout")
        .transition(motion::fade())
        .absolute(0.0, top)
        .w(112.0)
        .h(section::READOUT_HEIGHT)
        .center_y()
        .radius(6.0)
        .fill(kit.c.bg_base)
        .on_wheel(wheel_layers)
        .border(1.0, border);
    readout = if rail.is_ceiling() {
        readout.child(cell(Edge::High, format!("Y {}", range.high)))
    } else {
        readout
            .child(cell(Edge::Low, range.low.to_string()))
            .child(
                text("–")
                    .font(kit.ty.small)
                    .color(kit.c.text_muted)
                    .a11y_hidden(),
            )
            .child(cell(Edge::High, range.high.to_string()))
    };
    if s.rail_input.drag.is_some() {
        readout = readout.inert();
    }
    readout
}

/// Backed like the toolbars, because a scene may be as light as the text.
fn section_end_label(kit: &Kit, key: &'static str, top: f32, layer: i32) -> El {
    text(layer.to_string())
        .key(key)
        .absolute(section::TRACK_X + 13.0, top)
        .px(3.0)
        .radius(3.0)
        .fill(kit.alpha(kit.c.bg_base, 0.9))
        .font(TextStyle {
            line_height: 14.0,
            ..kit.ty.small
        })
        .color(kit.c.text_muted)
        .a11y_hidden()
}

pub(crate) fn section_rail(
    s: &App,
    kit: &Kit,
    stage_height: f32,
    top: f32,
    bottom: f32,
) -> Option<El> {
    let rail_h = section::rail_height(stage_height, top, bottom)?;
    let model = s.rail()?;
    let bounds = model.bounds;
    let Bounds { min, max } = bounds;
    let ceiling = model.is_ceiling();
    let section = s.section();
    let range = section.unwrap_or_else(|| bounds.all());
    let band = model.band(range, rail_h);
    let band_x = section::TRACK_X - section::KNOB_WIDTH * 0.5;

    let input = &s.rail_input;
    let touch = kit.touch_controls();
    let mut rail = row()
        .key("section-rail")
        .size(section::RAIL_WIDTH, rail_h)
        .drawn_rect_into(&input.rect)
        .hover_group()
        .role("group")
        .label(if ceiling {
            t!("view.layers.cut")
        } else {
            t!("view.layers.section")
        })
        .on_hover_change(|s: &mut App, hovered, _| s.rail_input.hovered = hovered)
        .on_focus_within_change(move |s: &mut App, focused, tx| {
            s.rail_input.focused = focused && (touch || tx.focus_visible());
        });

    let full = section.is_none();
    rail = rail
        .child(
            el().key("section-band")
                .absolute(band_x, if full { 0.0 } else { band.top })
                .w(section::KNOB_WIDTH)
                .h(if full { rail_h } else { band.height })
                .radius(section::KNOB_WIDTH * 0.5)
                .fill(if full {
                    kit.alpha(kit.c.layer_03, 0.5)
                } else {
                    kit.alpha(kit.c.bg_accent, 0.22)
                })
                .group_opacity(0.75, 1.0)
                .hover(kit.alpha(kit.c.text_base, 0.14))
                .on_hover_change_any(|_, _| {}),
        )
        .child(
            el().key("section-track")
                .absolute(section::TRACK_X - section::TRACK_WIDTH * 0.5, 0.0)
                .w(section::TRACK_WIDTH)
                .h(rail_h)
                .radius(section::TRACK_WIDTH * 0.5)
                .fill(kit.c.layer_03)
                .group_opacity(0.8, 1.0)
                .inert(),
        );

    if let Some(y) = model.marker_y(rail_h) {
        rail = rail.child(
            el().key("section-marker")
                .absolute(section::TRACK_X - section::CAP_WIDTH * 0.5, y - 1.0)
                .w(section::CAP_WIDTH)
                .h(2.0)
                .radius(1.0)
                .fill(kit.c.icon_muted)
                .inert()
                .a11y_hidden(),
        );
    }

    if !full && !ceiling && range.low == range.high {
        rail = rail.child(
            el().key("section-layer-line")
                .absolute(
                    section::TRACK_X - section::CAP_WIDTH * 0.5,
                    band.top + band.height * 0.5 - 0.5,
                )
                .w(section::CAP_WIDTH)
                .h(1.0)
                .fill(kit.c.bg_accent),
        );
    }

    rail = rail.child(section_handle(
        kit,
        Edge::High,
        band.top,
        range.high,
        LayerRange {
            low: range.low,
            high: max,
        },
    ));
    if !ceiling {
        rail = rail.child(section_handle(
            kit,
            Edge::Low,
            band.top + band.height - section::CAP_HEIGHT,
            range.low,
            LayerRange {
                low: min,
                high: range.high,
            },
        ));
    }
    // One layer takes every press, because a press can move a handle under the pointer and a
    // double click only counts on a single element. Its zones only set the cursor.
    let mut press = el()
        .key("section-press")
        .absolute(section::TRACK_X - section::CAP_WIDTH * 0.5, 0.0)
        .size(section::CAP_WIDTH, rail_h)
        .hover_passes_below()
        .help(if ceiling {
            t!("view.layers.cut_help")
        } else {
            t!("view.layers.section_help")
        })
        .cursor(if ceiling {
            Cursor::ResizeRow
        } else {
            Cursor::Grab
        })
        .on_wheel(wheel_layers)
        .on_drag(|s: &mut App, drag, tx| s.section_drag(drag, tx));
    if !ceiling {
        for (key, top) in [
            ("section-press-high", band.top),
            (
                "section-press-low",
                band.top + band.height - section::CAP_HEIGHT,
            ),
        ] {
            press = press.child(
                el().key(key)
                    .absolute(0.0, top)
                    .size(section::CAP_WIDTH, section::CAP_HEIGHT)
                    .hover_passes_below()
                    .cursor(Cursor::ResizeRow),
            );
        }
    }
    rail = rail
        .child(press)
        .child(section_end_label(kit, "section-max-label", 0.0, max))
        .child(section_end_label(
            kit,
            "section-min-label",
            rail_h - 14.0,
            min,
        ));

    let active = input.hovered || input.focused;
    match model.overlay(section, active, input.drag, input.entry.is_some(), rail_h) {
        Some(Overlay::Picker(ruler)) => {
            rail = rail.child(section_picker(kit, bounds, ruler));
            if let Some(top) = ruler.readout_top {
                rail = rail.child(section_readout(s, kit, model, range, top));
            }
        }
        Some(Overlay::Readout(range)) => {
            let height = if ceiling {
                section::CAP_HEIGHT
            } else {
                band.height
            };
            let top = section::readout_top(band.top + height * 0.5, rail_h);
            rail = rail.child(section_readout(s, kit, model, range, top));
        }
        None => {}
    }

    if s.spectator {
        rail = rail.inert();
    }
    Some(
        row()
            .key("section-rail-layer")
            .pin(None, Some(top), Some(0.0), Some(bottom))
            .w(section::RAIL_WIDTH + RAIL_INSET)
            .pr(RAIL_INSET)
            .items_center()
            .justify_end()
            .child(rail),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_notch_without_ticks_moves_one_layer_regardless_of_pixel_delta() {
        let mut accumulated = 0.0;
        let mut wheel = WheelEvent::new(0.0, 200.0).notch(true);
        assert_eq!(wheel_steps(&wheel, 1, &mut accumulated), Some(1));
        assert_eq!(wheel_steps(&wheel, -1, &mut accumulated), Some(-1));
        wheel.dy = 0.0;
        assert_eq!(wheel_steps(&wheel, 1, &mut accumulated), None);
        wheel.unrouted_dy = Some(-100.0);
        wheel.mods.shift = true;
        assert_eq!(wheel_steps(&wheel, 1, &mut accumulated), Some(-8));
        wheel.ticks = Some(-3.0);
        let steps = if cfg!(target_arch = "wasm32") { 8 } else { 24 };
        assert_eq!(wheel_steps(&wheel, -1, &mut accumulated), Some(steps));
    }

    #[test]
    fn only_continuous_motion_contributes_to_partial_layer_steps() {
        let mut accumulated = 0.0;
        let scroll = WheelEvent::new(0.0, 12.0).precise(true);
        assert_eq!(wheel_steps(&scroll, 1, &mut accumulated), Some(0));
        let notch = WheelEvent::new(0.0, -100.0).notch(true);
        assert_eq!(wheel_steps(&notch, 1, &mut accumulated), Some(-1));
        assert_eq!(
            wheel_steps(&scroll.momentum(true), 1, &mut accumulated),
            Some(0)
        );
        assert_eq!(wheel_steps(&scroll, 1, &mut accumulated), Some(1));
    }
}
