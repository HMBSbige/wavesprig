use std::path::{Path, PathBuf};

use nsh_base::{
    AlertDialogOptions, ButtonElement, CheckboxElement, RadioGroupElement, alert_dialog, checkbox,
    radio, theme,
};
use nsh_core::{EllipsizeMode, element::Answer, prelude::*};
use wavesprig_control::{Action, CloseState, Command};

use super::{
    Panel, Workspace,
    theme::{
        CONTROL, CONTROL_BOTTOM, CONTROL_HOVER, CONTROL_PRESSED, CONTROL_TOP, DISABLED_ACCENT,
        ON_DISABLED_ACCENT, STRONG, accent, on_accent,
    },
};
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
        .child(view().w(px(160.)).flex_none().child(label))
        .child(view().flex_1().min_w_0().child(value))
}

pub(super) fn field(label: impl Into<SharedString>, value: impl IntoElement) -> View {
    field_row(
        text(label.into()).text_color(theme().muted_foreground),
        value,
    )
    .items_baseline()
}

pub(super) fn glyph(icon: &'static str) -> Text {
    text(icon)
        .font_family("Segoe Fluent Icons")
        .allow_font_scaling(false)
        .text_size(px(16.))
        .line_height(px(16.))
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
        .rounded_sm()
        .shadow_md()
        .child(caption(text(label.into())).text_color(theme.foreground))
}

pub(super) fn clipped(label: impl Into<SharedString>) -> Text {
    let label = label.into();
    text(label.clone())
        .min_w_0()
        .truncate()
        .tooltip(tooltip(label))
}

pub(super) fn path_label(path: &Path) -> Text {
    clipped(path.display().to_string())
        .text_overflow(EllipsizeMode::Middle)
        .text_color(theme().muted_foreground)
}

pub(super) fn page_title(label: Text) -> Text {
    label
        .text_size(px(28.))
        .line_height(px(36.))
        .font_weight(FontWeight::SEMIBOLD)
}

pub(super) fn subtitle(label: impl IntoReactive<SharedString>) -> Text {
    heading(label).text_size(px(20.)).line_height(px(28.))
}

pub(super) fn heading(label: impl IntoReactive<SharedString>) -> Text {
    text(label).font_weight(FontWeight::SEMIBOLD)
}

pub(super) fn caption<T: Styled>(item: T) -> T {
    item.text_size(px(12.)).line_height(px(16.))
}

pub(super) fn hint(label: impl IntoReactive<SharedString>) -> Text {
    caption(text(label)).text_color(theme().muted_foreground)
}

pub(super) fn badge(
    label: impl Into<SharedString>,
    color: impl IntoReactive<AdaptiveColor>,
) -> View {
    let color = color.into_reactive();
    view()
        .rounded_sm()
        .px_2()
        .py(px(2.))
        .bg(color.clone().map(|c| c.opacity(0.1)))
        .child(caption(text(label.into())).text_color(color))
}

pub(super) fn section(title: impl IntoReactive<SharedString>) -> View {
    card().child(heading(title))
}

pub(super) fn subsection(title: impl IntoReactive<SharedString>) -> View {
    col()
        .gap_3()
        .border_t_1()
        .border_color(theme().border)
        .pt_4()
        .child(heading(title))
}

pub(super) fn card() -> View {
    let theme = theme();
    col()
        .gap_3()
        .px_4()
        .py_3()
        .rounded_lg()
        .border_1()
        .border_color(theme.border)
        .bg(theme.card)
}

pub(super) fn notice(color: impl IntoReactive<AdaptiveColor>) -> View {
    let color = color.into_reactive();
    col()
        .p_3()
        .rounded_sm()
        .bg(color.map(|c| c.opacity(0.1)))
        .border_1()
        .border_color(theme().border)
}

fn control<T: ComponentBuilder>(control: T, id: &str) -> T {
    let theme = theme();
    control
        .test_id(id)
        .flex_row()
        .items_center()
        .justify_center()
        .gap_2()
        .min_h(px(32.))
        .rounded_sm()
        .focus_visible(|s| s.ring(px(2.)).ring_color(theme.ring).ring_offset(px(1.)))
}

fn primary<T: Styled>(s: T) -> T {
    s.bg(accent)
        .border_color(AdaptiveColor::TRANSPARENT)
        .text_color(on_accent)
}

