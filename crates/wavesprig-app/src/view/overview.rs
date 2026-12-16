use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Pos2, Rect, RichText, Sense, Stroke, StrokeKind,
    Ui, pos2, vec2,
};
use wavesprig_control::{
    Action, Command, Deployment, Effect, EffectRole, Endpoint, HELPER_NAME, Health, Reason,
    Snapshot,
};

use super::theme::{Palette, card, card_frame};
use super::widgets::{
    FIELD_SPACING, admin_button, button, elided, field, field_title, fields, note, section,
    section_card,
};
use super::{Page, UiState, request};
use crate::locale::{Locale, t};

pub(super) fn show(
    ui: &mut Ui,
    snapshot: &Snapshot,
    endpoint: &Endpoint,
    state: &mut UiState,
    l: &Locale,
    out: &mut Vec<Command>,
) {
    status(ui, snapshot, endpoint, state, l, out);
    ui.add_space(12.0);
    section_card(ui, &t!(l, "signal-path"), |ui| {
        ui.add_space(4.0);
        signal_path(ui, endpoint, l);
        ui.add_space(6.0);
        note(ui, &t!(l, "signal-note"));
    });
    ui.add_space(12.0);
    card(ui, |ui| details(ui, endpoint, l));
}

fn status(
    ui: &mut Ui,
    snapshot: &Snapshot,
    endpoint: &Endpoint,
    state: &mut UiState,
    l: &Locale,
    out: &mut Vec<Command>,
) {
    let p = Palette::of(ui);
    let health = &endpoint.health;
    let tone = p.tone(health.tone());
    let response = card_frame(ui)
        .inner_margin(egui::Margin {
            left: 22,
            ..egui::Margin::same(16)
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new(l.health_title(health))
                    .size(20.0)
                    .strong()
                    .color(tone),
            );
            ui.label(l.health_reason(health));
            ui.label(RichText::new(l.health_advice(health)).color(p.weak));
            ui.add_space(6.0);
            let actions = health.actions(&endpoint.deployment);
            if !actions.is_empty() {
                let enabled = !snapshot.busy() && snapshot.system.helper_present;
                ui.horizontal_wrapped(|ui| {
                    for (i, action) in actions.into_iter().enumerate() {
                        let label = match (action, health) {
                            (Action::RestartAudio, _) => t!(l, "button-restart-audio"),
                            (Action::UnprotectAudio, _) => t!(l, "button-unprotect-audio"),
                            (Action::Repair, Health::Overridden) => t!(l, "button-reenable"),
                            (other, _) => l.action(other),
                        };
                        let primary = i == 0 && action != Action::Disable;
                        let button = admin_button(ui, l, &label, primary, enabled);
                        let button = if snapshot.system.helper_present {
                            button
                        } else {
                            button.on_disabled_hover_text(t!(
                                l,
                                "helper-not-found",
                                name = HELPER_NAME
                            ))
                        };
                        if button.clicked() {
                            let target = action.targets_endpoint().then_some(endpoint.id);
                            request(action, target, state, out);
                        }
                    }
                });
            }
            let blocked_by_protection = matches!(
                health,
                Health::NotEnabled {
                    deployment: Deployment::Unsupported { reasons },
                } if reasons.iter().any(|r| matches!(r, Reason::SignatureRejected { .. }))
            );
            if blocked_by_protection && button(ui, &t!(l, "go-to-recovery"), true, true).clicked() {
                state.page = Page::Recovery;
            }
        });
    let rect = response.response.rect;
    let bar = Rect::from_min_max(rect.min, pos2(rect.left() + 5.0, rect.bottom()));
    ui.painter().rect_filled(
        bar,
        CornerRadius {
            nw: 8,
            sw: 8,
            ne: 0,
            se: 0,
        },
        tone,
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NodeKind {
    Plain,
    Ours,
    Effect,
}

fn signal_path(ui: &mut Ui, endpoint: &Endpoint, l: &Locale) {
    let p = Palette::of(ui);
    let active = endpoint.deployment.entry_present();
    use NodeKind::{Effect, Ours, Plain};
    let mut nodes = vec![(t!(l, "node-apps"), Plain), ("WaveSprig".into(), Ours)];
    let mut effects = endpoint
        .chain
        .pre_mix()
        .iter()
        .filter_map(|effect| match &effect.role {
            EffectRole::Foreign => Some(effect),
            EffectRole::Tap => None,
            EffectRole::Host { hosted } => Some(hosted.as_ref()),
        })
        .peekable();
    if effects.peek().is_none() {
        nodes.push((t!(l, "node-no-effects"), Plain));
    }
    for effect in effects {
        nodes.push((effect.display_name().into(), Effect));
    }
    nodes.push((t!(l, "node-mix"), Plain));
    for effect in endpoint.chain.post_mix() {
        nodes.push((effect.display_name().into(), Effect));
    }
    nodes.push((t!(l, "node-device"), Plain));

    let font = FontId::proportional(13.0);
    let height = 34.0;
    let available = ui.available_width();
    let natural: Vec<f32> = nodes
        .iter()
        .map(|(label, _)| {
            ui.painter()
                .layout_no_wrap(label.clone(), font.clone(), p.strong)
                .size()
                .x
                + 20.0
        })
        .collect();
    // 窄窗口里先截短最长的音效名称，仍放不下再收窄箭头；应用、WaveSprig、混音与设备总是完整显示。
    let gaps = (nodes.len() - 1) as f32;
    let mut lengths = Vec::new();
    let mut fixed = 0.0;
    for ((_, kind), &width) in nodes.iter().zip(&natural) {
        if *kind == Effect {
            lengths.push(width);
        } else {
            fixed += width;
        }
    }
    let mut fit = |arrow: f32| -> Vec<f32> {
        let cap = fill_level(&mut lengths, available - fixed - arrow * gaps);
        nodes
            .iter()
            .zip(&natural)
            .map(|((_, kind), &width)| {
                if *kind == Effect {
                    width.min(cap).max(MIN_EFFECT_WIDTH)
                } else {
                    width
                }
            })
            .collect()
    };
    let total = |widths: &[f32], arrow: f32| widths.iter().sum::<f32>() + arrow * gaps;
    let (mut arrow, mut widths) = (22.0, fit(22.0));
    if total(&widths, arrow) > available {
        arrow = 14.0;
        widths = fit(arrow);
    }
    let width = total(&widths, arrow);
    let path = nodes
        .iter()
        .map(|(label, _)| label.as_str())
        .collect::<Vec<_>>()
        .join(" → ");
    let (rect, response) =
        ui.allocate_exact_size(vec2(width.max(available), height + 58.0), Sense::hover());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Figure, true, &path));
    if widths != natural {
        response.on_hover_text(&path);
    }
    let painter = ui.painter();
    let mut x = rect.left();
    let top = rect.top();
    let mut ours_center = None;
    for (i, ((label, kind), w)) in nodes.iter().zip(&widths).enumerate() {
        let r = Rect::from_min_size(pos2(x, top), vec2(*w, height));
        let (fill, stroke, text) = match kind {
            Ours if active => (p.accent, Stroke::NONE, p.on_accent),
            Ours => (p.card, Stroke::new(1.0, p.neutral), p.weak),
            Effect => (p.tint(p.neutral), Stroke::new(1.0, p.border), p.strong),
            Plain => (p.card, Stroke::new(1.0, p.border), p.strong),
        };
        painter.rect(r, 6, fill, stroke, StrokeKind::Inside);
        let galley = elided(painter, label, font.clone(), text, w - 12.0);
        painter.galley(r.center() - galley.size() / 2.0, galley, text);
        if *kind == Ours {
            ours_center = Some(r.center_bottom());
        }
        x += w;
        if i + 1 < nodes.len() {
            arrow_right(painter, pos2(x + 3.0, r.center().y), arrow - 6.0, p.weak);
            x += arrow;
        }
    }
    if let Some(from) = ours_center {
        let color = if active { p.accent } else { p.neutral };
        let to = pos2(from.x, from.y + 22.0);
        painter.line_segment([from, to], Stroke::new(1.5, color));
        painter.add(egui::Shape::convex_polygon(
            vec![
                to + vec2(0.0, 4.0),
                to + vec2(-4.0, -3.0),
                to + vec2(4.0, -3.0),
            ],
            color,
            Stroke::NONE,
        ));
        let label = if active {
            t!(l, "path-active")
        } else {
            t!(l, "path-inactive")
        };
        painter.text(
            pos2(from.x - 6.0, to.y + 8.0),
            Align2::LEFT_TOP,
            label,
            FontId::proportional(12.0),
            color,
        );
    }
}

