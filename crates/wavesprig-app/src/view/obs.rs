use eframe::egui::{RichText, Ui};
use wavesprig_control::{Command, OBS_MODULE, PluginState, Snapshot};

use super::theme::Palette;
use super::widgets::{badge, button, field, fields, note, section_card};
use crate::locale::{Locale, t};

pub(super) fn show(ui: &mut Ui, snapshot: &Snapshot, l: &Locale, out: &mut Vec<Command>) {
    let p = Palette::of(ui);
    let obs = &snapshot.obs;
    ui.label(RichText::new(t!(l, "nav-obs")).heading().strong());
    note(ui, &t!(l, "obs-intro"));
    note(ui, &t!(l, "obs-sources"));
    ui.add_space(8.0);

    section_card(ui, &t!(l, "obs-installs"), |ui| {
        if obs.installs.is_empty() {
            ui.label(RichText::new(t!(l, "obs-none")).color(p.weak));
        }
        for install in &obs.installs {
            ui.horizontal_wrapped(|ui| {
                let name = match install.version {
                    Some([a, b, c, _]) => t!(l, "obs-version", version = format!("{a}.{b}.{c}")),
                    None => t!(l, "obs-version-unknown"),
                };
                ui.label(RichText::new(name).strong());
                badge(ui, &l.obs_source(install.source), p.neutral);
                if install.running {
                    badge(ui, &t!(l, "obs-running"), p.warning);
                }
            });
            ui.label(
                RichText::new(install.path.display().to_string())
                    .small()
                    .color(p.weak),
            );
        }
        for error in &obs.detection_errors {
            ui.label(
                RichText::new(l.messages.port_error(error))
                    .small()
                    .color(p.warning),
            );
        }
        if ui.button(t!(l, "obs-detect")).clicked() {
            out.push(Command::RefreshObs);
        }
    });
    ui.add_space(12.0);

    section_card(ui, &t!(l, "obs-plugin"), |ui| {
        fields("plugin").show(ui, |ui| {
            let (text, color) = match obs.plugin {
                PluginState::NotInstalled => (t!(l, "plugin-not-installed"), p.neutral),
                PluginState::Outdated => (t!(l, "plugin-outdated"), p.warning),
                PluginState::Current => (t!(l, "plugin-current"), p.good),
            };
            field(ui, t!(l, "status"), RichText::new(text).color(color));
            field(
                ui,
                t!(l, "plugin-location"),
                obs.plugins_dir.join(OBS_MODULE).display().to_string(),
            );
        });
        if !obs.source_present {
            let path = obs.source.display().to_string();
            ui.label(RichText::new(t!(l, "plugin-source-missing", path = path)).color(p.error));
        }
        if obs.installs.iter().any(|i| i.running) {
            ui.label(RichText::new(t!(l, "obs-running-note")).color(p.warning));
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let installed = obs.plugin != PluginState::NotInstalled;
            let label = if installed {
                t!(l, "update-plugin")
            } else {
                t!(l, "install-plugin")
            };
            let can_install = obs.source_present && obs.plugin != PluginState::Current;
            if button(ui, &label, true, can_install).clicked() {
                out.push(Command::InstallObsPlugin);
            }
            if button(ui, &t!(l, "remove-plugin"), false, installed).clicked() {
                out.push(Command::RemoveObsPlugin);
            }
        });
        if let Some(result) = &obs.last_result {
            let color = if result.succeeded() { p.good } else { p.error };
            ui.label(RichText::new(l.obs_result(result)).color(color));
        }
        note(ui, &t!(l, "obs-no-admin"));
    });
}
