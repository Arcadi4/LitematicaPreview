use rune::{Align, El, GrowthSpec, Key, ScrollSpec, Tx, col, el, icon, row, text};
use rune_kit::{
    Button, ButtonVariant, ControlSize, Divider, IconButton, IconButtonMetrics, IconButtonVariant,
    Kit, Spinner, TextInput,
};

use crate::app::App;
use crate::ui::icons::Icon;
use crate::ui::materials::{Material, Materials};
use crate::ui::viewport;
use litematica_viewer::materials::{Column, number, stacks};

pub(crate) const PANEL_WIDTH: f32 = 332.0;
const SCROLL: &str = "materials-scroll";
const ROW_HEIGHT: f32 = 32.0;
const THUMBNAIL: f32 = 20.0;

#[derive(Clone, Copy)]
struct Widths {
    count: f32,
    stacks: f32,
}

fn column_widths(total: u64) -> Widths {
    // The unfiltered total bounds every row, so sorting and filtering keep columns stable.
    let number_width = |n: u64, digit: f32| {
        let digits = n.max(1).ilog10() + 1;
        digits as f32 * digit + ((digits - 1) / 3) as f32 * 4.0
    };
    // Leave room for the sort chevrons and the stacks remainder (" + 63").
    Widths {
        count: number_width(total, 9.0).max(52.0),
        stacks: (number_width(total / 64, 7.5) + 30.0).max(56.0),
    }
}

fn control_height(kit: &Kit, desktop: f32) -> f32 {
    if kit.touch_controls() { 44.0 } else { desktop }
}

