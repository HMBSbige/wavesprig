use std::path::PathBuf;
use std::time::Duration;

use eframe::egui::{self, ComboBox, RichText, Slider, Ui};
use wavesprig_control::{
    CEILING_DB_RANGE, CaptureMode, CaptureView, Command, Endpoint, FOLD_GAIN_DB_RANGE,
    LATENCY_MS_RANGE, LinkState, Live, OUTPUT_GAIN_DB_RANGE, OutputLayout, RecordingState,
    RouteSettings, SettingsProblem, Snapshot, VolumeFollow,
};

use super::theme::{Palette, card};
use super::widgets::{button, checkbox, choice, fields, note, section};
use super::{LIVE_REPAINT, Page, Tab, UiState};
use crate::locale::{Locale, t};

pub(super) fn show(
    ui: &mut Ui,
    snapshot: &Snapshot,
    live: &Live,
    endpoint: &Endpoint,
    state: &mut UiState,
    l: &Locale,
    out: &mut Vec<Command>,
) {
    card(ui, |ui| settings(ui, snapshot, endpoint, l, out));
    ui.add_space(12.0);
    card(ui, |ui| {
        recorder(ui, snapshot, live, endpoint, state, l, out);
    });
}

fn layout_text(l: &Locale, layout: OutputLayout) -> String {
    match layout {
        OutputLayout::Stereo => t!(l, "layout-stereo"),
        OutputLayout::Surround51 => t!(l, "layout-surround51"),
        OutputLayout::Surround71 => t!(l, "layout-surround71"),
    }
}

fn follow_text(l: &Locale, follow: VolumeFollow) -> String {
    match follow {
        VolumeFollow::Ignore => t!(l, "follow-ignore"),
        VolumeFollow::Mute => t!(l, "follow-mute"),
        VolumeFollow::MuteAndVolume => t!(l, "follow-mute-and-volume"),
    }
}

fn settings(
    ui: &mut Ui,
    snapshot: &Snapshot,
    endpoint: &Endpoint,
    l: &Locale,
    out: &mut Vec<Command>,
) {
    let p = Palette::of(ui);
    let view = &snapshot.settings;
    section(ui, &t!(l, "mix-settings"));
    note(ui, &t!(l, "mix-note"));
    match &view.problem {
        Some(SettingsProblem::Corrupt(error) | SettingsProblem::Unreadable(error)) => {
            ui.label(
                RichText::new(t!(l, "settings-unreadable", error = error.as_str())).color(p.error),
            );
            ui.label(t!(l, "settings-reset-hint"));
            if button(ui, &t!(l, "settings-reset"), false, true).clicked() {
                out.push(Command::ResetSettings);
            }
        }
        Some(SettingsProblem::SaveFailed(error)) => {
            ui.label(
                RichText::new(t!(l, "settings-save-failed", error = error.as_str())).color(p.error),
            );
        }
        None => {}
    }
    if view.changed_on_disk {
        ui.label(RichText::new(t!(l, "settings-changed-on-disk")).color(p.warning));
    }
    ui.add_space(4.0);

    let before = view.route(endpoint.id);
    let mut route = before;
    fields("route").show(ui, |ui| route_fields(ui, l, &mut route));
    if route != before {
        out.push(Command::EditRoute {
            endpoint: endpoint.id,
            route,
        });
    }

    ui.add_space(6.0);
    ui.horizontal(|ui| {
        let blocked = matches!(
            view.problem,
            Some(SettingsProblem::Corrupt(_) | SettingsProblem::Unreadable(_))
        );
        if button(ui, &t!(l, "save"), true, view.dirty && !blocked).clicked() {
            out.push(Command::SaveSettings);
        }
        if button(ui, &t!(l, "discard"), false, view.dirty).clicked() {
            out.push(Command::RevertSettings);
        }
        if button(
            ui,
            &t!(l, "restore-defaults"),
            false,
            route != RouteSettings::default(),
        )
        .clicked()
        {
            out.push(Command::EditRoute {
                endpoint: endpoint.id,
                route: RouteSettings::default(),
            });
        }
        let status = if view.dirty {
            t!(l, "unsaved")
        } else {
            t!(l, "saved")
        };
        ui.label(RichText::new(status).small().color(p.weak));
    });
}

