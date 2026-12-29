use nsh_base::{ButtonElement, button, theme};
use nsh_core::{platform::clipboard::data_uri, prelude::*};
use wavesprig_control::{Command, EndpointId};

use super::{
    Page, Workspace,
    theme::tone,
    widgets::{clipped, col, glyph, hint, icon_button, row, tooltip},
};
use crate::locale::{Locale, t};

const LOGO: &[u8] = include_bytes!("../../../../assets/icon.png");

impl Workspace {
    pub(super) fn sidebar(self, l: &Locale) -> View {
        let brand = row()
            .px_2()
            .py_3()
            .gap_3()
            .child(image(data_uri("image/png", LOGO)).size(px(34.)))
            .child(
                text("WaveSprig")
                    .text_size(px(20.))
                    .line_height(px(28.))
                    .font_weight(FontWeight::SEMIBOLD),
            );
        let header = row()
            .justify_between()
            .pl_2()
            .child(hint(t!(l, "playback-devices")))
            .child(
                icon_button("refresh", t!(l, "refresh-hint"), "\u{e72c}")
                    .accessibility_label(t!(l, "refresh"))
                    .text_color(theme().muted_foreground)
                    .on_press(move || self.send(Command::Refresh)),
            );
        let devices = each(
            move || {
                self.state
                    .with(|s| s.endpoints.iter().map(|e| e.id).collect::<Vec<_>>())
            },
            |id| *id,
            move |id, _| self.device_link(id.get_untracked()),
        );
        let list = col().gap_1().child(devices).child(when(
            move || self.state.with(|s| !s.loading && s.endpoints.is_empty()),
            move || hint(t!(self.locale(), "no-endpoints")).p_2(),
        ));
        let pages = [
            (Page::Obs, "nav-obs", "\u{e714}", t!(l, "nav-obs")),
            (
                Page::Recovery,
                "nav-recovery",
                "\u{e9d9}",
                t!(l, "nav-recovery"),
            ),
            (
                Page::Settings,
                "nav-settings",
                "\u{e713}",
                t!(l, "nav-settings"),
            ),
        ];
        let footer = col()
            .gap_1()
            .pt_3()
            .border_t_1()
            .border_color(theme().sidebar_border)
            .children(pages.into_iter().map(|(page, id, icon, label)| {
                nav_item(id, move || self.page.get() == page)
                    .accessibility_label(label.clone())
                    .child(glyph(icon))
                    .child(text(label).flex_1())
                    .when(page == Page::Settings, |b| {
                        b.child(when(
                            move || self.state.with(|s| s.update.state.release().is_some()),
                            || view().size(px(8.)).rounded_full().bg(theme().primary),
                        ))
                    })
                    .on_press(move || self.navigate(page))
            }));
        col()
            .flex_none()
            .w(px(236.))
            .p_3()
            .bg(theme().sidebar)
            .text_color(theme().sidebar_foreground)
            .border_r_1()
            .border_color(theme().sidebar_border)
            .child(brand)
            .child(header)
            .child(scroll().flex_1().min_h_0().child(list))
            .child(footer)
    }

    fn device_link(self, id: EndpointId) -> ButtonElement {
        let labels = computed(move || {
            self.state.with(|s| {
                let l = self.locale();
                let e = s.endpoint(id)?;
                let name = l.endpoint_name(e);
                let mut status = l.health_title(&e.health);
                if e.is_default {
                    status = format!("{} · {status}", t!(l, "default"));
                }
                let reason = l.health_reason(&e.health);
                let detail = t!(
                    l,
                    "endpoint-tooltip",
                    name = name.as_str(),
                    title = status.as_str(),
                    reason = reason
                );
                Some((name, status, detail, tone(e.health.tone())))
            })
        });
        nav_item(&id.to_string(), move || {
            self.page.get() == Page::Device && self.selected.get() == Some(id)
        })
        .accessibility_label(move || {
            labels.with(|row| {
                row.as_ref()
                    .map(|(name, status, ..)| format!("{name} · {status}").into())
            })
        })
        .child(glyph("\u{e767}"))
        .child(dynamic(move || {
            labels.get().map(|(name, status, detail, color)| {
                col()
                    .gap_1()
                    .flex_1()
                    .min_w_0()
                    .tooltip(tooltip(detail))
                    .child(clipped(name).font_weight(FontWeight::MEDIUM))
                    .child(
                        row()
                            .gap_1()
                            .child(view().size(px(6.)).rounded_full().bg(color))
                            .child(
                                text(status)
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.))
                                    .line_height(px(17.))
                                    .text_color(theme().muted_foreground),
                            ),
                    )
            })
        }))
        .child(when(
            move || self.state.with(|s| s.recording_endpoint() == Some(id)),
            || view().size(px(9.)).rounded_full().bg(theme().destructive),
        ))
        .on_press(move || {
            self.selected.set(Some(id));
            self.navigate(Page::Device);
        })
    }
}

fn nav_item(id: &str, selected: impl IntoReactive<bool>) -> ButtonElement {
    let theme = theme();
    button()
        .test_id(id)
        .flex_row()
        .items_center()
        .w_full()
        .gap_3()
        .p(px(10.))
        .rounded(px(8.))
        .cursor_pointer()
        .hover(|s| s.bg(theme.sidebar_accent.opacity(0.6)))
        .focus_visible(|s| s.ring_inset().ring(px(2.)).ring_color(theme.sidebar_ring))
        .selected(selected.into_reactive())
        .selected_style(|s| {
            s.bg(theme.sidebar_accent)
                .text_color(theme.sidebar_accent_foreground)
        })
}
