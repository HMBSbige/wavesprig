use std::time::Duration;

use nsh_base::theme;
use nsh_core::prelude::*;
use wavesprig_control::{CaptureMode, CloseState, Command, EndpointId, LinkState, RecordingState};

use super::{
    Panel, Workspace, monitor,
    theme::WARNING,
    widgets::{
        Kind, button, check, clipped, col, field, glyph, hint, notice, path_label, row, wrap,
    },
};
use crate::locale::t;

impl Workspace {
    pub(crate) fn recording_failure(
        self,
        recording: &wavesprig_control::Recording,
    ) -> Option<String> {
        let error = recording.error()?;
        let l = self.locale();
        let name = self.state.with(|state| {
            state.endpoint(recording.endpoint).map_or_else(
                || recording.endpoint.to_string(),
                |endpoint| l.endpoint_name(endpoint),
            )
        });
        Some(t!(
            l,
            "recording-ended-early",
            name = name,
            error = l.recording_error(error)
        ))
    }

    pub(super) fn recorder(self, id: EndpointId) -> View {
        let l = self.locale();
        let format = computed(move || {
            let l = self.locale();
            match (self.record_mix.get(), self.record_raw.get()) {
                (true, true) => t!(l, "record-both"),
                (true, false) => t!(l, "record-mix-short"),
                (false, true) => t!(l, "record-raw-short"),
                (false, false) => t!(l, "record-format-required"),
            }
        });
        let summary = computed(move || {
            let l = self.locale();
            t!(l, "capture-summary", scope = self.recording_summary())
        });
        Self::recording_bar()
            .child(
                row()
                    .child(
                        self.panel_button(
                            "recording-options",
                            move || format.get(),
                            Panel::Recording,
                        )
                        .flex_none()
                        .accessibility_description(t!(l, "recorder"))
                        .child(glyph("\u{e70e}")),
                    )
                    .child(dynamic(move || {
                        clipped(summary.get())
                            .test_id("recording-scope-summary")
                            .flex_1()
                            .text_size(px(13.))
                            .text_color(theme().muted_foreground)
                    }))
                    .child(
                        button("recording-start", t!(l, "start-recording"), Kind::Primary)
                            .flex_none()
                            .child(
                                view()
                                    .size(px(9.))
                                    .bg(theme().primary_foreground)
                                    .rounded_full(),
                            )
                            .disabled(move || {
                                !self.state.with(|state| state.can_record(id))
                                    || !(self.record_mix.get() || self.record_raw.get())
                            })
                            .on_press(move || {
                                let mix = self.record_mix.get_untracked();
                                let raw = self.record_raw.get_untracked();
                                if self.state.get_untracked().can_record(id) && (mix || raw) {
                                    self.send(Command::StartRecording {
                                        endpoint: id,
                                        mix,
                                        raw,
                                    });
                                }
                            }),
                    ),
            )
            .child(self.recording_notices())
    }

    pub(super) fn recording_status(self) -> View {
        Self::recording_bar()
            .child(self.recording_running(false))
            .child(self.recording_notices())
    }

