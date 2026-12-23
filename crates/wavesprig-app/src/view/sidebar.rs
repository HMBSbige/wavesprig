use eframe::egui::{
    self, Align2, ComboBox, FontId, Image, RichText, ScrollArea, Stroke, Ui, Vec2, pos2, vec2,
};
use wavesprig_control::{Command, EndpointState, Snapshot};

use super::theme::Palette;
use super::widgets::{elided, nav_row};
use super::{Page, Tab, UiState};
use crate::locale::{Language, Locale, t};
use crate::logo;

pub(super) fn show(
    ui: &mut Ui,
    snapshot: &Snapshot,
    state: &mut UiState,
    locale: &mut Locale,
    out: &mut Vec<Command>,
) {
    let p = Palette::of(ui);
    let l = &*locale;
    ui.horizontal(|ui| {
        ui.add(Image::from_texture(&logo::texture(ui.ctx())).fit_to_exact_size(Vec2::splat(30.0)));
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.label(RichText::new("WaveSprig").strong().size(17.0));
            ui.label(RichText::new(t!(l, "tagline")).small().color(p.weak));
        });
    });
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(t!(l, "playback-devices"))
                .small()
                .strong()
                .color(p.weak),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .small_button(t!(l, "refresh"))
                .on_hover_text(t!(l, "refresh-hint"))
                .clicked()
            {
                out.push(Command::Refresh);
            }
        });
    });

    let footer = 172.0;
    ScrollArea::vertical()
        .max_height((ui.available_height() - footer).max(80.0))
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            if snapshot.loading {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new());
                    ui.label(RichText::new(t!(l, "loading-short")).color(p.weak));
                });
            }
            for endpoint in snapshot.endpoints.iter() {
                let selected =
                    state.selected == Some(endpoint.id) && matches!(state.page, Page::Endpoint(_));
                let health = &endpoint.health;
                let tone = p.tone(health.tone());
                let available = endpoint.state == Some(EndpointState::Active);
                let name = l.endpoint_name(endpoint);
                let title = l.health_title(health);
                let response = nav_row(ui, selected, 62.0, &name, |painter, rect, p| {
                    let name_color = if available { p.strong } else { p.weak };
                    let mut width = rect.width();
                    if endpoint.is_default {
                        let tag = painter.layout_no_wrap(
                            t!(l, "default"),
                            FontId::proportional(11.0),
                            p.accent,
                        );
                        let pos = pos2(rect.right() - tag.size().x, rect.top() + 2.0);
                        width -= tag.size().x + 6.0;
                        painter.galley(pos, tag, p.accent);
                    }
                    let galley = elided(
                        painter,
                        &name,
                        FontId::proportional(14.0),
                        name_color,
                        width,
                    );
                    painter.galley(rect.left_top(), galley, name_color);
                    let device = if endpoint.device.is_empty() {
                        "—"
                    } else {
                        &endpoint.device
                    };
                    let line = elided(
                        painter,
                        device,
                        FontId::proportional(12.0),
                        p.weak,
                        rect.width(),
                    );
                    painter.galley(pos2(rect.left(), rect.top() + 18.0), line, p.weak);
                    let y = rect.top() + 39.0;
                    painter.circle_filled(pos2(rect.left() + 4.0, y), 4.0, tone);
                    let status = elided(
                        painter,
                        &title,
                        FontId::proportional(12.0),
                        tone,
                        rect.width() - 14.0,
                    );
                    painter.galley(pos2(rect.left() + 13.0, y - 8.0), status, tone);
                });
                let response = response.on_hover_text(t!(
                    l,
                    "endpoint-tooltip",
                    name = name.as_str(),
                    title = title.as_str(),
                    reason = l.health_reason(health)
                ));
                if response.clicked() {
                    state.selected = Some(endpoint.id);
                    if !matches!(state.page, Page::Endpoint(_)) {
                        state.page = Page::Endpoint(Tab::Overview);
                    }
                }
            }
            if !snapshot.loading && snapshot.endpoints.is_empty() {
                ui.label(RichText::new(t!(l, "no-endpoints")).color(p.weak));
            }
        });

    let language = ui
        .with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            let language = language_picker(ui, l);
            ui.add_space(4.0);
            let (update, update_text) = match snapshot.update.state.release() {
                Some(release) => (
                    t!(
                        l,
                        "nav-update-available",
                        version = release.version.to_string()
                    ),
                    p.accent,
                ),
                None => (t!(l, "nav-update"), p.strong),
            };
            for (page, label, text) in [
                (Page::Update, update, update_text),
                (Page::Recovery, t!(l, "nav-recovery"), p.strong),
                (Page::Obs, t!(l, "nav-obs"), p.strong),
            ] {
                let selected = state.page == page;
                let response = nav_row(ui, selected, 38.0, &label, |painter, rect, p| {
                    let color = if selected { p.accent } else { p.weak };
                    let c = pos2(rect.left() + 6.0, rect.center().y);
                    let stroke = Stroke::new(1.6, color);
                    painter.circle_stroke(c, 5.5, stroke);
                    match page {
                        Page::Recovery => {
                            for delta in [vec2(3.0, 0.0), vec2(0.0, 3.0)] {
                                painter.line_segment([c - delta, c + delta], stroke);
                            }
                        }
                        Page::Update => {
                            let tip = c + vec2(0.0, 3.0);
                            for delta in [vec2(0.0, -6.0), vec2(-2.5, -2.5), vec2(2.5, -2.5)] {
                                painter.line_segment([tip, tip + delta], stroke);
                            }
                        }
                        _ => {
                            painter.circle_filled(c, 2.8, color);
                        }
                    }
                    painter.text(
                        pos2(rect.left() + 22.0, rect.center().y),
                        Align2::LEFT_CENTER,
                        &label,
                        FontId::proportional(14.0),
                        text,
                    );
                });
                if response.clicked() {
                    state.page = page;
                }
            }
            ui.separator();
            language
        })
        .inner;
    if language != l.choice() {
        locale.set_choice(language);
        out.push(Command::SetLanguage(language.map(|l| l.tag().to_owned())));
    }
}

fn language_picker(ui: &mut Ui, l: &Locale) -> Option<Language> {
    let name = |choice: Option<Language>| match choice {
        Some(language) => language.native_name().to_owned(),
        None => t!(l, "language-system"),
    };
    let mut choice = l.choice();
    ui.horizontal(|ui| {
        let p = Palette::of(ui);
        let label = ui.label(RichText::new(t!(l, "language")).small().color(p.weak));
        ComboBox::from_id_salt("language")
            .selected_text(name(choice))
            .width(ui.available_width())
            .show_ui(ui, |ui| {
                for option in std::iter::once(None).chain(Language::ALL.map(Some)) {
                    ui.selectable_value(&mut choice, option, name(option));
                }
            })
            .response
            .labelled_by(label.id);
    });
    choice
}