const MIN_EFFECT_WIDTH: f32 = 56.0;

// 等量分配剩余宽度，短项按原长扣除，长项共用截断上限。
fn fill_level(lengths: &mut [f32], budget: f32) -> f32 {
    lengths.sort_by(f32::total_cmp);
    let mut remaining = budget;
    for (i, &length) in lengths.iter().enumerate() {
        let share = remaining / (lengths.len() - i) as f32;
        if length > share {
            return share.max(0.0);
        }
        remaining -= length;
    }
    f32::INFINITY
}

fn arrow_right(painter: &egui::Painter, start: Pos2, length: f32, color: Color32) {
    let end = start + vec2(length, 0.0);
    painter.line_segment([start, end - vec2(3.0, 0.0)], Stroke::new(1.5, color));
    painter.add(egui::Shape::convex_polygon(
        vec![end, end + vec2(-6.0, -4.0), end + vec2(-6.0, 4.0)],
        color,
        Stroke::NONE,
    ));
}

fn details(ui: &mut Ui, endpoint: &Endpoint, l: &Locale) {
    let p = Palette::of(ui);
    section(ui, &t!(l, "chain-title"));
    ui.add_space(4.0);
    let chain = &endpoint.chain;
    fields("chain").show(ui, |ui| {
        let row = |ui: &mut Ui, title: &str, effects: &[Effect]| {
            field_title(ui, title);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = FIELD_SPACING;
                if effects.is_empty() {
                    ui.label(RichText::new(t!(l, "none")).color(p.weak));
                }
                for (i, effect) in effects.iter().enumerate() {
                    let name = RichText::new(format!("{}. {}", i + 1, l.effect_name(effect)));
                    let name = if effect.is_ours() {
                        name.strong().color(p.accent)
                    } else {
                        name.color(p.strong)
                    };
                    ui.label(name).on_hover_text(&effect.clsid);
                }
            });
            ui.end_row();
        };
        // 有新式效果时系统忽略 LFX/GFX，包括备用注册项。
        if chain.modern() {
            row(ui, &t!(l, "chain-sfx"), &chain.stream);
            if !chain.mode.is_empty() {
                row(ui, &t!(l, "chain-mfx"), &chain.mode);
            }
            if !chain.endpoint.is_empty() {
                row(ui, &t!(l, "chain-efx"), &chain.endpoint);
            }
        } else {
            row(ui, &t!(l, "chain-lfx"), chain.lfx.as_slice());
            if let Some(gfx) = &chain.gfx {
                row(ui, &t!(l, "chain-gfx"), std::slice::from_ref(gfx));
            }
        }
        field(
            ui,
            t!(l, "position"),
            match chain.our_position() {
                Some(0) => t!(l, "position-first"),
                Some(i) => t!(l, "position-later", position = (i + 1)),
                None => t!(l, "position-none"),
            },
        );
        if !chain.store_present {
            field(ui, t!(l, "effect-store"), t!(l, "effect-store-missing"));
        }
        if chain.effects_disabled {
            field(
                ui,
                t!(l, "enhancements"),
                RichText::new(t!(l, "enhancements-off")).color(p.warning),
            );
        }
        field(ui, t!(l, "assessment"), l.assessment(&endpoint.deployment));
    });
    if let Deployment::Unsupported { reasons } = &endpoint.deployment {
        for reason in reasons {
            ui.label(RichText::new(format!("· {}", l.messages.reason(reason))).color(p.weak));
        }
    }
    if let Some(hub) = &endpoint.hub {
        ui.add_space(8.0);
        section(ui, &t!(l, "hub-title"));
        fields("hub").show(ui, |ui| {
            field(
                ui,
                t!(l, "hub-host"),
                hub.host_pid
                    .map_or_else(|| t!(l, "hub-host-none"), |pid| format!("PID {pid}")),
            );
            field(
                ui,
                t!(l, "hub-streams"),
                t!(
                    l,
                    "hub-streams-value",
                    open = hub.streams,
                    receiving = hub.receiving,
                    opened = hub.streams_opened,
                    rejected = hub.streams_rejected
                ),
            );
            field(
                ui,
                t!(l, "hub-failures"),
                match hub.last_failure {
                    Some(f) => t!(
                        l,
                        "hub-failures-last",
                        count = hub.failures,
                        failure = l.messages.apo_failure(f.code, f.hresult)
                    ),
                    None => t!(l, "hub-failures-value", count = hub.failures),
                },
            );
        });
    }
}

#[cfg(test)]
mod tests {
    use super::fill_level;

    #[test]
    fn fill_level_truncates_longest_first() {
        assert_eq!(fill_level(&mut [10.0, 20.0], 40.0), f32::INFINITY);
        assert_eq!(fill_level(&mut [200.0, 40.0, 120.0], 240.0), 100.0);
        assert_eq!(fill_level(&mut [50.0, 50.0], 60.0), 30.0);
        assert_eq!(fill_level(&mut [50.0], -10.0), 0.0);
    }
}