fn route_fields(ui: &mut Ui, l: &Locale, route: &mut RouteSettings) {
    let p = Palette::of(ui);
    choice(
        ui,
        t!(l, "output-layout"),
        ComboBox::from_id_salt("layout"),
        &mut route.output_layout,
        [
            OutputLayout::Stereo,
            OutputLayout::Surround51,
            OutputLayout::Surround71,
        ],
        |layout| layout_text(l, layout),
    );
    let folds = route.output_layout == OutputLayout::Stereo;
    for (title, db) in [
        (t!(l, "center-fold"), &mut route.center_gain_db),
        (t!(l, "surround-fold"), &mut route.surround_gain_db),
    ] {
        let label = ui.label(title);
        ui.add_enabled(folds, Slider::new(db, FOLD_GAIN_DB_RANGE).suffix(" dB"))
            .labelled_by(label.id);
        ui.end_row();
    }
    let label = ui.label(t!(l, "lfe-fold"));
    ui.horizontal(|ui| {
        let mut on = route.lfe_gain_db.is_some();
        if ui
            .add_enabled_ui(folds, |ui| checkbox(ui, &mut on, ()))
            .inner
            .labelled_by(label.id)
            .changed()
        {
            route.lfe_gain_db = on.then_some(-6.0);
        }
        let mut lfe = route.lfe_gain_db.unwrap_or(-6.0);
        if ui
            .add_enabled(
                folds && on,
                Slider::new(&mut lfe, FOLD_GAIN_DB_RANGE).suffix(" dB"),
            )
            .labelled_by(label.id)
            .changed()
        {
            route.lfe_gain_db = Some(lfe);
        }
    });
    ui.end_row();
    if !folds {
        ui.label("");
        ui.label(RichText::new(t!(l, "fold-note")).small().color(p.weak));
        ui.end_row();
    }

    let label = ui.label(t!(l, "output-gain"));
    ui.add(Slider::new(&mut route.output_gain_db, OUTPUT_GAIN_DB_RANGE).suffix(" dB"))
        .labelled_by(label.id);
    ui.end_row();
    ui.label(t!(l, "limiter"));
    ui.horizontal(|ui| {
        checkbox(ui, &mut route.limiter.enabled, t!(l, "limiter-on"));
        ui.add_enabled(
            route.limiter.enabled,
            Slider::new(&mut route.limiter.ceiling_db, CEILING_DB_RANGE)
                .text(t!(l, "ceiling"))
                .suffix(" dB"),
        );
    });
    ui.end_row();
    let label = ui.label(t!(l, "latency"));
    ui.add(Slider::new(&mut route.latency_ms, LATENCY_MS_RANGE).suffix(" ms"))
        .labelled_by(label.id);
    ui.end_row();
    choice(
        ui,
        t!(l, "endpoint-volume"),
        ComboBox::from_id_salt("follow"),
        &mut route.volume_follow,
        [
            VolumeFollow::Ignore,
            VolumeFollow::Mute,
            VolumeFollow::MuteAndVolume,
        ],
        |follow| follow_text(l, follow),
    );
}

fn records_nothing(capture: &CaptureView) -> bool {
    match capture.rule.mode {
        CaptureMode::Include => capture.rule.apps.is_empty(),
        CaptureMode::PerStream => capture.streams.is_empty(),
        CaptureMode::All | CaptureMode::Exclude => false,
    }
}

