use rune::{Cx, El, Tx};
use rune_kit::{Kit, Toast};

use super::window_sidebar;
use crate::app::{App, Page};
use crate::desktop::{preferences_ui, update};
use crate::ui::viewer_ui::{toast_entry, toast_region, toast_right};

fn dismiss_update(s: &mut App) {
    if let update::State::Available(release) = &s.update_state {
        s.dismissed_update = Some(release.version.clone());
    }
}

pub(super) fn toasts(s: &App, cx: &Cx<App>, kit: &Kit) -> El {
    let (mut right, mut bottom, mut width) = (32.0, 48.0, 320.0_f32);
    if s.page == Page::Viewer && s.active.is_some() {
        right = toast_right(cx, 32.0);
        bottom = 56.0;
        width = width.min(cx.window_width() - window_sidebar(s, cx).shown_width() - right - 8.0);
    }
    let mut region = toast_region(right, bottom, width);
    if s.page == Page::Viewer && s.optimizing_textures() {
        region = region.toast(toast_entry(
            Toast::new("optimizing-textures", t!("packs.optimizing_textures"))
                .width(width)
                .wrap_title(true)
                .build(kit),
        ));
    }
    if let Some(notice) = s.notice_text() {
        region = region.toast(toast_entry(
            Toast::new("notice", notice)
                .width(width)
                .wrap_title(true)
                .on_close(|s: &mut App| s.dismiss_notice())
                .build(kit),
        ));
    }
    if s.page == Page::Viewer && s.source_changed {
        region = region.toast(toast_entry(
            Toast::new("source-changed", t!("view.toast.source_changed"))
                .width(width)
                .action(
                    kit,
                    t!("view.toast.reload"),
                    true,
                    |s: &mut App, _: &mut Tx| {
                        s.reload_source();
                    },
                )
                .on_close(|s: &mut App| s.source_changed = false)
                .build(kit),
        ));
    }
    if s.page == Page::Viewer
        && let update::State::Available(release) = &s.update_state
        && s.dismissed_update.as_ref() != Some(&release.version)
        && s.preferences.auto_update
    {
        region = region.toast(toast_entry(
            Toast::new("update-available", t!("view.toast.update_available"))
                .width(width)
                .on_close(dismiss_update)
                .action(
                    kit,
                    t!("view.toast.view_update"),
                    true,
                    |s: &mut App, _: &mut Tx| {
                        dismiss_update(s);
                        s.preferences_section = preferences_ui::PreferencesSection::Updates;
                        s.open_page(Page::Preferences);
                    },
                )
                .build(kit),
        ));
    }
    region.build(kit).instant_changes()
}
