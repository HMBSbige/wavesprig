use std::collections::{BTreeMap, BTreeSet};

use eframe::egui::containers::menu::MenuButton;
use eframe::egui::{
    self, Button, CollapsingHeader, ComboBox, FontId, Key, Label, Margin, RichText, Role,
    ScrollArea, Sense, Sides, TextEdit, Ui, WidgetInfo, vec2,
};
use wavesprig_control::{
    App, AppName, CaptureMode, CaptureRule, Command, Endpoint, Level, LinkState, Live, Monitor,
    OutputLayout, PreviewState, RecordingState, Snapshot, Source, StreamCapture, StreamRow,
    StreamState,
};

use super::banner;
use super::theme::{Palette, card};
use super::widgets::{
    LEVEL_WIDTH, button, checkbox, choice, fields, meter, note, section, section_card, stream_level,
};
use super::{LIVE_REPAINT, UiState};
use crate::locale::{Locale, t};

const ROWS_MAX_HEIGHT: f32 = 400.0;
const LINE_HEIGHT: f32 = 21.0;
const ROW_MARGIN: i8 = 4;
const ROW_SPACING: f32 = 2.0;
const ROW_HEIGHT: f32 = 2.0 * LINE_HEIGHT + 2.0 * ROW_MARGIN as f32;

fn channel_names(l: &Locale, layout: OutputLayout) -> Vec<String> {
    let mut names = vec![t!(l, "channel-left"), t!(l, "channel-right")];
    if layout != OutputLayout::Stereo {
        names.extend([t!(l, "channel-center"), t!(l, "channel-lfe")]);
        if layout == OutputLayout::Surround71 {
            names.extend([t!(l, "channel-back-left"), t!(l, "channel-back-right")]);
        }
        names.extend([t!(l, "channel-side-left"), t!(l, "channel-side-right")]);
    }
    names
}

pub(super) fn show(
    ui: &mut Ui,
    snapshot: &Snapshot,
    live: &Live,
    endpoint: &Endpoint,
    state: &mut UiState,
    l: &Locale,
    out: &mut Vec<Command>,
) {
    let monitor = snapshot
        .monitor
        .as_ref()
        .filter(|m| m.endpoint == endpoint.id && m.error.is_none());
    card(ui, |ui| {
        session(ui, snapshot, live, endpoint, monitor.is_some(), l, out);
    });
    ui.add_space(12.0);
    card(ui, |ui| {
        scope(ui, snapshot, live, monitor.is_some(), state, l, out);
    });
    let Some(monitor) = monitor else {
        return;
    };
    if !ui.ctx().input(|i| i.viewport().minimized.unwrap_or(false)) {
        ui.ctx().request_repaint_after(LIVE_REPAINT);
    }
    ui.add_space(12.0);
    card(ui, |ui| streams(ui, snapshot, live, monitor, l, out));
    ui.add_space(12.0);
    section_card(ui, &t!(l, "output-levels"), |ui| {
        let names = channel_names(l, live.layout);
        if live.levels.is_empty() {
            for name in &names {
                meter(ui, l, name, 0.0, 0.0);
            }
        }
        for (i, Level { peak, rms }) in live.levels.iter().enumerate() {
            meter(ui, l, names.get(i).map_or("?", String::as_str), *peak, *rms);
        }
    });
}