fn action_button(id: &str, kind: Kind) -> ButtonElement {
    let theme = theme();
    let button = control(nsh_base::button(), id)
        .px(px(11.))
        .py_1()
        .border_1()
        .disabled_style(|s| match kind {
            Kind::Primary => s.bg(DISABLED_ACCENT).text_color(ON_DISABLED_ACCENT),
            _ => s.opacity(0.45),
        });
    match kind {
        Kind::Normal => button
            .bg(CONTROL)
            .border_color(theme.input)
            .border_t_color(CONTROL_TOP)
            .border_b_color(CONTROL_BOTTOM)
            .hover(|s| s.bg(CONTROL_HOVER))
            .active(|s| s.bg(CONTROL_PRESSED).text_color(theme.muted_foreground)),
        Kind::Quiet => button
            .px_2()
            .border_color(AdaptiveColor::TRANSPARENT)
            .hover(|s| s.bg(theme.accent))
            .active(|s| s.bg(theme.accent.opacity(0.7))),
        Kind::Primary => primary(button)
            .hover(|s| s.bg(|| accent().opacity(0.9)))
            .active(|s| s.bg(|| accent().opacity(0.8))),
        Kind::Danger => {
            let danger = theme.destructive;
            button
                .bg(danger.opacity(0.1))
                .border_color(theme.input)
                .text_color(danger)
                .hover(|s| s.bg(danger.opacity(0.16)))
                .active(|s| s.bg(danger.opacity(0.22)))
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
        .child(text(label).flex_shrink_1().truncate())
}

pub(super) fn icon_button(id: &str, label: String, icon: &'static str) -> ButtonElement {
    action_button(id, Kind::Quiet)
        .accessibility_label(label.clone())
        .size(px(32.))
        .p_0()
        .tooltip(tooltip(label))
        .child(glyph(icon))
}

pub(super) fn list_item(id: &str, selected: impl Fn() -> bool + Copy + 'static) -> ButtonElement {
    let theme = theme();
    nsh_base::button()
        .test_id(id)
        .flex_row()
        .items_center()
        .w_full()
        .gap_3()
        .px_3()
        .py_2()
        .rounded_sm()
        .hover(|s| s.bg(theme.accent))
        .active(|s| s.bg(theme.accent.opacity(0.7)))
        .focus_visible(|s| s.ring_inset().ring(px(2.)).ring_color(theme.ring))
        .selected(selected)
        .selected_style(|s| s.bg(theme.accent))
        .child(when(selected, || {
            view()
                .absolute()
                .left_0()
                .top(relative(0.5))
                .translate_y(relative(-0.5))
                .w(px(3.))
                .h(px(16.))
                .rounded_full()
                .bg(accent)
        }))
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
            .child(text(label).flex_shrink_1().text_center())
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
        .hover(|s| s.bg(theme().accent))
        .disabled_style(|s| s.opacity(0.45))
        .checked(checked)
        .indicator_style(|s| {
            s.size(px(20.))
                .flex_none()
                .justify_center()
                .items_center()
                .border_1()
                .border_color(STRONG)
                .rounded_sm()
                .checked(primary)
        })
        .indicator(
            glyph("\u{e73e}")
                .text_size(px(12.))
                .style_when(move || !checked(), |s| s.opacity(0.)),
        )
        .child(text(label).flex_shrink_1().truncate())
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
        .gap_x_3()
        .gap_y_1()
        .children(
            options
                .into_iter()
                .enumerate()
                .map(|(index, (value, label))| {
                    let label = label.into_reactive();
                    let name = label.clone();
                    let checked = move || selected() == value;
                    control(radio(), &format!("{id}-{index}"))
                        .checked(checked)
                        .accessibility_label(move || Some(name.get()))
                        .hover(|s| s.bg(theme().accent))
                        .child(
                            view()
                                .size(px(20.))
                                .flex_none()
                                .rounded_full()
                                .border_1()
                                .border_color(STRONG)
                                .style_when(checked, |s| {
                                    s.border(px(5.)).border_color(accent).bg(on_accent)
                                }),
                        )
                        .child(text(label).truncate())
                        .on_change(move |_: &bool| change(value))
                }),
        )
}
