use std::cell::OnceCell;

use rune::{El, col, el, icon, memo, text};
use rune_kit::{
    Button, ButtonVariant, Combobox, ComboboxOption, ComboboxState, ControlSize, IconButton,
    IconButtonVariant, Kit, PopupRowMetrics,
};

use crate::app::App;
use crate::icons::Icon;
use crate::preferences::Action;
use crate::viewport::viewport_overlay;

#[derive(Default)]
pub(crate) struct Picker {
    state: ComboboxState,
    options: OnceCell<Vec<ComboboxOption>>,
}

impl Picker {
    pub(crate) fn close(&mut self) {
        self.state.close();
        self.options.take();
    }
}

fn option(s: &App, row: usize) -> ComboboxOption {
    let (mut label, path) = s.row_label(row);
    // A custom row exposes only its label to assistive technology.
    if !path.is_empty() {
        label.reserve(1 + path.len());
        label.push('\n');
        label.push_str(&path);
    }
    ComboboxOption::new(row.to_string(), label)
}

pub(crate) fn collection(s: &App, kit: &Kit, layers: &mut Vec<El>) -> Option<El> {
    let (current, count) = s.position()?;
    let title = t!("web.collection");
    let position = format!("{} / {count}", current + 1);
    let trigger = Button::new(&position)
        .variant(ButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .trailing(icon(kit.glyph.chevron_down, 12.0).color(kit.c.icon_muted))
        .help(title)
        .build(kit)
        .label(title)
        .a11y_value(position);
    let state = &s.picker.state;
    let current = current.to_string();
    let combo = |options: &[ComboboxOption]| {
        Combobox::new("collection", state, options, |s: &mut App| {
            &mut s.picker.state
        })
        .label(title)
        .current(Some(&current))
    };
    if state.is_open() {
        // Combobox copies its slice. Keep that work out of unrelated viewport frames.
        let version = (
            state.search(),
            state.active(),
            &current,
            title,
            kit.dark,
            kit.touch_controls(),
        );
        layers.push(memo("collection-popup", version, || {
            let options = s
                .picker
                .options
                .get_or_init(|| (0..count).map(|row| option(s, row)).collect());
            let mut popup = Vec::new();
            let mut kit = kit.clone();
            let height = if kit.touch_controls() { 52.0 } else { 44.0 };
            kit.metrics.popup_row = Some(PopupRowMetrics {
                height,
                ..PopupRowMetrics::kit(&kit)
            });
            let (ty, colors) = (kit.ty, kit.c);
            let width = memo::window_width().map_or(400.0, |w| (w - 24.0).clamp(0.0, 400.0));
            combo(options)
                .menu_width(width)
                .max_height(6.0 * height)
                .search_label(t!("browser.filter_help"))
                .search_placeholder(t!("browser.filter_help"))
                .empty_message(t!("browser.no_matches"))
                .render_option(move |option, _| {
                    let mut lines = option.label.lines();
                    col()
                        .min_w(0.0)
                        .child(
                            text(lines.next().unwrap_or_default())
                                .font(ty.body_medium)
                                .color(colors.text_base)
                                .truncate_middle(),
                        )
                        .children(lines.next().map(|path| {
                            text(path)
                                .font(ty.text_xsmall)
                                .color(colors.text_muted)
                                .truncate_middle()
                        }))
                })
                .on_choose(|s, id, _| s.select_row(id.parse().expect("collection row index")))
                .build_overlay(&kit, &mut popup);
            el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .children(popup)
                .on_unmount(|s: &mut App, _| {
                    if !s.picker.state.is_open() {
                        s.picker.options.take();
                    }
                })
        }));
    }
    let arrow = |glyph, action: Action, delta| {
        IconButton::new(glyph)
            .variant(IconButtonVariant::GhostMuted)
            .control_size(ControlSize::Small)
            .label(action.title())
            .help(action.title())
            .shortcut(s.preferences.binding(action).label())
            .on_press(move |s: &mut App| {
                s.step_file(delta);
            })
            .build(kit)
            .key(format!("step-{delta}"))
    };
    Some(
        viewport_overlay(kit)
            .key("navigation")
            .child(arrow(Icon::Back.glyph(), Action::PreviousFile, -1))
            .child(combo(&[]).trigger(trigger).build_trigger(kit))
            .child(arrow(Icon::Forward.glyph(), Action::NextFile, 1)),
    )
}
