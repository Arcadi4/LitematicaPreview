use rune::{Cx, El, col, row, text};
use rune_kit::{Button, ControlSize, Dialog, IconButton, IconButtonVariant, Kit, Spinner};

use super::{App, Modal};
use crate::modrinth::{Loader, Project};
use crate::ui::icons::Icon;
use crate::ui::motion;
use crate::ui::viewer_ui::confirm::Confirm;
use crate::ui::viewer_ui::recommendations::{self, Entry};

pub(crate) fn dialog(
    s: &App,
    kit: &Kit,
    cx: &Cx<App>,
    loader: Loader,
    delete: Option<&'static Project>,
    layers: &mut Vec<El>,
) {
    let mut list = recommendations::list(
        kit,
        loader,
        cx.window_width() < 520.0,
        |s, error| {
            s.close_modal();
            s.show_error(error, false);
        },
        |project| recommendation(s, kit, loader, project),
    );
    // Mounted whole, the spinners would skip their delay.
    if !s.recommendations.restoring() {
        list = list.mount_whole();
    }
    Dialog::new("recommended-packs", recommendations::title(loader))
        .open(true)
        // During Home animations Rune can leave the lower sibling holding the modal focus trap.
        .modal(delete.is_none())
        .width(560.0)
        .fit()
        .focus_return(match loader {
            Loader::Minecraft => "texture-picker-trigger",
            Loader::Iris => "shader-picker-trigger",
        })
        .on_close(App::close_modal)
        .child(kit.scroll_bar(list.px(16.0).pb(8.0)))
        .footer(recommendations::disclaimer(kit).w_full())
        .build(kit, layers);
    if let Some(project) = delete {
        delete_dialog(kit, project, layers);
    }
}

fn recommendation<'a>(
    s: &'a App,
    kit: &Kit,
    loader: Loader,
    project: &'static Project,
) -> Entry<'a> {
    let ui = &s.recommendations;
    let error = ui
        .error(loader)
        .filter(|(failed, _)| failed.id == project.id);
    let status = if ui.restoring() {
        Spinner::new()
            .size(16.0)
            .build(kit)
            .key("restoring")
            .enter_delay(motion::INDICATOR_DELAY)
            .a11y_hidden()
    } else if ui
        .download(loader)
        .is_some_and(|(p, _, _)| p.id == project.id)
    {
        Spinner::new()
            .size(16.0)
            .color(kit.c.icon_muted)
            .build(kit)
            .key("downloading")
            .enter_delay(motion::INDICATOR_DELAY)
            .role("status")
            .label(t!("packs.download.downloading_name", name = project.title))
    } else if ui.saved(project).is_some() {
        saved_status(s, kit, loader, project)
    } else {
        recommendations::download_button(kit, project, error.is_some(), move |s| {
            s.choose_project(loader, project)
        })
    };
    Entry {
        image: ui.icon(project.id),
        status: status.transition(motion::swap()),
        error: error.map(|(_, error)| recommendations::failure(project, error)),
    }
}

fn saved_status(s: &App, kit: &Kit, loader: Loader, project: &'static Project) -> El {
    let saved = s
        .recommendations
        .saved(project)
        .expect("saved recommendation");
    let deleting = s.recommendations.deleting(project);
    let selected = s.selected_project(project);
    let state = if deleting {
        t!("web_packs.deleting")
    } else if saved.delete_failed {
        t!("web_packs.delete_failed")
    } else if selected {
        t!("web.options.selected")
    } else if saved.persistent {
        t!("web.options.available")
    } else {
        t!("web.options.in_tab")
    };
    let mut actions = row().center_y().gap(4.0).justify_end();
    if !selected {
        actions = actions.child(
            Button::new(t!("web.options.use"))
                .control_size(ControlSize::Large)
                .aria_disabled(deleting)
                .on_press(move |s: &mut App| s.choose_project(loader, project))
                .build(kit)
                .key(format!("use-{}", project.id))
                .label(t!("packs.textures.use", name = project.title)),
        );
    }
    let remove = IconButton::new(Icon::Delete.glyph())
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Large)
        .label(t!("packs.remove", name = project.title))
        .help(t!("web_packs.delete"))
        .aria_disabled(deleting)
        .on_press(move |s: &mut App| {
            if let Some(Modal::Recommended { delete, .. }) = &mut s.modal {
                *delete = Some(project);
            }
        })
        .build(kit)
        .key(format!("delete-{}", project.id));
    let status = text(state).font(kit.ty.caption()).wrap();
    let status = if saved.delete_failed {
        status.role("alert").color(kit.c.danger.fg)
    } else {
        let status = status.role("status").color(kit.c.success.fg);
        if selected {
            status.label(t!("packs.download.selected_name", name = project.title))
        } else {
            status
        }
    };
    col()
        .key("saved")
        .gap(4.0)
        .max_w(114.0)
        .child(status)
        .child(actions.child(remove))
}

fn delete_dialog(kit: &Kit, project: &'static Project, layers: &mut Vec<El>) {
    let cancel = |s: &mut App| {
        if let Some(Modal::Recommended { delete, .. }) = &mut s.modal {
            *delete = None;
        }
    };
    Confirm {
        key: "delete-pack",
        title: &t!("shaders.remove_title", name = project.title),
        description: t!("web_packs.delete_description"),
        action: t!("shaders.remove"),
        focus_return: &format!("delete-{}", project.id),
    }
    .show(kit, layers, cancel, move |s: &mut App| {
        cancel(s);
        s.recommendations
            .delete_confirmed(project, s.wake.as_ref().expect("viewer installed"));
    });
}