fn session(
    ui: &mut Ui,
    snapshot: &Snapshot,
    live: &Live,
    endpoint: &Endpoint,
    running: bool,
    l: &Locale,
    out: &mut Vec<Command>,
) {
    let p = Palette::of(ui);
    let recording = snapshot
        .recording
        .as_ref()
        .is_some_and(|r| r.state == RecordingState::Recording);
    let monitor = snapshot.monitor.as_ref();
    section(ui, &t!(l, "monitor-session"));
    ui.horizontal_wrapped(|ui| {
        if running {
            let stop = button(ui, &t!(l, "stop-monitor"), false, !recording);
            let stop = stop.on_disabled_hover_text(t!(l, "stop-monitor-blocked"));
            if stop.clicked() {
                out.push(Command::StopMonitor);
            }
            let (text, ok) = l.link(&live.link);
            let color = match live.link {
                LinkState::OutOfScope => p.warning,
                _ if ok => p.good,
                _ => p.weak,
            };
            ui.label(RichText::new(text).color(color));
            return;
        }
        if button(ui, &t!(l, "start-monitor"), true, !recording).clicked() {
            out.push(Command::StartMonitor(endpoint.id));
        }
        if let Some(m) = monitor.filter(|m| m.endpoint == endpoint.id)
            && let Some(error) = &m.error
        {
            ui.label(RichText::new(l.monitor_error(error)).color(p.error));
        } else if let Some(other) = monitor
            .filter(|m| m.endpoint != endpoint.id)
            .and_then(|m| snapshot.endpoint(m.endpoint))
        {
            let name = l.endpoint_name(other);
            ui.label(RichText::new(t!(l, "monitoring-other", name = name)).color(p.weak));
        }
    });
}

fn scope(
    ui: &mut Ui,
    snapshot: &Snapshot,
    live: &Live,
    running: bool,
    state: &mut UiState,
    l: &Locale,
    out: &mut Vec<Command>,
) {
    let p = Palette::of(ui);
    let capture = &snapshot.capture;
    let mut rule = capture.rule.clone();
    section(ui, &t!(l, "capture-scope"));
    note(ui, &t!(l, "capture-scope-note"));
    ui.add_space(4.0);
    fields("capture-scope").show(ui, |ui| {
        choice(
            ui,
            t!(l, "capture-mode"),
            ComboBox::from_id_salt("capture-mode").width(180.0),
            &mut rule.mode,
            [
                CaptureMode::All,
                CaptureMode::Include,
                CaptureMode::Exclude,
                CaptureMode::PerStream,
            ],
            |mode| l.capture_mode(mode),
        );
        let text = match rule.mode {
            CaptureMode::All => t!(l, "mode-all-note"),
            CaptureMode::Include => t!(l, "mode-include-note"),
            CaptureMode::Exclude => t!(l, "mode-exclude-note"),
            CaptureMode::PerStream => t!(l, "mode-per-stream-note"),
        };
        ui.label("");
        ui.label(RichText::new(text).small().color(p.weak));
        ui.end_row();
        if rule.mode == CaptureMode::PerStream && capture.streams.is_empty() {
            ui.label("");
            ui.label(
                RichText::new(t!(l, "mode-per-stream-empty"))
                    .small()
                    .color(p.warning),
            );
            ui.end_row();
        }
        if matches!(rule.mode, CaptureMode::Include | CaptureMode::Exclude) {
            ui.vertical(|ui| {
                ui.add_space(1.0);
                ui.label(t!(l, "capture-apps"))
            });
            ui.vertical(|ui| {
                app_list(
                    ui,
                    running.then_some(live),
                    &capture.rule.apps,
                    &mut rule,
                    state,
                    l,
                );
            });
            ui.end_row();
            ui.label(t!(l, "capture-guesses"));
            checkbox(ui, &mut rule.accept_guesses, t!(l, "accept-guesses"));
            ui.end_row();
            ui.label("");
            ui.label(
                RichText::new(t!(l, "accept-guesses-note"))
                    .small()
                    .color(p.weak),
            );
            ui.end_row();
        }
    });
    if let Some(error) = &capture.save_error {
        let error = l.messages.port_error(error);
        ui.label(RichText::new(t!(l, "preferences-save-failed", error = error)).color(p.error));
    }
    if rule != capture.rule {
        out.push(Command::SetCaptureRule(rule));
    }
}

