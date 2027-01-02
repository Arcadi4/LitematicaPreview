use std::f32::consts::FRAC_PI_2;

use rune::{El, ScrollSpec, TextStyle, Tx, col, el, icon, row, text};
use rune_kit::{Divider, Kit};

use crate::app::App;
use crate::i18n::date_time;
use crate::ui::icons::Icon;
use crate::ui::motion;
use crate::ui::side_panel::{self, SidePanel};
use litematica_viewer::Details;
use litematica_viewer::materials::number;

const SCROLL: &str = "information-scroll";
const TECHNICAL: &str = "technical-details";

pub(crate) fn panel(s: &App, kit: &Kit) -> Option<El> {
    if !s.information.open {
        return None;
    }
    let details = s.details()?;
    let body = col()
        .key(SCROLL)
        .w_full()
        .shrink()
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(
            col()
                .w_full()
                .px(10.0)
                .py(8.0)
                .gap(8.0)
                .children(identity(kit, details))
                .child(contents(kit, details))
                .child(divider(kit))
                .child(source(kit, details))
                .child(divider(kit))
                .child(technical(kit, details, s.information.technical)),
        );
    Some(
        SidePanel {
            key: "information-panel",
            title: t!("information.title"),
            max_height: 560.0,
            close_key: "close-information",
            close_label: t!("information.close"),
            close: App::close_information,
        }
        .build(kit, None)
        .child(side_panel::divider(kit))
        .child(kit.scroll_bar(body)),
    )
}

fn divider(kit: &Kit) -> El {
    el().px(4.0).child(Divider::horizontal().build(kit))
}

fn action(kit: &Kit, key: &'static str) -> El {
    kit.interactive(row().radius(kit.radius.md))
        .key(key)
        .role("button")
        .focusable(true)
        .press_on_return()
        .focus_ring(2.0, -2.0, kit.c.border_focus)
        .on_focus_change(move |_: &mut App, focused, tx| {
            if focused && tx.by_keys() {
                tx.scroll_into_view_in(SCROLL, key);
            }
        })
        .w_full()
        .min_h(if kit.touch_controls() { 44.0 } else { 26.0 })
        .px(6.0)
        .py(3.0)
        .gap(6.0)
        .center_y()
}

fn copyable(kit: &Kit, key: &'static str, field: &str, value: String, content: El) -> El {
    let label = t!("information.copy", field = field);
    action(kit, key)
        .hover_group()
        .label(&label)
        .help(label)
        .a11y_value(&value)
        .on_press(move |_: &mut App, tx: &mut Tx| {
            App::copy_text(
                tx,
                value.clone(),
                const { litematica_i18n::key("information.copied") },
                |error| t!("information.copy_failed", error = error),
            );
        })
        .child(content.grow(1.0).min_w(0.0).a11y_hidden())
        .child(
            icon(Icon::Copy.glyph(), 14.0)
                .color(kit.c.icon_muted)
                .group_opacity(if kit.touch_controls() { 1.0 } else { 0.0 }, 1.0)
                .a11y_hidden(),
        )
}

fn property(kit: &Kit, key: &'static str, field: &str, value: String) -> El {
    let content = row()
        .center_y()
        .justify_between()
        .flex_wrap()
        .gaps(2.0, 8.0)
        .child(
            text(field)
                .shrink()
                .wrap_anywhere()
                .font(kit.ty.ui)
                .color(kit.c.text_muted),
        )
        .child(
            text(&value)
                .shrink()
                .wrap_anywhere()
                .font(kit.ty.ui.features("'tnum' 1"))
                .color(kit.c.text_base),
        );
    copyable(kit, key, field, value, content)
}

fn identity(kit: &Kit, d: &Details) -> Option<El> {
    let present = |value: &String| !value.trim().is_empty();
    let name = d.name.as_ref().filter(|v| present(v));
    let author = d.author.as_ref().filter(|v| present(v));
    let description = d.description.as_ref().filter(|v| present(v));
    if name.is_none() && author.is_none() && description.is_none() {
        return None;
    }
    let mut section = col().w_full();
    if let Some(name) = name {
        let title = text(name)
            .wrap_anywhere()
            .font(TextStyle {
                size: 17.0,
                weight: 600.0,
                line_height: 22.0,
                ..kit.ty.body_medium
            })
            .color(kit.c.text_base);
        section = section.child(copyable(
            kit,
            "copy-name",
            t!("information.name"),
            name.clone(),
            title,
        ));
    }
    if let Some(author) = author {
        let byline = text(t!("information.by", author = author))
            .wrap_anywhere()
            .font(kit.ty.ui)
            .color(kit.c.text_muted);
        section = section.child(copyable(
            kit,
            "copy-author",
            t!("information.author"),
            author.clone(),
            byline,
        ));
    }
    if let Some(description) = description {
        let notes = text(description)
            .wrap_anywhere()
            .max_lines(8)
            .font(kit.ty.ui)
            .color(kit.c.text_base);
        section = section.child(copyable(
            kit,
            "copy-description",
            t!("information.description"),
            description.clone(),
            notes,
        ));
    }
    Some(section.child(divider(kit).mt(8.0)))
}

pub(crate) fn dimensions([x, y, z]: [i32; 3]) -> String {
    format!("{x} × {y} × {z}")
}

