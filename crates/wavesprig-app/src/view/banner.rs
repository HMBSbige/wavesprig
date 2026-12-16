use eframe::egui::{self, Color32, Margin, RichText, Stroke, Ui};
use wavesprig_control::{Action, Command, ComponentStatus, Snapshot, TaskState};

use super::theme::Palette;
use super::widgets::admin_button;
use super::{UiState, request};
use crate::locale::{Locale, t};

pub(super) fn frame(ui: &mut Ui, color: Color32, add: impl FnOnce(&mut Ui)) {
    let p = Palette::of(ui);
    egui::Frame::NONE
        .fill(p.tint(color))
        .stroke(Stroke::new(1.0, color.gamma_multiply(0.5)))
        .corner_radius(6)
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui);
        });
    ui.add_space(8.0);
}

pub(super) fn show(
    ui: &mut Ui,
    snapshot: &Snapshot,
    state: &mut UiState,
    l: &Locale,
    out: &mut Vec<Command>,
) {
    let p = Palette::of(ui);
    let busy = snapshot.busy();
    if let Some(task) = &snapshot.task {
        let action = l.action(task.action);
        let title = match task.endpoint.and_then(|id| snapshot.endpoint(id)) {
            Some(endpoint) => format!("{action} · {}", l.endpoint_name(endpoint)),
            None => action,
        };
        match &task.state {
            TaskState::Running { step } => frame(ui, p.accent, |ui| {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new());
                    ui.label(RichText::new(&title).strong());
                    ui.label(RichText::new(l.step(*step)).color(p.weak));
                });
            }),
            TaskState::Cancelled => frame(ui, p.neutral, |ui| {
                ui.horizontal(|ui| {
                    ui.label(t!(l, "task-cancelled", title = title.as_str()));
                    dismiss(ui, l, out);
                });
            }),
            TaskState::Finished(result) => {
                let color = if result.success { p.good } else { p.error };
                let (summary, notes) = l.outcome(&result.outcome);
                frame(ui, color, |ui| {
                    ui.horizontal(|ui| {
                        let head = if result.success {
                            t!(l, "task-done", title = title.as_str())
                        } else {
                            t!(l, "task-failed", title = title.as_str())
                        };
                        ui.label(RichText::new(head).strong().color(color));
                        dismiss(ui, l, out);
                    });
                    ui.label(summary);
                    for note in &notes {
                        ui.label(RichText::new(format!("· {note}")).small().color(p.weak));
                    }
                    // 卸载后只提示恢复音频保护，不代用户开启。
                    if result.success
                        && matches!(task.action, Action::Uninstall | Action::FinishUninstall)
                        && !snapshot.system.audio_process_protected
                    {
                        ui.label(t!(
                            l,
                            "uninstall-protection-hint",
                            page = t!(l, "nav-recovery")
                        ));
                    }
                    if let Some(next) = result.next {
                        ui.add_space(2.0);
                        if admin_button(ui, l, &l.action(next), true, !busy).clicked() {
                            let endpoint =
                                next.targets_endpoint().then_some(task.endpoint).flatten();
                            request(next, endpoint, state, out);
                        }
                    }
                });
            }
        }
    }
    if let Some(pending) = snapshot.system.pending {
        frame(ui, p.error, |ui| {
            let operation = l.messages.operation(pending);
            ui.label(
                RichText::new(t!(l, "pending-title", operation = operation))
                    .strong()
                    .color(p.error),
            );
            ui.label(t!(l, "pending-text"));
            if admin_button(ui, l, &l.action(Action::Recover), true, !busy).clicked() {
                request(Action::Recover, None, state, out);
            }
        });
    }
    component(ui, snapshot, state, l, out);
    if !snapshot.inventory_errors.is_empty() {
        frame(ui, p.warning, |ui| {
            ui.label(
                RichText::new(t!(l, "inventory-error"))
                    .strong()
                    .color(p.warning),
            );
            for error in &snapshot.inventory_errors {
                ui.label(l.messages.port_error(error));
            }
        });
    }
}

fn component(
    ui: &mut Ui,
    snapshot: &Snapshot,
    state: &mut UiState,
    l: &Locale,
    out: &mut Vec<Command>,
) {
    let p = Palette::of(ui);
    let system = &snapshot.system;
    let (color, title, text) = match system.component {
        ComponentStatus::Missing => (
            p.error,
            t!(l, "component-missing-title"),
            t!(l, "component-missing-text"),
        ),
        ComponentStatus::Outdated => (
            p.accent,
            t!(l, "component-outdated-title"),
            t!(l, "component-outdated-text"),
        ),
        _ => return,
    };
    frame(ui, color, |ui| {
        ui.label(RichText::new(title).strong().color(color));
        ui.label(text);
        for reason in &system.install_refused {
            let text = t!(l, "update-refused", reason = l.messages.reason(reason));
            ui.label(RichText::new(format!("· {text}")).color(p.warning));
        }
        let allowed = !snapshot.busy()
            && system.helper_present
            && system.apo_dll_present
            && system.install_refused.is_empty();
        ui.add_space(2.0);
        let label = l.action(Action::UpdateComponent);
        if admin_button(ui, l, &label, true, allowed).clicked() {
            request(Action::UpdateComponent, None, state, out);
        }
    });
}

fn dismiss(ui: &mut Ui, l: &Locale, out: &mut Vec<Command>) {
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        if ui.small_button(t!(l, "close")).clicked() {
            out.push(Command::DismissTask);
        }
    });
}