fn app_list(
    ui: &mut Ui,
    live: Option<&Live>,
    saved: &BTreeSet<App>,
    rule: &mut CaptureRule,
    state: &mut UiState,
    l: &Locale,
) {
    let p = Palette::of(ui);
    ui.spacing_mut().item_spacing.y = 2.0;
    ui.spacing_mut().interact_size.y = 22.0;
    // 值为是否正在发声；已保存而没有会话的应用为 `None`。
    let mut apps = BTreeMap::new();
    if let Some(live) = live {
        for app in &live.apps {
            apps.insert(&app.app, Some(app.active));
        }
    }
    for app in saved {
        apps.entry(app).or_insert(None);
    }
    for (app, active) in apps {
        ui.horizontal(|ui| {
            let mut on = rule.apps.contains(app);
            if checkbox(ui, &mut on, l.messages.app_name(app)).changed() {
                if on {
                    rule.apps.insert(app.clone());
                } else {
                    rule.apps.remove(app);
                }
            }
            match active {
                Some(true) => {
                    ui.label(
                        RichText::new(format!("● {}", t!(l, "app-active")))
                            .small()
                            .color(p.good),
                    );
                }
                None if live.is_some() => {
                    ui.label(
                        RichText::new(t!(l, "app-not-running"))
                            .small()
                            .color(p.weak),
                    );
                }
                _ => {}
            }
        });
    }
    match live {
        None => {
            ui.label(
                RichText::new(t!(l, "apps-need-monitor"))
                    .small()
                    .color(p.weak),
            );
        }
        Some(live) if live.apps.is_empty() => {
            ui.label(
                RichText::new(t!(l, "apps-none-running"))
                    .small()
                    .color(p.weak),
            );
        }
        _ => {}
    }
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        let edit = ui.add(
            TextEdit::singleline(&mut state.app_input)
                .hint_text(t!(l, "add-app-hint"))
                .desired_width(240.0),
        );
        if edit.changed() {
            state.app_input_invalid = false;
        }
        let entered = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        let input = state.app_input.trim();
        let add = ui.add_enabled(!input.is_empty(), Button::new(t!(l, "add-app")));
        if (add.clicked() || entered) && !input.is_empty() {
            match AppName::new(input) {
                Ok(name) => {
                    rule.apps.insert(App::Process(name));
                    state.app_input.clear();
                }
                Err(_) => state.app_input_invalid = true,
            }
        }
    });
    if state.app_input_invalid {
        ui.label(
            RichText::new(t!(l, "add-app-invalid"))
                .small()
                .color(p.error),
        );
    }
    if rule.apps.is_empty() {
        let (text, color) = match rule.mode {
            CaptureMode::Include => (t!(l, "apps-empty-include"), p.warning),
            _ => (t!(l, "apps-empty-exclude"), p.weak),
        };
        ui.label(RichText::new(text).small().color(color));
    }
}

