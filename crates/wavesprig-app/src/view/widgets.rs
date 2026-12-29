use std::path::{Path, PathBuf};

use nsh_base::{
    AlertDialogOptions, ButtonElement, CheckboxElement, RadioGroupElement, alert_dialog, checkbox,
    radio, theme,
};
use nsh_core::{EllipsizeMode, element::Answer, prelude::*};
use wavesprig_control::{Action, CloseState, Command};

use super::{Panel, Workspace};
use crate::locale::t;

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Normal,
    Quiet,
    Primary,
    Danger,
}

pub(super) fn row() -> View {
    view().flex_row().items_center().gap_2()
}

pub(super) fn wrap() -> View {
    row().flex_wrap()
}

pub(super) fn col() -> View {
    view().gap_2()
}

pub(super) fn field_row(label: impl IntoElement, value: impl IntoElement) -> View {
    view()
        .flex_row()
        .gap_3()
        .child(view().w(px(150.)).flex_none().child(label))
        .child(view().flex_1().min_w_0().child(value))
}

pub(super) fn field(label: impl Into<SharedString>, value: impl IntoElement) -> View {
    field_row(hint(label.into()), value)
}

pub(super) fn glyph(icon: &'static str) -> Text {
    text(icon)
        .font_family("Segoe Fluent Icons")
        .text_size(px(16.))
        .line_height(px(18.))
        .flex_none()
}

pub(super) fn tooltip(label: impl Into<SharedString>) -> View {
    let theme = theme();
    view()
        .max_w(px(380.))
        .p_2()
        .bg(theme.popover)
        .border_1()
        .border_color(theme.border)
        .rounded_md()
        .shadow_md()
        .child(hint(label.into()).text_color(theme.popover_foreground))
}

pub(super) fn clipped(label: impl Into<SharedString>) -> Text {
    let label = label.into();
    text(label.clone())
        .min_w_0()
        .truncate()
        .tooltip(tooltip(label))
}

pub(super) fn path_label(path: &Path) -> Text {
    clipped(path.display().to_string()).text_overflow(EllipsizeMode::Middle)
}

pub(super) fn heading(label: impl IntoReactive<SharedString>) -> Text {
    text(label)
        .text_size(px(16.))
        .line_height(px(22.))
        .font_weight(FontWeight::SEMIBOLD)
}

pub(super) fn hint(label: impl IntoReactive<SharedString>) -> Text {
    text(label)
        .text_size(px(13.))
        .line_height(px(19.))
        .text_color(theme().muted_foreground)
}

pub(super) fn badge(label: impl Into<SharedString>, color: AdaptiveColor) -> View {
    view()
        .rounded(px(5.))
        .px_2()
        .py(px(1.))
        .bg(color.opacity(0.1))
        .child(
            text(label.into())
                .text_size(px(12.))
                .line_height(px(18.))
                .text_color(color),
        )
}

pub(super) fn section(title: impl IntoReactive<SharedString>) -> View {
    col()
        .gap_3()
        .border_t_1()
        .border_color(theme().border)
        .pt_4()
        .child(heading(title))
}

pub(super) fn notice(color: AdaptiveColor) -> View {
    col()
        .p_3()
        .rounded_md()
        .bg(color.opacity(0.1))
        .border_l(px(2.))
        .border_color(color)
}

fn control<T: ComponentBuilder>(control: T, id: &str) -> T {
    let theme = theme();
    control
        .test_id(id)
        .flex_row()
        .items_center()
        .justify_center()
        .gap_2()
        .text_size(px(13.))
        .line_height(px(19.))
        .py(px(6.))
        .px_3()
        .rounded(px(6.))
        .border_1()
        .border_color(theme.input)
        .cursor_pointer()
        .hover(|s| s.bg(theme.accent))
        .active(|s| s.opacity(0.75))
        .focus_visible(|s| s.ring(px(2.)).ring_color(theme.ring).ring_offset(px(1.)))
        .disabled_style(|s| s.opacity(0.45).cursor(Cursor::Default))
}

fn primary<T: Styled>(s: T) -> T {
    let theme = theme();
    s.bg(theme.primary)
        .border_color(theme.primary)
        .text_color(theme.primary_foreground)
        .font_weight(FontWeight::SEMIBOLD)
}

fn action_button(id: &str, kind: Kind) -> ButtonElement {
    let button = control(nsh_base::button(), id);
    match kind {
        Kind::Normal => button,
        Kind::Quiet => button.px_2().border_color(AdaptiveColor::TRANSPARENT),
        Kind::Primary => primary(button).hover(|s| s.bg(theme().primary).opacity(0.88)),
        Kind::Danger => {
            let danger = theme().destructive;
            button
                .bg(danger.opacity(0.1))
                .border_color(danger.opacity(0.3))
                .text_color(danger)
                .hover(|s| s.bg(danger.opacity(0.2)))
        }
    }
}

pub(super) fn button(
    id: &str,
    label: impl IntoReactive<SharedString>,
    kind: Kind,
) -> ButtonElement {
    let label = label.into_reactive();
    let name = label.clone();
    action_button(id, kind)
        .accessibility_label(move || Some(name.get()))
        .child(text(label).truncate())
}