pub(crate) fn block_count(s: &App, kit: &Kit, blocks: String) -> El {
    if !s.materials_available() {
        return row()
            .center_y()
            .px(6.0)
            .h(control_height(kit, IconButtonMetrics::kit(kit).small.size))
            .child(text(blocks).font(kit.ty.small).color(kit.c.text_base))
            .inert();
    }
    let open = s.materials.open;
    let chevron = if open {
        kit.glyph.chevron_up
    } else {
        kit.glyph.chevron_down
    };
    Button::new(blocks.as_str())
        .variant(ButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .trailing_with(move |ink| icon(chevron, 12.0).color(ink))
        .help(t!("view.materials"))
        .expanded(open)
        .press_on_return(true)
        .on_press(App::toggle_materials)
        .build(kit)
        .key("toggle-materials")
        .label(t!("view.materials"))
        .a11y_value(blocks)
        .px(6.0)
}

/// Frame and header of a panel beside the viewport.
pub(crate) struct SidePanel {
    pub key: &'static str,
    pub title: &'static str,
    pub max_height: f32,
    pub close_key: &'static str,
    pub close_label: &'static str,
    pub close: fn(&mut App, &mut Tx) -> bool,
}

impl SidePanel {
    pub(crate) fn build(self, kit: &Kit, detail: Option<String>) -> El {
        let close = self.close;
        let header = row()
            .h(44.0)
            .pl(16.0)
            .pr(10.0)
            .gap(8.0)
            .center_y()
            .child(
                text(self.title)
                    .role("heading")
                    .level(2)
                    .min_w(0.0)
                    .shrink()
                    .truncate()
                    .font(kit.ty.body_medium)
                    .color(kit.c.text_base),
            )
            .children(detail.map(|detail| text(detail).font(kit.ty.small).color(kit.c.text_muted)))
            .child(el().grow(1.0))
            .child(
                IconButton::new(Icon::Dismiss.glyph())
                    .variant(IconButtonVariant::GhostMuted)
                    .control_size(ControlSize::Small)
                    .label(self.close_label)
                    .help(self.close_label)
                    .on_press(move |s: &mut App, tx: &mut Tx| {
                        close(s, tx);
                    })
                    .build(kit)
                    .key(self.close_key),
            );
        col()
            .key(self.key)
            .role("region")
            .label(self.title)
            .w(PANEL_WIDTH)
            .max_w_full()
            .max_h(self.max_height)
            .shrink()
            .min_w(0.0)
            .min_h(0.0)
            .radius(kit.radius.lg)
            .fill(kit.c.bg_base)
            .border(1.0, kit.c.border_base)
            .hit()
            .on_key_preview(move |s: &mut App, event, tx| {
                matches!(event.key, Key::Escape) && close(s, tx)
            })
            .child(header)
    }
}

pub(crate) fn panel(s: &App, kit: &Kit) -> Option<El> {
    if !s.materials.open || !s.materials_available() {
        return None;
    }
    let materials = &s.materials;
    let widths = column_widths(materials.list.total());
    let ready = !materials.loading() && materials.error().is_none();
    let types = ready.then(|| {
        let types = materials.list.types();
        let count = number(types as u64);
        if types == 1 {
            t!("materials.one_type", count = count)
        } else {
            t!("materials.types", count = count)
        }
    });
    let panel = SidePanel {
        key: "materials-panel",
        title: t!("materials.title"),
        max_height: 352.0,
        close_key: "materials-close",
        close_label: t!("materials.close"),
        close: App::close_materials,
    }
    .build(kit, types);
    let touch = kit.touch_controls();
    let body = |body: El| {
        let mut body = body.child(search(materials, kit));
        if ready {
            body = body
                .child(headings(materials, widths, kit))
                .child(divider(kit));
        }
        let rows = list(materials, widths, kit);
        body = body.child(if touch {
            rows
        } else {
            kit.scroll_bar(viewport().child(rows))
        });
        if ready {
            body = body.child(divider(kit)).child(footer(materials, kit));
        }
        body
    };
    Some(if touch {
        panel.child(kit.scroll_bar(body(viewport())))
    } else {
        body(panel)
    })
}

pub(crate) fn divider(kit: &Kit) -> El {
    el().px(14.0).child(Divider::horizontal().build(kit))
}

fn search(materials: &Materials, kit: &Kit) -> El {
    col().px(14.0).child(
        TextInput::new(&materials.search)
            .width(None)
            .height(control_height(kit, 30.0))
            .label(t!("materials.search"))
            .placeholder(t!("materials.search_placeholder"))
            .leading_icon(Icon::Search.glyph())
            .clear_button()
            .clear_button_label(t!("browser.clear_filter"))
            .on_edit(|s: &mut App| &mut s.materials.search)
            .on_change(|s: &mut App, tx| {
                s.materials.filter();
                tx.scroll_to_instant(SCROLL, 0.0, 0.0);
            })
            .build(kit)
            .key("materials-search"),
    )
}

fn columns() -> El {
    row().w_full().px(16.0).gap(6.0).center_y()
}

fn headings(materials: &Materials, widths: Widths, kit: &Kit) -> El {
    let heading = |column, key: &'static str, title: &'static str| {
        let active = materials.list.sort == column;
        let mut cell = match column {
            Column::Material => row().grow(1.0).min_w(0.0),
            Column::Count => row().w(widths.count).justify_end(),
            Column::Stacks => row().w(widths.stacks).justify_end(),
        };
        let color = if active {
            kit.c.text_base
        } else {
            kit.c.text_muted
        };
        cell = cell.child(
            text(title)
                .shrink()
                .truncate()
                .font(kit.ty.text_xsmall_medium)
                .color(color),
        );
        if active {
            let (arrow, direction) = if materials.list.descending {
                (kit.glyph.chevron_down, t!("materials.descending"))
            } else {
                (kit.glyph.chevron_up, t!("materials.ascending"))
            };
            cell = cell
                .description(direction)
                .child(icon(arrow, 12.0).color(color).a11y_hidden());
        }
        kit.interactive(cell.radius(kit.radius.md))
            .key(key)
            .h(control_height(kit, 24.0))
            .center_y()
            .gap(2.0)
            .role("button")
            .label(title)
            .focusable(true)
            .press_on_return()
            .focus_ring(2.0, -2.0, kit.c.border_focus)
            .on_press(move |s: &mut App, tx: &mut Tx| {
                s.materials.sort_by(column);
                tx.scroll_to_instant(SCROLL, 0.0, 0.0);
            })
    };
    columns()
        .h(control_height(kit, 32.0))
        .child(heading(
            Column::Material,
            "materials-sort-name",
            t!("materials.material"),
        ))
        .child(heading(
            Column::Count,
            "materials-sort-count",
            t!("materials.count"),
        ))
        .child(heading(
            Column::Stacks,
            "materials-sort-stacks",
            t!("materials.stacks"),
        ))
}

fn viewport() -> El {
    col()
        .key(SCROLL)
        // A plain hit region passes primary drags through to the camera.
        .focusable(true)
        .hit()
        .w_full()
        .shrink()
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
}

fn list(materials: &Materials, widths: Widths, kit: &Kit) -> El {
    let count = materials.list.rows().len();
    if count == 0 {
        return status(materials, kit);
    }
    let (ui, small, colors) = (kit.ty.ui, kit.ty.small, kit.c);
    col()
        .h(count as f32 * ROW_HEIGHT)
        .key("rows")
        .role("list")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows(
            count,
            ROW_HEIGHT,
            |s: &App, i| material_at(s, i).id.as_str().into(),
            move |s: &App, i| {
                let material = material_at(s, i);
                let thumbnail = match &material.icon {
                    Some(image) => viewport::thumbnail(image, THUMBNAIL),
                    None => icon(Icon::Cube.glyph(), THUMBNAIL).color(colors.icon_muted),
                };
                columns()
                    .role("listitem")
                    .h(ROW_HEIGHT)
                    .hit()
                    .hover(colors.hover)
                    .help_when_descendant_truncated(
                        "name",
                        material.name.as_str(),
                        Some(&material.id),
                    )
                    .child(thumbnail.a11y_hidden())
                    .child(
                        text(material.name.as_str())
                            .key("name")
                            .ml(4.0)
                            .grow(1.0)
                            .min_w(0.0)
                            .truncate()
                            .font(ui)
                            .color(colors.text_base),
                    )
                    .child(
                        text(number(material.count))
                            .w(widths.count)
                            .align(Align::End)
                            .font(ui.features("'tnum' 1"))
                            .color(colors.text_base),
                    )
                    .child(
                        text(stacks(material.count))
                            .w(widths.stacks)
                            .align(Align::End)
                            .font(small.features("'tnum' 1"))
                            .color(colors.text_muted),
                    )
            },
        )
}

fn material_at(s: &App, index: usize) -> &Material {
    s.materials
        .list
        .rows()
        .nth(index)
        .expect("virtual material row")
}

fn status(materials: &Materials, kit: &Kit) -> El {
    let mut status = row().role("status").padding(16.0).gap(8.0).center();
    let message = if materials.loading() {
        status = status.child(Spinner::new().size(14.0).build(kit));
        t!("materials.counting")
    } else if let Some(error) = materials.error() {
        error
    } else if materials.list.types() == 0 {
        t!("materials.empty")
    } else {
        t!("materials.no_matches")
    };
    status.child(
        text(message)
            .shrink()
            .wrap()
            .font(kit.ty.small)
            .color(kit.c.text_muted),
    )
}

fn footer(materials: &Materials, kit: &Kit) -> El {
    let total = materials.list.total();
    let blocks = if total == 1 {
        t!("materials.one_block", count = total)
    } else {
        t!("view.blocks", count = number(total))
    };
    row()
        .h(46.0)
        .pl(16.0)
        .pr(14.0)
        .center_y()
        .child(
            text(blocks)
                .grow(1.0)
                .font(kit.ty.small)
                .color(kit.c.text_muted),
        )
        .child(
            Button::new(t!("materials.copy"))
                .variant(ButtonVariant::Neutral)
                .control_size(ControlSize::Small)
                .icon(Icon::Copy.glyph())
                .help(t!("materials.copy_help"))
                .disabled(materials.list.rows().len() == 0)
                .on_press(|s: &mut App, tx: &mut Tx| {
                    App::copy_text(
                        tx,
                        s.materials.tsv(),
                        const { litematica_i18n::key("materials.copied") },
                        |error| t!("materials.copy_failed", error = error),
                    );
                })
                .build(kit)
                .key("materials-copy"),
        )
}