    pub(super) fn recording_options(self) -> View {
        let l = self.locale();
        let active = computed(move || self.state.with(|state| state.is_recording()));
        let choosing = signal(false);
        let summary = computed(move || self.recording_summary());
        let directory = computed(move || self.state.with(|state| state.recordings_dir.clone()));
        let stopped = computed(move || {
            self.state.with(|state| {
                let recording = state.recording.as_ref()?;
                match &recording.state {
                    RecordingState::Stopped {
                        files, progress, ..
                    } => Some((files.clone(), progress.clone())),
                    RecordingState::Recording => None,
                }
            })
        });
        let scope = row()
            .child(dynamic(move || {
                clipped(summary.get())
                    .test_id("recording-selection")
                    .flex_1()
            }))
            .child(
                self.panel_button("recording-scope", t!(l, "capture-change"), Panel::Scope)
                    .flex_none(),
            );
        let formats = wrap()
            .gap_4()
            .child(
                check(
                    "recording-mix",
                    t!(l, "record-mix-short"),
                    move || self.record_mix.get(),
                    move |checked| {
                        if !self.state.get_untracked().is_recording() {
                            self.record_mix.set(checked);
                        }
                    },
                )
                .disabled(active),
            )
            .child(
                check(
                    "recording-raw",
                    t!(l, "record-raw-short"),
                    move || self.record_raw.get(),
                    move |checked| {
                        if !self.state.get_untracked().is_recording() {
                            self.record_raw.set(checked);
                        }
                    },
                )
                .disabled(active),
            );
        let folder = wrap()
            .child(
                button(
                    "recording-choose-folder",
                    t!(l, "choose-folder"),
                    Kind::Normal,
                )
                .disabled(move || {
                    active.get()
                        || choosing.get()
                        || self.state.with(|s| s.close != CloseState::Open)
                })
                .on_press(move || self.recording_choose_directory(choosing)),
            )
            .child(
                button("recording-open-folder", t!(l, "open-folder"), Kind::Quiet)
                    .disabled(move || self.state.with(|s| s.close != CloseState::Open))
                    .on_press(move || {
                        self.browse(self.state.get_untracked().recordings_dir.clone(), open_path);
                    }),
            );
        col()
            .gap_3()
            .child(when(active, move || self.recording_running(true)))
            .child(field(t!(l, "capture-scope"), scope).items_center())
            .child(self.recording_notices())
            .child(field(
                t!(l, "record-format"),
                col()
                    .child(formats)
                    .child(hint(t!(l, "record-format-hint")).whitespace_normal()),
            ))
            .child(when(
                move || !self.record_mix.get() && !self.record_raw.get(),
                move || notice(WARNING).child(text(t!(self.locale(), "record-format-required"))),
            ))
            .child(field(
                t!(l, "save-to"),
                col()
                    .child(dynamic(move || {
                        path_label(&directory.get()).test_id("recording-path")
                    }))
                    .child(folder),
            ))
            .child(when(
                move || stopped.with(Option::is_some),
                move || {
                    col()
                        .pt_3()
                        .border_t_1()
                        .border_color(theme().border)
                        .child(
                            text(move || {
                                stopped.with(|recording| {
                                    recording
                                        .as_ref()
                                        .map_or_else(String::new, |(_, progress)| {
                                            t!(
                                                self.locale(),
                                                "last-recording",
                                                duration = duration_text(progress.duration),
                                                size = size_text(progress.bytes),
                                                gaps = progress.gaps
                                            )
                                        })
                                })
                            })
                            .text_size(px(13.))
                            .line_height(px(19.))
                            .text_color(theme().muted_foreground),
                        )
                        .child(each(
                            move || {
                                stopped.with(|recording| {
                                    recording
                                        .as_ref()
                                        .map_or_else(Vec::new, |(files, _)| files.clone())
                                })
                            },
                            Clone::clone,
                            move |file, index| {
                                let file = file.get_untracked();
                                let index = index.get_untracked();
                                let label = path_label(&file)
                                    .test_id(&format!("recording-path-{index}"))
                                    .flex_1()
                                    .text_size(px(13.));
                                let show = button(
                                    &format!("recording-show-file-{index}"),
                                    t!(self.locale(), "show-file"),
                                    Kind::Quiet,
                                )
                                .flex_none()
                                .disabled(move || self.state.with(|s| s.close != CloseState::Open))
                                .on_press(move || self.browse(file.clone(), reveal_path));
                                row().child(label).child(show)
                            },
                        ))
                },
            ))
    }