pub(super) fn icon_button(id: &str, label: String, icon: &'static str) -> ButtonElement {
    action_button(id, Kind::Quiet)
        .accessibility_label(label.clone())
        .size(px(32.))
        .p_0()
        .tooltip(tooltip(label))
        .child(glyph(icon))
}

pub(super) fn select_button(
    id: &str,
    label: impl IntoReactive<SharedString>,
    selected: impl IntoReactive<bool>,
) -> ButtonElement {
    button(id, label, Kind::Normal)
        .selected(selected.into_reactive())
        .selected_style(primary)
}

impl Workspace {
    pub(super) fn browse(
        self,
        path: PathBuf,
        request: impl FnOnce(PathBuf) -> Answer<Result<(), String>>,
    ) {
        if self.state.with_untracked(|s| s.close != CloseState::Open) {
            return;
        }
        let opened = request(path.clone());
        spawn(async move {
            let Err(error) = opened.await else { return };
            let l = self.locale();
            let Some(dialog) = self.error_dialog(t!(l, "open-failed", error = error)) else {
                return;
            };
            let answer = dialog.action("copy", t!(l, "copy-path")).show().await;
            if answer.is_ok_and(|a| a.action.as_deref() == Some("copy")) {
                self.copy_text(path.display().to_string());
            }
        });
    }

    pub(super) fn copy_text(self, text: String) {
        let copied = set_clipboard_text(text);
        spawn(async move {
            if copied.await == ClipboardWrite::Failed {
                self.show_error(t!(self.locale(), "copy-failed")).await;
            }
        });
    }

    fn error_dialog(self, message: String) -> Option<AlertDialogOptions> {
        self.state
            .with_untracked(|s| s.close == CloseState::Open)
            .then(|| {
                alert_dialog()
                    .title("WaveSprig")
                    .description(message)
                    .cancel("close", t!(self.locale(), "close"))
                    .close_on_escape(true)
            })
    }

    pub(super) async fn show_error(self, message: String) {
        if let Some(dialog) = self.error_dialog(message) {
            let _ = dialog.show().await;
        }
    }

    pub(super) fn command(
        self,
        id: &str,
        label: impl IntoReactive<SharedString>,
        kind: Kind,
        command: Command,
    ) -> ButtonElement {
        button(id, label, kind).on_press(move || self.send(command.clone()))
    }

    pub(super) fn panel_button(
        self,
        id: &str,
        label: impl IntoReactive<SharedString>,
        panel: Panel,
    ) -> ButtonElement {
        button(id, label, Kind::Normal).on_press(move || self.open(panel))
    }

    pub(super) fn admin(
        self,
        id: &str,
        label: impl Into<SharedString>,
        kind: Kind,
        action: Action,
    ) -> ButtonElement {
        self.privileged(id, label, kind, action).on_press(move || {
            if action.needs_confirmation() {
                self.open(Panel::Confirm(action));
            } else {
                self.send(Command::Run(action));
            }
        })
    }

    pub(super) fn privileged(
        self,
        id: &str,
        label: impl Into<SharedString>,
        kind: Kind,
        action: Action,
    ) -> ButtonElement {
        let description = t!(self.locale(), "needs-admin");
        let label = label.into();
        action_button(id, kind)
            .accessibility_label(label.clone())
            .accessibility_description(description.clone())
            .tooltip(tooltip(description))
            .disabled(move || !self.state.with(|s| s.can_run(action)))
            .child(glyph("\u{e7ef}"))
            .child(text(label).truncate())
    }
}

pub(super) fn check(
    id: &str,
    label: impl Into<SharedString>,
    checked: impl Fn() -> bool + Copy + 'static,
    change: impl Fn(bool) + Copy + 'static,
) -> CheckboxElement {
    let label = label.into();
    control(checkbox(), id)
        .accessibility_label(label.clone())
        .justify_start()
        .px_2()
        .border_color(AdaptiveColor::TRANSPARENT)
        .checked(checked)
        .indicator_style(move |s| {
            s.size(px(16.))
                .justify_center()
                .items_center()
                .border_1()
                .border_color(theme().muted_foreground)
                .rounded(px(3.))
                .style_when(checked, primary)
        })
        .indicator(
            glyph("\u{e73e}")
                .text_size(px(11.))
                .line_height(px(14.))
                .style_when(move || !checked(), |s| s.opacity(0.)),
        )
        .child(text(label).truncate())
        .on_change(move |next: &bool| change(*next))
}

pub(super) fn radio_group<T: Copy + PartialEq + 'static, L: IntoReactive<SharedString>>(
    id: &str,
    selected: impl Fn() -> T + Copy + 'static,
    options: impl IntoIterator<Item = (T, L)>,
    change: impl Fn(T) + Copy + 'static,
) -> RadioGroupElement {
    nsh_base::radio_group()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_2()
        .children(
            options
                .into_iter()
                .enumerate()
                .map(|(index, (value, label))| {
                    let label = label.into_reactive();
                    let name = label.clone();
                    control(radio(), &format!("{id}-{index}"))
                        .checked(move || selected() == value)
                        .checked_style(primary)
                        .accessibility_label(move || Some(name.get()))
                        .child(text(label).truncate())
                        .on_change(move |_: &bool| change(value))
                }),
        )
}
