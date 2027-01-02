use rune::{El, ScrollSpec, Tx, col, icon, row, text};
use rune_kit::{Button, ControlSize, IconButton, IconButtonVariant, Kit};

use crate::app::App;
use crate::modrinth::{Loader, Project};
use crate::ui::icons::Icon;
use crate::ui::motion;

pub(crate) const PACK_ICON: f32 = 40.0;
const TOUCH: bool = cfg!(target_arch = "wasm32");
const ACTION_WIDTH: f32 = if TOUCH { 114.0 } else { 104.0 };
const CONTROL_SIZE: ControlSize = if TOUCH {
    ControlSize::Large
} else {
    ControlSize::Small
};

pub(crate) struct Entry<'a> {
    pub(crate) image: Option<&'a rune::Image>,
    pub(crate) status: El,
    pub(crate) error: Option<String>,
}

pub(crate) fn failure(project: &Project, error: impl std::fmt::Display) -> String {
    t!("packs.error.not_added", name = project.title, error = error)
}

pub(crate) fn title(loader: Loader) -> &'static str {
    match loader {
        Loader::Minecraft => t!("packs.recommended.textures"),
        Loader::Iris => t!("packs.recommended.shaders"),
    }
}

pub(crate) fn disclaimer(kit: &Kit) -> El {
    text(t!("packs.recommended.disclaimer"))
        .font(kit.ty.caption())
        .color(kit.c.text_muted)
        .wrap()
}

pub(crate) fn list<'a>(
    kit: &Kit,
    loader: Loader,
    compact: bool,
    show_error: fn(&mut App, String),
    entry: impl Fn(&'static Project) -> Entry<'a>,
) -> El {
    let mut list = col()
        .key("recommended-list")
        .mount_whole()
        .w_full()
        .shrink()
        .min_h(0.0)
        // Keep the scroll bar clear of the buttons and their focus rings.
        .pr(12.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    for (heading, projects) in loader.sections() {
        if let Some(heading) = heading {
            list = list.child(
                text(heading())
                    .role("heading")
                    .level(3)
                    .pt(8.0)
                    .font(kit.ty.small_medium)
                    .color(kit.c.text_muted),
            );
        }
        list = list.children(
            projects
                .iter()
                .map(|project| project_row(kit, project, entry(project), compact, show_error)),
        );
    }
    list
}

fn pack_icon(kit: &Kit, image: Option<&rune::Image>) -> El {
    let tile = || {
        row()
            .size(PACK_ICON, PACK_ICON)
            .center()
            .radius(kit.radius.md)
    };
    let picture = match image.filter(|image| image.error().is_none()) {
        Some(image) => tile()
            .key("picture")
            .pixels_fit(image.pixels(), rune::SurfaceFit::Fit),
        None => tile()
            .key("placeholder")
            .fill(kit.c.layer_01)
            .child(icon(Icon::BoxMultiple.glyph(), 20.0).color(kit.c.icon_muted)),
    };
    tile()
        .key("icon")
        .a11y_hidden()
        .child(picture.transition(motion::fade()))
}

pub(crate) fn download_button(
    kit: &Kit,
    project: &'static Project,
    retry: bool,
    download: impl Fn(&mut App) + 'static,
) -> El {
    let (action, label) = if retry {
        (
            t!("packs.download.retry"),
            t!("packs.download.retry_name", name = project.title),
        )
    } else {
        (
            t!("packs.download.button"),
            t!("packs.download.name", name = project.title),
        )
    };
    let button = Button::new(action)
        .control_size(CONTROL_SIZE)
        .on_press(download);
    let button = if TOUCH {
        button
            .icon(Icon::ArrowDownload.glyph())
            .build(kit)
            .min_w(ACTION_WIDTH)
    } else {
        button.build(kit)
    };
    button.key(format!("download-{}", project.id)).label(label)
}

fn project_row(
    kit: &Kit,
    project: &'static Project,
    entry: Entry<'_>,
    compact: bool,
    show_error: fn(&mut App, String),
) -> El {
    let details = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(2.0)
        .child(
            text(project.title)
                .font(kit.ty.ui_medium)
                .color(kit.c.text_base)
                .wrap(),
        )
        .child(
            text((project.about)())
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .wrap(),
        )
        .child(
            text(format!("{} · {}", project.author, project.license))
                .font(kit.ty.caption())
                .color(kit.c.text_faint)
                .wrap(),
        )
        .children(entry.error.map(|error| {
            text(error)
                .key("error")
                .transition(motion::fade())
                .role("alert")
                .font(kit.ty.caption())
                .color(kit.c.danger.fg)
                .wrap_anywhere()
        }));
    let page = IconButton::new(Icon::Globe.glyph())
        .variant(IconButtonVariant::GhostMuted)
        .control_size(CONTROL_SIZE)
        .label(t!("packs.recommended.open_name", name = project.title))
        .help(t!("packs.recommended.open"))
        .on_press(move |s: &mut App, tx: &mut Tx| {
            if let Err(error) = tx.open_url(&project.page()) {
                show_error(s, error.to_string());
            }
        })
        .build(kit)
        .key("page");
    let item = row()
        .key(format!("recommended-{}", project.id))
        .w_full()
        .py(8.0)
        .gap(12.0)
        .child(pack_icon(kit, entry.image));
    let status = row()
        .w(ACTION_WIDTH)
        .justify_end()
        .center_y()
        .child(entry.status);
    if compact {
        let actions = row()
            .w_full()
            .pt(6.0)
            .gap(8.0)
            .center_y()
            .justify_end()
            .child(page)
            .child(status);
        item.items_start().child(details.child(actions))
    } else {
        item.center_y().child(details).child(page).child(status)
    }
}