    fn recording_bar() -> View {
        let theme = theme();
        col()
            .w_full()
            .flex_none()
            .px_6()
            .py_3()
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.card)
            .text_color(theme.card_foreground)
    }

    fn recording_running(self, in_panel: bool) -> View {
        let l = self.locale();
        let device = computed(move || {
            let l = self.locale();
            self.state.with(|state| {
                state.recording.as_ref().map(|recording| {
                    let name = state.endpoint(recording.endpoint).map_or_else(
                        || recording.endpoint.to_string(),
                        |endpoint| l.endpoint_name(endpoint),
                    );
                    t!(l, "recording-device", name = name)
                })
            })
        });
        let progress = computed(move || {
            let l = self.locale();
            self.live.with(|live| {
                live.recording.as_ref().map(|progress| {
                    t!(
                        l,
                        "recording-progress",
                        duration = duration_text(progress.duration),
                        size = size_text(progress.bytes),
                        gaps = progress.gaps
                    )
                })
            })
        });
        let status = col()
            .gap_1()
            .flex_1()
            .min_w_0()
            .child(dynamic(move || {
                device
                    .get()
                    .map(|name| clipped(name).test_id("recording-device"))
            }))
            .child(when(
                move || progress.with(Option::is_some),
                move || {
                    text(move || progress.get().unwrap_or_default()).text_color(theme().destructive)
                },
            ));
        row()
            .justify_between()
            .child(status)
            .when(!in_panel, |bar| {
                bar.child(
                    self.panel_button("recording-options", t!(l, "recorder"), Panel::Recording)
                        .flex_none(),
                )
            })
            .child(
                self.command(
                    if in_panel {
                        "recording-options-stop"
                    } else {
                        "recording-stop"
                    },
                    t!(l, "stop-recording"),
                    Kind::Danger,
                    Command::StopRecording,
                )
                .disabled(move || !self.state.with(|state| state.is_recording()))
                .flex_none(),
            )
    }

    fn recording_target(self) -> Option<EndpointId> {
        self.state
            .with(|state| state.recording_endpoint())
            .or_else(|| self.selected.get())
    }

    fn stream_count(self) -> usize {
        self.state.with(|state| {
            if self
                .recording_target()
                .is_some_and(|id| monitor(state, id).is_some())
            {
                state.capture.streams.len()
            } else {
                0
            }
        })
    }

    fn recording_summary(self) -> String {
        self.state.with(|state| {
            self.locale()
                .capture_summary(&state.capture.rule, self.stream_count())
        })
    }

    fn recording_notices(self) -> impl IntoElement {
        let notices = computed(move || {
            self.state.with(|state| {
                let rule = &state.capture.rule;
                let empty = match rule.mode {
                    CaptureMode::Include => rule.apps.is_empty(),
                    CaptureMode::PerStream => self.stream_count() == 0,
                    CaptureMode::All | CaptureMode::Exclude => false,
                };
                let silent = self
                    .recording_target()
                    .and_then(|id| state.endpoint(id))
                    .is_some_and(|endpoint| {
                        let connected = monitor(state, endpoint.id).is_some()
                            && self.live.with(|live| {
                                matches!(
                                    live.link,
                                    LinkState::Idle | LinkState::OutOfScope | LinkState::Receiving
                                )
                            });
                        !endpoint.deployment.entry_present() && !connected
                    });
                (empty, silent)
            })
        });
        when(
            move || notices.with(|&(empty, silent)| empty || silent),
            move || {
                col()
                    .child(when(
                        move || notices.with(|&(empty, _)| empty),
                        move || {
                            notice(WARNING)
                                .child(text(t!(self.locale(), "capture-records-nothing")))
                        },
                    ))
                    .child(when(
                        move || notices.with(|&(_, silent)| silent),
                        move || notice(WARNING).child(text(t!(self.locale(), "recording-silent"))),
                    ))
            },
        )
    }

    fn recording_choose_directory(self, choosing: Signal<bool>) {
        let state = self.state.get_untracked();
        if choosing.get_untracked() || state.is_recording() || state.close != CloseState::Open {
            return;
        }
        choosing.set(true);
        let paths = file_dialog()
            .title(t!(self.locale(), "choose-folder"))
            .directory(state.recordings_dir.clone())
            .open_folder();
        spawn(async move {
            match paths.await {
                Ok(Some(path)) => {
                    if self
                        .state
                        .with_untracked(|s| !s.is_recording() && s.close == CloseState::Open)
                    {
                        self.send(Command::SetRecordingsDir(path));
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    self.show_error(format!(
                        "{}\n{error}",
                        t!(self.locale(), "choose-folder-error")
                    ))
                    .await;
                }
            }
            choosing.set(false);
        });
    }
}

fn duration_text(duration: Duration) -> String {
    let seconds = duration.as_secs();
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

fn size_text(bytes: u64) -> String {
    let mib = bytes as f64 / (1024.0 * 1024.0);
    if mib >= 1024.0 {
        format!("{:.2} GiB", mib / 1024.0)
    } else {
        format!("{mib:.1} MiB")
    }
}