fn contents(kit: &Kit, d: &Details) -> El {
    let label = match d.dimensions {
        None => t!("information.occupied"),
        Some(saved) if saved != d.occupied => t!("information.saved"),
        _ => t!("information.dimensions"),
    };
    let mut section = col().w_full().child(property(
        kit,
        "copy-dimensions",
        label,
        dimensions(d.dimensions()),
    ));
    if d.dimensions() != d.occupied {
        section = section.child(property(
            kit,
            "copy-occupied",
            t!("information.occupied"),
            dimensions(d.occupied),
        ));
    }
    let count = |key, label, n| property(kit, key, label, number(n));
    section
        .child(count("copy-blocks", t!("information.blocks"), d.blocks))
        .children(
            d.block_types
                .map(|n| count("copy-block-types", t!("information.block_types"), n as u64)),
        )
        .child(count(
            "copy-block-entities",
            t!("information.block_entities"),
            d.block_entities,
        ))
        .child(count(
            "copy-entities",
            t!("information.entities"),
            d.entity_count,
        ))
        .children(
            d.region_count
                .map(|n| count("copy-regions", t!("information.regions"), n)),
        )
}

pub(crate) fn byte_size(bytes: u64) -> String {
    if bytes < 1000 {
        return format!("{bytes} B");
    }
    let mut scale = bytes.ilog10() / 3;
    // One decimal place can round up to the next unit.
    if bytes as f64 / 1000_u64.pow(scale) as f64 >= 999.95 {
        scale += 1;
    }
    let unit = ["B", "kB", "MB", "GB", "TB", "PB", "EB"][scale as usize];
    let size = bytes as f64 / 1000_u64.pow(scale) as f64;
    format!("{size:.1} {unit}")
}

fn data_version(kit: &Kit, d: &Details) -> Option<El> {
    d.data_version.map(|n| {
        property(
            kit,
            "copy-data-version",
            t!("information.data_version"),
            n.to_string(),
        )
    })
}

fn source(kit: &Kit, d: &Details) -> El {
    let field = |key, label, value| property(kit, key, label, value);
    let version = match d.minecraft_version() {
        Some(v) => Some(field(
            "copy-minecraft-version",
            t!("information.minecraft_version"),
            v.into(),
        )),
        None => data_version(kit, d),
    };
    let mut section = col().w_full().children(version);
    if !d.format.trim().is_empty() {
        section = section.child(field(
            "copy-format",
            t!("information.format"),
            d.format.clone(),
        ));
    }
    if d.file_bytes > 0 {
        section = section.child(field(
            "copy-file-size",
            t!("information.file_size"),
            byte_size(d.file_bytes),
        ));
    }
    section
        .children(
            d.created_ms
                .and_then(date_time)
                .map(|v| field("copy-created", t!("information.created"), v)),
        )
        .children(
            d.modified_ms
                .and_then(date_time)
                .map(|v| field("copy-modified", t!("information.modified"), v)),
        )
}

fn technical(kit: &Kit, d: &Details, open: bool) -> El {
    let arrow = icon(kit.glyph.caret_right, 14.0)
        .color(kit.c.icon_muted)
        .a11y_hidden();
    let toggle = action(kit, "toggle-technical")
        .label(t!("information.technical"))
        .expanded(open)
        .on_press(|s: &mut App, tx: &mut Tx| {
            s.information.technical = !s.information.technical;
            if s.information.technical {
                tx.scroll_into_view_in(SCROLL, TECHNICAL);
            }
        })
        .child(motion::turn(arrow, if open { FRAC_PI_2 } else { 0.0 }))
        .child(
            text(t!("information.technical"))
                .shrink()
                .wrap()
                .font(kit.ty.ui_medium)
                .color(kit.c.text_base)
                .a11y_hidden(),
        );
    let mut section = col().key(TECHNICAL).w_full().child(toggle);
    if !open {
        return section;
    }
    // Unknown data versions already appear in place of the Minecraft release.
    if d.minecraft_version().is_some() {
        section = section.children(data_version(kit, d));
    }
    if let Some(version) = d.format_version {
        section = section.child(property(
            kit,
            "copy-format-version",
            t!("information.format_version"),
            version.to_string(),
        ));
    }
    let [x, y, z] = d.origin;
    // A sparse schematic's bounding box can be larger than u64::MAX.
    let volume: i128 = d.dimensions().into_iter().map(i128::from).product();
    let volume = u64::try_from(volume)
        .map(number)
        .unwrap_or_else(|_| volume.to_string());
    section
        .child(property(
            kit,
            "copy-origin",
            t!("information.origin"),
            format!("{x}, {y}, {z}"),
        ))
        .child(property(
            kit,
            "copy-volume",
            t!("information.volume"),
            volume,
        ))
        .child(property(
            kit,
            "copy-triangles",
            t!("information.triangles"),
            number(d.triangles),
        ))
        .child(property(
            kit,
            "copy-textures",
            t!("information.textures"),
            number(d.textures.into()),
        ))
        .child(property(
            kit,
            "copy-geometry-size",
            t!("information.geometry_size"),
            byte_size(d.geometry_bytes),
        ))
}

#[cfg(test)]
mod tests {
    use super::{byte_size, date_time};

    #[test]
    fn corrupt_timestamps_are_omitted() {
        for ms in [i64::MIN, -1, 0, 253_402_300_800_000, i64::MAX] {
            assert_eq!(date_time(ms), None, "{ms}");
        }
        for ms in [1, 253_402_300_799_999] {
            assert!(date_time(ms).is_some(), "{ms}");
        }
    }

    #[test]
    fn a_size_that_rounds_to_a_thousand_uses_the_next_unit() {
        assert_eq!(byte_size(999), "999 B");
        assert_eq!(byte_size(999_949), "999.9 kB");
        assert_eq!(byte_size(999_950), "1.0 MB");
        assert_eq!(byte_size(u64::MAX), "18.4 EB");
    }
}
