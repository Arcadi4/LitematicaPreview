use rune::{Cursor, Drag, El, Key, Phase, TextEdit, TextStyle, Tx, WheelEvent, col, el, row, text};
use rune_kit::{Kit, TextInput};

use crate::app::App;
use crate::section::{self, Bounds, Edge, LayerRange, Overlay, Rail};
use crate::viewport::VIEWPORT;

pub(crate) const RAIL_INSET: f32 = 12.0;
pub(crate) const SECTION_ENTRY: &str = "section-entry";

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
        self.section_drag = None;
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
        self.section_entry = Some(SectionEntry {
            edge,
            edit: TextEdit::new(range.edge(edge).to_string()),
            invalid: false,
        });
        tx.focus_when_shown(SECTION_ENTRY, false);
    }

    pub(crate) fn submit_section_entry(&mut self, tx: &mut Tx) {
        let Some(entry) = &mut self.section_entry else {
            return;
        };
        let Some(layer) = section::parse_layer(&entry.edit.text) else {
            entry.invalid = true;
            return;
        };
        let edge = entry.edge;
        self.set_section_edge(edge, layer);
        self.close_section_entry(tx);
    }

    pub(crate) fn close_section_entry(&mut self, tx: &mut Tx) {
        self.section_entry = None;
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
        let [_, rail_y, _, rail_h] = self.section_rail.get();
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
                    self.section_drag = Some(state);
                }
            }
            Phase::Move => {
                if let Some(state) = &mut self.section_drag {
                    let range = state.follow(y, tx.mods().shift, rail.bounds, rail_h);
                    self.set_section(range);
                }
            }
            Phase::Up => {
                let cancelled = drag.cancelled();
                let restored = self.section_drag.and_then(section::Drag::from);
                self.section_drag = None;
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
        let Some(steps) = wheel_steps(wheel, self.scroll_sign(), &mut self.section_wheel_accum)
        else {
            return false;
        };
        self.step_section(steps);
        true
    }
}

fn wheel_steps(wheel: &WheelEvent, sign: i32, accumulated: &mut f32) -> Option<i32> {
    if wheel.momentum {
        return Some(0);
    }
    let dy = wheel.unrouted_dy.unwrap_or(wheel.dy);
    if wheel.ticks.unwrap_or(dy) == 0.0 {
        return None;
    }
    let steps = if let Some(ticks) = wheel.ticks {
        ticks.round() as i32
    } else if wheel.notch {
        dy.signum() as i32
    } else {
        *accumulated += dy;
        let steps = (*accumulated / 24.0).trunc() as i32;
        *accumulated -= steps as f32 * 24.0;
        steps
    };
    Some(steps * sign * if wheel.mods.shift { 8 } else { 1 })
}

fn section_handle(kit: &Kit, edge: section::Edge, top: f32, value: i32, range: LayerRange) -> El {
    let (key, label) = match edge {
        section::Edge::High => ("section-high", "Top visible layer"),
        section::Edge::Low => ("section-low", "Bottom visible layer"),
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
                .label(format!("Show layer {layer}"))
                .on_press(move |s: &mut App| s.set_section(LayerRange::new(layer, layer)));
        }
        picker = picker.child(item);
    }
    if !interactive {
        picker = picker.inert();
    }
    picker
}

fn section_number(kit: &Kit, edge: section::Edge, label: String) -> El {
    let (key, help) = match edge {
        section::Edge::High => ("section-high-number", "Type the top visible layer"),
        section::Edge::Low => ("section-low-number", "Type the bottom visible layer"),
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
        section::Edge::High => "Top visible layer",
        section::Edge::Low => "Bottom visible layer",
    };
    let input = TextInput::new(&entry.edit)
        .label(label)
        .plain()
        .text_style(kit.ty.small)
        .height(24.0)
        .width(None)
        .invalid(entry.invalid)
        .select_all_on_focus(true)
        .on_edit_opt(|s: &mut App| s.section_entry.as_mut().map(|entry| &mut entry.edit))
        .on_change(|s: &mut App, _| {
            if let Some(entry) = &mut s.section_entry {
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
                s.section_entry = None;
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
    let entry = s.section_entry.as_ref();
    let cell = |edge: section::Edge, label: String| match entry {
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
        .absolute(0.0, top)
        .w(112.0)
        .h(section::READOUT_HEIGHT)
        .center_y()
        .radius(6.0)
        .fill(kit.c.bg_base)
        .on_wheel(wheel_layers)
        .border(1.0, border);
    readout = if rail.is_ceiling() {
        readout.child(cell(section::Edge::High, format!("Y {}", range.high)))
    } else {
        readout
            .child(cell(section::Edge::Low, range.low.to_string()))
            .child(
                text("–")
                    .font(kit.ty.small)
                    .color(kit.c.text_muted)
                    .a11y_hidden(),
            )
            .child(cell(section::Edge::High, range.high.to_string()))
    };
    if s.section_drag.is_some() {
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

    let mut rail = row()
        .key("section-rail")
        .size(section::RAIL_WIDTH, rail_h)
        .drawn_rect_into(&s.section_rail)
        .hover_group()
        .role("group")
        .label(if ceiling {
            "Layer cut"
        } else {
            "Layer section"
        })
        .on_hover_change(|s: &mut App, hovered, _| s.section_hover = hovered);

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
        section::Edge::High,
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
            section::Edge::Low,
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
            "Drag or click to hide everything above a layer. Drags stick to the line, which marks the highest loaded layer. Hold Shift to drag slowly, or click the number to type a layer. Scroll to step. Double-click to show every layer."
        } else {
            "Drag the top or bottom edge to show a layer range. Hold Shift to drag slowly, or click a number to type a layer. Scroll to step. Double-click to show every layer."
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

    let editing = s.section_entry.is_some();
    match model.overlay(section, s.section_hover, s.section_drag, editing, rail_h) {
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
        let mut wheel = WheelEvent::new(0.0, 100.0).notch(true);
        assert_eq!(wheel_steps(&wheel, 1, &mut accumulated), Some(1));
        assert_eq!(wheel_steps(&wheel, -1, &mut accumulated), Some(-1));
        wheel.dy = 0.0;
        assert_eq!(wheel_steps(&wheel, 1, &mut accumulated), None);
        wheel.unrouted_dy = Some(-100.0);
        wheel.mods.shift = true;
        assert_eq!(wheel_steps(&wheel, 1, &mut accumulated), Some(-8));
        wheel.ticks = Some(-2.0);
        assert_eq!(wheel_steps(&wheel, -1, &mut accumulated), Some(16));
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