fn streams(
    ui: &mut Ui,
    snapshot: &Snapshot,
    live: &Live,
    monitor: &Monitor,
    l: &Locale,
    out: &mut Vec<Command>,
) {
    let p = Palette::of(ui);
    let rule = &snapshot.capture.rule;
    ui.horizontal(|ui| {
        section(ui, &t!(l, "streams"));
        if !live.streams.is_empty() {
            ui.label(RichText::new(live.streams.len().to_string()).color(p.weak));
        }
    });
    note(ui, &t!(l, "streams-note"));
    if live.undecided > 0 && matches!(rule.mode, CaptureMode::Include | CaptureMode::Exclude) {
        ui.add_space(4.0);
        banner::frame(ui, p.warning, |ui| {
            ui.horizontal_wrapped(|ui| {
                let text = l.messages.undecided_streams(live.undecided);
                ui.label(t!(l, "undecided-hint", text = text));
                if !rule.accept_guesses && ui.small_button(t!(l, "accept-guesses")).clicked() {
                    out.push(Command::SetCaptureRule(CaptureRule {
                        accept_guesses: true,
                        ..rule.clone()
                    }));
                }
            });
        });
    }
    for error in &live.identify_errors {
        ui.label(RichText::new(l.messages.identify_error(error)).color(p.warning));
    }
    if let Some(failure) = &monitor.confirm_error {
        ui.label(RichText::new(l.confirm_failure(failure)).color(p.error));
    }
    if let Some(reason) = l.preview_unavailable(&monitor.preview_support) {
        ui.label(RichText::new(reason).small().color(p.weak));
    }
    if let Some(preview) = &monitor.preview
        && let PreviewState::Failed(error) = &preview.state
    {
        let error = l.messages.port_error(error);
        ui.label(RichText::new(t!(l, "preview-failed", error = error)).color(p.error));
    }
    ui.add_space(4.0);
    if live.streams.is_empty() {
        note(ui, &t!(l, "no-streams"));
    } else {
        let context = RowContext {
            per_stream: rule.mode == CaptureMode::PerStream,
            snapshot,
            live,
            monitor,
            chip: chip_width(ui, l),
        };
        // `show_rows` 按外层的行距计算各行位置与总高，须与行间实际的行距一致。
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = ROW_SPACING;
            ScrollArea::vertical()
                .id_salt("stream-rows")
                .max_height(ROWS_MAX_HEIGHT)
                // 内层列表不能被外层滚动区剩余的高度截断。
                .min_scrolled_height(ROWS_MAX_HEIGHT)
                .auto_shrink([false, true])
                .show_rows(ui, ROW_HEIGHT, live.streams.len(), |ui, range| {
                    for (i, stream) in live
                        .streams
                        .iter()
                        .enumerate()
                        .take(range.end)
                        .skip(range.start)
                    {
                        stream_row(ui, stream, i, &context, l, out);
                    }
                });
        });
    }
    ui.add_space(2.0);
    CollapsingHeader::new(RichText::new(t!(l, "stream-details")).color(p.weak))
        .id_salt("stream-details")
        .show(ui, |ui| details(ui, live, l));
}

struct RowContext<'a> {
    per_stream: bool,
    snapshot: &'a Snapshot,
    live: &'a Live,
    monitor: &'a Monitor,
    chip: f32,
}

fn chip_width(ui: &Ui, l: &Locale) -> f32 {
    use wavesprig_control::AttributionStatus as S;
    let font = FontId::proportional(12.0);
    [
        S::Unknown,
        S::Guessed(&App::SystemSounds),
        S::Confirmed {
            app: &App::SystemSounds,
            by: wavesprig_control::ConfirmedBy::User,
        },
    ]
    .into_iter()
    .map(|s| {
        let text = l.messages.attribution_status(s);
        ui.painter()
            .layout_no_wrap(text, font.clone(), egui::Color32::WHITE)
            .size()
            .x
    })
    .fold(0.0, f32::max)
        + 14.0
}

fn stream_row(
    ui: &mut Ui,
    row: &StreamRow,
    index: usize,
    context: &RowContext<'_>,
    l: &Locale,
    out: &mut Vec<Command>,
) {
    let p = Palette::of(ui);
    let fill = if index % 2 == 1 {
        p.tint(p.neutral)
    } else {
        egui::Color32::TRANSPARENT
    };
    egui::Frame::NONE
        .fill(fill)
        .corner_radius(5)
        .inner_margin(Margin::symmetric(8, ROW_MARGIN))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.set_height(2.0 * LINE_HEIGHT);
            if row.dormant {
                ui.multiply_opacity(0.55);
            }
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.spacing_mut().interact_size.y = 20.0;
            Sides::new()
                .height(LINE_HEIGHT)
                .shrink_left()
                .truncate()
                .show(
                    ui,
                    |ui| {
                        stream_level(ui, l, row.level);
                        source(ui, row, context.chip, l);
                    },
                    |ui| {
                        confirm_menu(ui, row, context, l, out);
                        preview_button(ui, row, context.monitor, l, out);
                    },
                );
            ui.horizontal(|ui| {
                ui.set_height(LINE_HEIGHT);
                ui.add_space(LEVEL_WIDTH + ui.spacing().item_spacing.x);
                if context.per_stream {
                    let mut on = context.snapshot.capture.streams.contains(&row.key);
                    let text = RichText::new(t!(l, "capture-select")).small();
                    if checkbox(ui, &mut on, text).changed() {
                        out.push(Command::SelectStream {
                            stream: row.key,
                            selected: on,
                        });
                    }
                } else {
                    let (text, color) = match row.capture {
                        StreamCapture::Recorded => (t!(l, "capture-recorded"), p.good),
                        StreamCapture::OutOfScope => (t!(l, "capture-out-of-scope"), p.weak),
                        StreamCapture::Undecided => (t!(l, "capture-undecided"), p.warning),
                        StreamCapture::Silent => (t!(l, "capture-silent"), p.weak),
                    };
                    ui.label(RichText::new(text).small().color(color));
                }
                let receiving = if row.receiving {
                    t!(l, "stream-receiving")
                } else {
                    t!(l, "stream-idle")
                };
                let facts = format!("·  {}  ·  {receiving}", l.stream_format(row.format));
                ui.add(Label::new(RichText::new(facts).small().color(p.weak)).truncate());
            });
        });
}

