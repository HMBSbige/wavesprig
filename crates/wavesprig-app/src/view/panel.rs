use nsh_base::{dialog, theme};
use nsh_core::prelude::*;
use wavesprig_control::{Action, Command, StreamKey};

use super::{
    Workspace,
    widgets::{Kind, button, col, icon_button, row},
};
use crate::locale::t;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Panel {
    Details,
    Scope,
    Mix,
    Recording,
    Source(StreamKey),
    Stats,
    Confirm(Action),
}

impl Workspace {
    pub(super) fn open(self, panel: Panel) {
        self.panel.set(Some(panel));
    }

    pub(super) fn close_panel(self) {
        self.panel.set(None);
    }

    fn confirm(self, action: Action) -> (String, View) {
        let l = self.locale();
        let (title, impact, confirm) = l.confirmation(action);
        let buttons = row()
            .justify_end()
            .pt_4()
            .child(
                button("cancel", t!(l, "cancel"), Kind::Normal)
                    .on_press(move || self.close_panel()),
            )
            .child(
                self.privileged("confirm", confirm, Kind::Danger, action)
                    .on_press(move || {
                        self.send(Command::Run(action));
                        self.close_panel();
                    }),
            );
        (title, col().child(text(impact)).child(buttons))
    }

    pub(super) fn overlay(self, panel: Panel) -> Dialog {
        let l = self.locale();
        let id = self.selected.get_untracked();
        let (title, contents) = match panel {
            Panel::Confirm(action) => self.confirm(action),
            Panel::Recording => (t!(l, "recorder"), self.recording_options()),
            Panel::Stats => (t!(l, "stream-details"), self.statistics()),
            Panel::Source(key) => (t!(l, "confirm-source"), self.source_panel(key)),
            Panel::Scope => (t!(l, "capture-scope"), self.scope()),
            Panel::Details => (
                t!(l, "device-details"),
                id.map_or_else(view, |id| self.details(id)),
            ),
            Panel::Mix => (
                t!(l, "mix-settings"),
                id.map_or_else(view, |id| self.mix(id)),
            ),
        };
        let confirm = matches!(panel, Panel::Confirm(_));
        let header = row()
            .justify_between()
            .px_5()
            .mb_3()
            .child(
                text(title.clone())
                    .text_size(px(19.))
                    .line_height(px(26.))
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .child(
                icon_button("close-panel", t!(l, "close"), "\u{e711}")
                    .on_press(move || self.close_panel()),
            );
        let theme = theme();
        let content = view()
            .rounded(px(12.))
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .shadow_lg()
            .py_5()
            .border_1()
            .border_color(theme.border)
            .w(px(if confirm { 480. } else { 704. }))
            .max_h_full()
            .child(header)
            .child(scroll().min_h_0().flex_shrink_1().child(contents.px_5()))
            .when(panel == Panel::Mix, |d| {
                d.children(id.map(|id| self.mix_actions(id)))
            });
        dialog()
            .test_id("dialog")
            .label(title)
            .animation(ModalAnimation::None)
            .on_cancel(move || self.close_panel())
            .child(
                view()
                    .size_full()
                    .p_8()
                    .items_center()
                    .justify_center()
                    .child(
                        view()
                            .absolute()
                            .inset_0()
                            .bg(black().alpha(0.4))
                            .focusable(false)
                            .on_press(move || self.close_panel()),
                    )
                    .child(content),
            )
    }
}