fn duration_text(d: Duration) -> String {
    let s = d.as_secs();
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

fn size_text(bytes: u64) -> String {
    let mb = bytes as f64 / (1024.0 * 1024.0);
    if mb >= 1024.0 {
        format!("{:.2} GB", mb / 1024.0)
    } else {
        format!("{mb:.1} MB")
    }
}

fn recorder(
    ui: &mut Ui,
    snapshot: &Snapshot,
    live: &Live,
    endpoint: &Endpoint,
    state: &mut UiState,
    l: &Locale,
    out: &mut Vec<Command>,
) {
    let p = Palette::of(ui);
    section(ui, &t!(l, "recorder"));
    let recording = snapshot
        .recording
        .as_ref()
        .filter(|r| r.state == RecordingState::Recording);
    let elsewhere = recording
        .filter(|r| r.endpoint != endpoint.id)
        .and_then(|r| snapshot.endpoint(r.endpoint).map(|e| l.endpoint_name(e)));
    if let Some(name) = elsewhere {
        ui.label(RichText::new(t!(l, "recording-elsewhere", name = name)).color(p.warning));
        return;
    }
    // 监测已连通时，以实际连接为准，不按部署状态提示静音。
    let hub_connected = snapshot
        .monitor
        .as_ref()
        .is_some_and(|m| m.endpoint == endpoint.id && m.error.is_none())
        && matches!(
            live.link,
            LinkState::Idle | LinkState::OutOfScope | LinkState::Receiving
        );
    if !endpoint.deployment.entry_present() && !hub_connected {
        ui.label(RichText::new(t!(l, "recording-silent")).color(p.warning));
    }
    ui.horizontal_wrapped(|ui| {
        ui.label(l.capture_summary(&snapshot.capture));
        if ui.small_button(t!(l, "capture-change")).clicked() {
            state.page = Page::Endpoint(Tab::Monitor);
        }
    });
    if records_nothing(&snapshot.capture) {
        ui.label(RichText::new(t!(l, "capture-records-nothing")).color(p.warning));
    }

    let active = recording.is_some();
    ui.add_enabled_ui(!active, |ui| {
        checkbox(ui, &mut state.record_mix, t!(l, "record-mix"));
        checkbox(ui, &mut state.record_raw, t!(l, "record-raw"));
        ui.horizontal(|ui| {
            let label = ui.label(t!(l, "save-to"));
            if state.recordings_dir.is_empty() {
                state.recordings_dir = snapshot.recordings_dir.display().to_string();
            }
            let edit = ui
                .add(
                    egui::TextEdit::singleline(&mut state.recordings_dir)
                        .desired_width(ui.available_width() - 110.0),
                )
                .labelled_by(label.id);
            if edit.lost_focus() {
                out.push(Command::SetRecordingsDir(PathBuf::from(
                    &state.recordings_dir,
                )));
            }
            if ui.button(t!(l, "open-folder")).clicked() {
                out.push(Command::Reveal(PathBuf::from(&state.recordings_dir)));
            }
        });
    });
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        if active {
            if button(ui, &t!(l, "stop-recording"), true, true).clicked() {
                out.push(Command::StopRecording);
            }
            ui.ctx().request_repaint_after(LIVE_REPAINT * 2);
            if let Some(progress) = &live.recording {
                ui.label(
                    RichText::new(t!(
                        l,
                        "recording-progress",
                        duration = duration_text(progress.duration),
                        size = size_text(progress.bytes),
                        gaps = progress.gaps
                    ))
                    .monospace()
                    .color(p.error),
                );
            }
        } else {
            let can = state.record_mix || state.record_raw;
            if button(ui, &t!(l, "start-recording"), true, can).clicked() {
                out.push(Command::SetRecordingsDir(PathBuf::from(
                    &state.recordings_dir,
                )));
                out.push(Command::StartRecording {
                    endpoint: endpoint.id,
                    mix: state.record_mix,
                    raw: state.record_raw,
                });
            }
        }
    });

    if let Some(last) = snapshot
        .recording
        .as_ref()
        .filter(|r| r.endpoint == endpoint.id)
        && let RecordingState::Stopped {
            files,
            progress,
            error,
        } = &last.state
    {
        ui.add_space(6.0);
        if let Some(error) = error {
            let error = l.recording_error(error);
            ui.label(RichText::new(t!(l, "recording-ended-early", error = error)).color(p.error));
        }
        if !files.is_empty() {
            ui.label(t!(
                l,
                "last-recording",
                duration = duration_text(progress.duration),
                size = size_text(progress.bytes),
                gaps = progress.gaps
            ));
            for file in files {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(file.display().to_string())
                            .small()
                            .monospace(),
                    );
                    if ui.small_button(t!(l, "show-file")).clicked() {
                        out.push(Command::Reveal(file.clone()));
                    }
                });
            }
        }
    }
}