fn source(ui: &mut Ui, row: &StreamRow, chip: f32, l: &Locale) {
    let p = Palette::of(ui);
    let status = row.source.status();
    let color = match row.source {
        Source::Confirmed { .. } => p.good,
        Source::Guessed(_) => p.warning,
        Source::Unknown => p.neutral,
    };
    let label = l.messages.attribution_status(status);
    let (rect, response) = ui.allocate_exact_size(vec2(chip, 18.0), Sense::hover());
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        painter.add(super::widgets::badge_frame(ui, color).paint(rect));
        let galley = painter.layout_no_wrap(label.clone(), FontId::proportional(12.0), color);
        painter.galley(rect.center() - galley.size() / 2.0, galley, color);
    }
    let basis = l.messages.attribution_basis(status);
    response.widget_info(|| WidgetInfo::labeled(Role::Label, true, &label));
    response.on_hover_text(basis);
    let (name, color) = match &row.source {
        Source::Confirmed { app, .. } | Source::Guessed(app) => {
            (l.messages.app_name(app), p.strong)
        }
        Source::Unknown => {
            let text = match row.candidates.len() {
                0 => t!(l, "source-no-clue"),
                1..=3 => t!(l, "source-candidates", apps = l.apps(row.candidates.iter())),
                count => t!(l, "source-many", count = count),
            };
            (text, p.weak)
        }
    };
    ui.add(Label::new(RichText::new(name).color(color)).truncate());
}

fn preview_button(
    ui: &mut Ui,
    row: &StreamRow,
    monitor: &Monitor,
    l: &Locale,
    out: &mut Vec<Command>,
) {
    let p = Palette::of(ui);
    let playing = monitor
        .preview
        .as_ref()
        .is_some_and(|v| v.stream == row.key && v.state == PreviewState::Playing);
    let unavailable = l.preview_unavailable(&monitor.preview_support);
    let button = if playing {
        let text = RichText::new(t!(l, "preview-stop")).color(p.on_accent);
        Button::new(text).small().fill(p.accent)
    } else {
        Button::new(t!(l, "preview")).small()
    };
    let response = ui.add_enabled(unavailable.is_none(), button);
    let response = match unavailable {
        Some(reason) => response.on_disabled_hover_text(reason),
        None => response,
    };
    if response.clicked() {
        out.push(Command::Preview((!playing).then_some(row.key)));
    }
}

