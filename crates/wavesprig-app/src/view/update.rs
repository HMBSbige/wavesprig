use eframe::egui::{ProgressBar, RichText, Spinner, Ui};
use wavesprig_control::{Command, Release, Snapshot, UpdateError, UpdateState};

use super::theme::Palette;
use super::widgets::{
    button, checkbox, field, fields, note, preferences_error, section_card, size_text,
};
use crate::locale::{Locale, t};

pub(super) fn show(ui: &mut Ui, snapshot: &Snapshot, l: &Locale, out: &mut Vec<Command>) {
    ui.label(RichText::new(t!(l, "nav-update")).heading().strong());
    ui.add_space(8.0);
    section_card(ui, &t!(l, "update-check"), |ui| check(ui, snapshot, l, out));
    if let Some(release) = snapshot.update.state.release() {
        ui.add_space(12.0);
        section_card(ui, &format!("WaveSprig {}", release.version), |ui| {
            install(ui, snapshot, release, l, out);
        });
    }
}

fn check(ui: &mut Ui, snapshot: &Snapshot, l: &Locale, out: &mut Vec<Command>) {
    let p = Palette::of(ui);
    let state = &snapshot.update.state;
    let status = match state {
        UpdateState::Checking { manual: true, .. } => Some((t!(l, "update-checking"), p.strong)),
        UpdateState::CheckFailed { .. } => Some((t!(l, "update-check-failed"), p.error)),
        UpdateState::UpToDate => Some((t!(l, "update-up-to-date"), p.good)),
        // 没有未保存的修改时随即重启，不会显示到这里。
        UpdateState::Installed => Some((t!(l, "update-installed-unsaved"), p.warning)),
        state => state
            .release()
            .map(|_| (t!(l, "update-available"), p.accent)),
    };
    fields("update").show(ui, |ui| {
        field(
            ui,
            t!(l, "update-current-version"),
            env!("CARGO_PKG_VERSION"),
        );
        if let Some((status, color)) = status {
            let response = field(ui, t!(l, "status"), RichText::new(status).color(color));
            if let UpdateState::CheckFailed { error, .. } = state {
                response.on_hover_text(l.messages.port_error(error));
            }
        }
    });
    ui.add_space(4.0);
    if button(ui, &t!(l, "update-check-now"), false, state.can_check()).clicked() {
        out.push(Command::CheckForUpdates);
    }
    let mut auto_check = snapshot.update.auto_check;
    if checkbox(ui, &mut auto_check, t!(l, "update-auto-check")).changed() {
        out.push(Command::SetAutoUpdateCheck(auto_check));
    }
    note(ui, &t!(l, "update-auto-check-note"));
    preferences_error(ui, snapshot, l);
}

fn install(
    ui: &mut Ui,
    snapshot: &Snapshot,
    release: &Release,
    l: &Locale,
    out: &mut Vec<Command>,
) {
    let p = Palette::of(ui);
    let size = size_text(release.size);
    let state = &snapshot.update.state;
    if snapshot.settings.dirty {
        ui.label(RichText::new(t!(l, "update-unsaved")).color(p.warning));
    }
    match state {
        UpdateState::Downloading { received, .. } => {
            // 进度条的默认底色在浅色主题下与卡片相同。
            ui.visuals_mut().extreme_bg_color = p.tint(p.neutral);
            ui.add(
                ProgressBar::new((*received as f64 / release.size as f64) as f32)
                    .desired_height(8.0)
                    .fill(p.accent),
            );
            ui.horizontal(|ui| {
                ui.label(t!(
                    l,
                    "update-downloading",
                    received = size_text(*received),
                    size = size
                ));
                if button(ui, &t!(l, "cancel"), false, true).clicked() {
                    out.push(Command::CancelUpdate);
                }
            });
            return;
        }
        UpdateState::Installing(_) => {
            ui.horizontal(|ui| {
                ui.add(Spinner::new());
                ui.label(t!(l, "update-installing"));
            });
            return;
        }
        UpdateState::InstallFailed { error, .. } => {
            let response = ui.label(RichText::new(l.update_error(error)).color(p.error));
            if let UpdateError::Download(error) = error {
                response.on_hover_text(l.messages.port_error(error));
            }
        }
        _ => note(ui, &t!(l, "update-install-note", size = size)),
    }
    if snapshot.is_recording() {
        ui.label(RichText::new(t!(l, "update-blocked-recording")).color(p.warning));
    } else if snapshot.busy() {
        ui.label(RichText::new(t!(l, "update-blocked-task")).color(p.warning));
    }
    ui.add_space(4.0);
    let (install, page) = if matches!(state, UpdateState::InstallFailed { .. }) {
        (t!(l, "update-retry"), t!(l, "update-download-page"))
    } else {
        (t!(l, "update-install"), t!(l, "update-release-notes"))
    };
    ui.horizontal(|ui| {
        if button(ui, &install, true, snapshot.can_install_update()).clicked() {
            out.push(Command::InstallUpdate);
        }
        if button(ui, &page, false, true).clicked() {
            out.push(Command::OpenReleasePage);
        }
    });
}
