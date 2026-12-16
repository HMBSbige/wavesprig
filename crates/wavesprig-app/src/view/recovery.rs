use eframe::egui::{RichText, Ui};
use wavesprig_control::{Action, Command, SettingsProblem, Snapshot, SystemStatus};

use super::theme::Palette;
use super::widgets::{admin_button, button, field, fields, note, section_card};
use super::{UiState, request};
use crate::locale::{Locale, t};

pub(super) fn show(
    ui: &mut Ui,
    snapshot: &Snapshot,
    state: &mut UiState,
    l: &Locale,
    out: &mut Vec<Command>,
) {
    let p = Palette::of(ui);
    let system = &snapshot.system;
    let busy = snapshot.busy();
    ui.label(RichText::new(t!(l, "nav-recovery")).heading().strong());
    ui.add_space(8.0);

    section_card(ui, &t!(l, "environment"), |ui| {
        fields("system").show(ui, |ui| {
            let dll = match (system.apo_dll_present, system.apo_signature) {
                (false, _) => RichText::new(t!(l, "missing")).color(p.error),
                (true, Some(signature)) => RichText::new(t!(
                    l,
                    "apo-present",
                    signature = l.messages.signature(signature)
                )),
                (true, None) => RichText::new(t!(l, "apo-unknown-signature")),
            };
            field(ui, "APO DLL".into(), dll);
            field(
                ui,
                t!(l, "helper"),
                if system.helper_present {
                    RichText::new(t!(l, "present"))
                } else {
                    let path = system.helper.display().to_string();
                    RichText::new(t!(l, "helper-missing", path = path)).color(p.error)
                },
            );
            let status = l.component(system.component);
            let component = RichText::new(match system.registered.as_slice() {
                [] => status,
                paths => format!("{}\n{status}", paths.join("\n")),
            });
            field(
                ui,
                t!(l, "component"),
                if system.component.needs_update() {
                    component.color(p.warning)
                } else {
                    component
                },
            );
            field(
                ui,
                t!(l, "pending-operation"),
                match system.pending {
                    Some(op) => {
                        RichText::new(t!(l, "pending-yes", operation = l.messages.operation(op)))
                            .color(p.error)
                    }
                    None => RichText::new(t!(l, "none")),
                },
            );
        });
    });
    ui.add_space(12.0);

    section_card(ui, &t!(l, "recovery-actions"), |ui| {
        let enabled = !busy && system.helper_present;
        fields("recovery").show(ui, |ui| {
            protection(ui, system, enabled, state, l, out);
            for (action, label, text) in [
                (
                    Action::Recover,
                    l.action(Action::Recover),
                    t!(l, "recover-text"),
                ),
                (
                    Action::UpdateComponent,
                    l.action(Action::UpdateComponent),
                    t!(l, "update-text"),
                ),
                (
                    Action::RestartAudio,
                    t!(l, "button-restart-audio"),
                    t!(l, "restart-text"),
                ),
                (
                    Action::Uninstall,
                    t!(l, "button-uninstall"),
                    t!(l, "uninstall-text"),
                ),
            ] {
                let allowed = enabled
                    && match action {
                        Action::Recover => system.pending.is_some(),
                        Action::UpdateComponent => {
                            system.component.needs_update()
                                && system.apo_dll_present
                                && system.install_refused.is_empty()
                        }
                        _ => true,
                    };
                action_button(ui, l, &label, allowed, action, state, out);
                ui.label(RichText::new(text).color(p.weak));
                ui.end_row();
            }
        });
    });
    ui.add_space(12.0);

    section_card(ui, &t!(l, "report"), |ui| {
        note(ui, &t!(l, "report-note"));
        ui.horizontal(|ui| {
            if button(ui, &t!(l, "export-report"), true, true).clicked() {
                out.push(Command::ExportDiagnostics);
            }
            if let Some(Ok(report)) = &snapshot.report {
                if ui.button(t!(l, "copy-text")).clicked() {
                    ui.ctx().copy_text(report.text.clone());
                }
                if ui.button(t!(l, "show-in-explorer")).clicked() {
                    out.push(Command::Reveal(report.text_path.clone()));
                }
            }
        });
        match &snapshot.report {
            Some(Ok(report)) => {
                ui.label(
                    RichText::new(t!(
                        l,
                        "report-saved",
                        text = report.text_path.display().to_string(),
                        json = report.json_path.display().to_string()
                    ))
                    .small()
                    .color(p.weak),
                );
            }
            Some(Err(error)) => {
                let error = l.messages.port_error(error);
                ui.label(RichText::new(t!(l, "report-failed", error = error)).color(p.error));
            }
            None => {}
        }
    });
    ui.add_space(12.0);

    section_card(ui, &t!(l, "settings-file"), |ui| {
        let settings = &snapshot.settings;
        ui.label(
            RichText::new(settings.path.display().to_string())
                .small()
                .color(p.weak),
        );
        match &settings.problem {
            Some(SettingsProblem::Corrupt(e) | SettingsProblem::Unreadable(e)) => {
                ui.label(
                    RichText::new(t!(l, "settings-unreadable", error = e.as_str())).color(p.error),
                );
                if button(ui, &t!(l, "settings-reset"), false, true).clicked() {
                    out.push(Command::ResetSettings);
                }
            }
            Some(SettingsProblem::SaveFailed(e)) => {
                ui.label(
                    RichText::new(t!(l, "settings-last-save-failed", error = e.as_str()))
                        .color(p.error),
                );
            }
            None => {
                ui.label(t!(l, "settings-ok"));
            }
        }
    });
}

fn protection(
    ui: &mut Ui,
    system: &SystemStatus,
    enabled: bool,
    state: &mut UiState,
    l: &Locale,
    out: &mut Vec<Command>,
) {
    let p = Palette::of(ui);
    let (action, label, status, text) = if system.audio_process_protected {
        (
            Action::UnprotectAudio,
            t!(l, "button-unprotect-audio"),
            t!(l, "protection-on"),
            t!(l, "protection-on-text"),
        )
    } else {
        (
            Action::ProtectAudio,
            l.action(Action::ProtectAudio),
            t!(l, "protection-off"),
            t!(l, "protection-off-text"),
        )
    };
    let allowed = enabled && system.protection_blocks.is_empty();
    action_button(ui, l, &label, allowed, action, state, out);
    ui.vertical(|ui| {
        ui.label(RichText::new(status).strong());
        ui.label(RichText::new(text).color(p.weak));
        for block in &system.protection_blocks {
            let reason = l.messages.protection_block(block);
            let text = t!(l, "protection-blocked", reason = reason);
            ui.label(RichText::new(format!("· {text}")).color(p.warning));
        }
    });
    ui.end_row();
}

fn action_button(
    ui: &mut Ui,
    l: &Locale,
    label: &str,
    allowed: bool,
    action: Action,
    state: &mut UiState,
    out: &mut Vec<Command>,
) {
    ui.vertical(|ui| {
        if admin_button(ui, l, label, false, allowed).clicked() {
            request(action, None, state, out);
        }
    });
}