fn confirm_menu(
    ui: &mut Ui,
    row: &StreamRow,
    context: &RowContext<'_>,
    l: &Locale,
    out: &mut Vec<Command>,
) {
    let p = Palette::of(ui);
    let text = RichText::new(t!(l, "confirm-source"));
    MenuButton::from_button(Button::new(text).small()).ui(ui, |ui| {
        let confirmed = row.source.user_confirmed();
        let guess = match &row.source {
            Source::Guessed(app) => Some(app),
            _ => None,
        };
        let extra = confirmed.filter(|a| !row.candidates.contains(a));
        let first_empty = extra.is_none() && row.candidates.is_empty();
        let mut others = context
            .live
            .apps
            .iter()
            .map(|a| &a.app)
            .filter(|a| Some(*a) != extra && !row.candidates.contains(a))
            .peekable();
        ui.set_min_width(200.0);
        let mut choose = |ui: &mut Ui, app: &App| {
            let name = if Some(app) == guess {
                t!(l, "confirm-guess", app = l.messages.app_name(app))
            } else {
                l.messages.app_name(app)
            };
            if ui
                .add(Button::selectable(confirmed == Some(app), name))
                .clicked()
            {
                out.push(Command::ConfirmSource {
                    stream: row.key,
                    app: Some(app.clone()),
                });
                ui.close();
            }
        };
        for app in extra.into_iter().chain(&row.candidates) {
            choose(ui, app);
        }
        if others.peek().is_some() {
            if !first_empty {
                ui.separator();
            }
            for app in others {
                choose(ui, app);
            }
        } else if first_empty {
            ui.label(RichText::new(t!(l, "apps-none-running")).color(p.weak));
        }
        if confirmed.is_some() {
            ui.separator();
            if ui.button(t!(l, "confirm-clear")).clicked() {
                out.push(Command::ConfirmSource {
                    stream: row.key,
                    app: None,
                });
                ui.close();
            }
        }
    });
}

fn details(ui: &mut Ui, live: &Live, l: &Locale) {
    let p = Palette::of(ui);
    let mut rows = live
        .streams
        .iter()
        .filter_map(|r| r.stats.as_ref().map(|s| (r, s)))
        .peekable();
    if rows.peek().is_some() {
        ScrollArea::horizontal()
            .id_salt("stream-stats")
            .show(ui, |ui| {
                egui::Grid::new("stream-stats-grid")
                    .num_columns(9)
                    .striped(true)
                    .spacing(vec2(18.0, 6.0))
                    .show(ui, |ui| {
                        for title in [
                            t!(l, "column-slot"),
                            t!(l, "column-format"),
                            t!(l, "column-state"),
                            t!(l, "column-drift"),
                            t!(l, "column-buffer"),
                            t!(l, "column-gaps"),
                            t!(l, "column-lost"),
                            t!(l, "column-overruns"),
                            t!(l, "column-reanchors"),
                        ] {
                            ui.label(RichText::new(title).small().strong().color(p.weak));
                        }
                        ui.end_row();
                        for (row, s) in rows {
                            ui.label(row.key.slot.to_string());
                            ui.label(l.stream_format(row.format));
                            let (state, color) = match s.state {
                                StreamState::Receiving => (t!(l, "stream-receiving"), p.good),
                                StreamState::Idle => (t!(l, "stream-idle"), p.weak),
                                StreamState::Draining => (t!(l, "stream-draining"), p.weak),
                            };
                            ui.label(RichText::new(state).color(color));
                            // 舍入到零时显示 +0.0 而不是 -0.0。
                            let drift = (s.drift_ppm * 10.0).round() / 10.0 + 0.0;
                            ui.label(RichText::new(format!("{drift:+.1} ppm")).monospace());
                            ui.label(
                                RichText::new(format!("{:.0} ms", s.buffered * 1000.0)).monospace(),
                            );
                            let c = &s.counters;
                            for value in [c.gaps, c.lost_frames, c.overruns, c.reanchors] {
                                ui.label(RichText::new(value.to_string()).monospace());
                            }
                            ui.end_row();
                        }
                    });
            });
    }
    let c = &live.totals;
    ui.label(
        RichText::new(t!(
            l,
            "stream-totals",
            gaps = c.gaps,
            lost = c.lost_frames,
            overruns = c.overruns,
            reanchors = c.reanchors,
            late = c.late_frames
        ))
        .small()
        .color(p.weak),
    );
}
