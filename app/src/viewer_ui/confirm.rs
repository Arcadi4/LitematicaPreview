//! A destructive action with Cancel focused by default.

use rune::{El, row};
use rune_kit::{Button, ButtonVariant, Dialog, Kit};

use crate::app::App;

pub(crate) struct Confirm<'a> {
    pub(crate) key: &'static str,
    pub(crate) title: &'a str,
    pub(crate) description: &'a str,
    pub(crate) action: &'a str,
    pub(crate) focus_return: &'a str,
}

impl<'a> Confirm<'a> {
    pub(crate) fn reset(description: &'a str) -> Self {
        Self {
            key: "reset-all",
            title: t!("preferences.reset.title"),
            description,
            action: t!("preferences.reset.confirm"),
            focus_return: "reset-settings",
        }
    }

    pub(crate) fn show(
        self,
        kit: &Kit,
        layers: &mut Vec<El>,
        cancel: fn(&mut App),
        accept: impl Fn(&mut App) + 'static,
    ) {
        let actions = row()
            .justify_end()
            .gap(8.0)
            .child(
                Button::new(t!("view.loading.cancel"))
                    .on_press(cancel)
                    .build(kit)
                    .key("cancel-action")
                    .autofocus(),
            )
            .child(
                Button::new(self.action)
                    .variant(ButtonVariant::Danger)
                    .on_press(accept)
                    .build(kit)
                    .key("confirm-action"),
            );
        Dialog::alert(self.key, self.title)
            .open(true)
            .description(self.description)
            .fit()
            .close_button(false)
            .focus_return(self.focus_return)
            .on_close(cancel)
            .footer(actions)
            .build(kit, layers);
    }
}
