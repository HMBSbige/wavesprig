use nsh_base::theme;
use nsh_core::prelude::*;
use wavesprig_control::{
    App, CaptureMode, Command, ConfirmError, Monitor, PreviewState, PreviewSupport, Source,
    StreamCapture, StreamKey, StreamRow, StreamState, StreamStats,
};

use super::{
    Panel, Workspace,
    theme::{GOOD, WARNING},
    widgets::{
        Kind, badge, button, check, col, field, glyph, heading, hint, notice, row, section,
        select_button, tooltip, wrap,
    },
};
use crate::locale::t;

impl Workspace {
    pub(super) fn streams(self, monitor: Memo<Option<Monitor>>) -> View {
        let l = self.locale();
        let count = computed(move || self.live.with(|l| l.streams.len()));
        let undecided = computed(move || self.live.with(|l| l.undecided));
        let errors = computed(move || self.live.with(|l| l.identify_errors.clone()));

        col()
            .child(
                row()
                    .justify_between()
                    .child(
                        row()
                            .child(heading(t!(l, "streams")))
                            .child(hint(move || count.get().to_string())),
                    )
                    .child(self.panel_button(
                        "stream-statistics",
                        t!(l, "stream-details"),
                        Panel::Stats,
                    )),
            )
            .child(hint(t!(l, "streams-note")))
            .child(when(
                move || {
                    undecided.get() > 0
                        && self.state.with(|s| {
                            matches!(
                                s.capture.rule.mode,
                                CaptureMode::Include | CaptureMode::Exclude
                            )
                        })
                },
                move || {
                    let l = self.locale();
                    notice(WARNING)
                        .child(text(move || {
                            t!(
                                l,
                                "undecided-hint",
                                text = l.messages.undecided_streams(undecided.get())
                            )
                        }))
                        .child(when(
                            move || self.state.with(|s| !s.capture.rule.accept_guesses),
                            move || {
                                self.command(
                                    "stream-accept-guesses",
                                    t!(self.locale(), "accept-guesses"),
                                    Kind::Quiet,
                                    Command::SetAcceptGuesses(true),
                                )
                            },
                        ))
                },
            ))
            .child(dynamic(move || {
                let l = self.locale();
                errors.with(|errors| {
                    errors
                        .iter()
                        .map(|e| notice(WARNING).child(text(l.messages.identify_error(e))))
                        .collect::<Vec<_>>()
                })
            }))
            .child(dynamic(move || {
                monitor.with(|m| {
                    let Some(monitor) = m else { return Vec::new() };
                    let l = self.locale();
                    let mut messages = Vec::new();
                    if let Some(error) = &monitor.confirm_error {
                        messages.push(
                            notice(theme().destructive)
                                .child(text(l.messages.confirm_error(error)))
                                .into_element(),
                        );
                    }
                    if let Some(message) = l.preview_unavailable(&monitor.preview_support) {
                        messages.push(hint(message).into_element());
                    }
                    if let Some(PreviewState::Failed(error)) =
                        monitor.preview.as_ref().map(|p| &p.state)
                    {
                        messages.push(
                            notice(theme().destructive)
                                .child(text(t!(
                                    l,
                                    "preview-failed",
                                    error = l.messages.port_error(error)
                                )))
                                .into_element(),
                        );
                    }
                    messages
                })
            }))
            .child(when(
                move || count.get() == 0,
                move || hint(t!(self.locale(), "no-streams")),
            ))
            .child(
                col()
                    .gap_0()
                    .border_t_1()
                    .border_color(theme().border)
                    .child(each(
                        move || self.live.with(|live| live.streams.clone()),
                        |stream| stream.key,
                        move |stream, _| self.stream_row(stream, monitor),
                    )),
            )
    }

    fn stream_row(self, stream: ReadSignal<StreamRow>, monitor: Memo<Option<Monitor>>) -> View {
        let l = self.locale();
        let theme = theme();
        let key = stream.with_untracked(|s| s.key);
        let name = computed(move || stream.with(|s| self.locale().stream_name(s)));
        let source = computed(move || stream.with(|s| s.source.clone()));
        let level = computed(move || stream.with(|s| s.level));
        let receiving = computed(move || stream.with(|s| s.receiving));
        let playing =
            computed(move || monitor.with(|m| m.as_ref().is_some_and(|m| m.playing(key))));
        let preview = computed(move || {
            if playing.get() {
                t!(self.locale(), "preview-stop")
            } else {
                t!(self.locale(), "preview")
            }
        });
        let preview_enabled = computed(move || {
            playing.get()
                || monitor.with(|m| {
                    m.as_ref()
                        .is_some_and(|m| m.preview_support == PreviewSupport::Supported)
                })
        });

        wrap()
            .test_id(&format!("stream-{key}"))
            .w_full()
            .min_h(px(64.))
            .flex_none()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(theme.border)
            .hover(|row| row.bg(theme.accent))
            .opacity(move || stream.with(|s| if s.dormant { 0.55_f32 } else { 1. }))
            .child(
                col()
                    .flex_1()
                    .flex_grow(2.)
                    .min_w(px(100.))
                    .gap_1()
                    .child(
                        text(move || name.get())
                            .test_id("stream-name")
                            .font_weight(FontWeight::SEMIBOLD)
                            .truncate()
                            .tooltip(dynamic(move || tooltip(name.get()))),
                    )
                    .child(
                        hint(l.stream_format(stream.with_untracked(|s| s.format)))
                            .text_size(px(12.)),
                    ),
            )
            .child(
                col()
                    .w(px(76.))
                    .flex_none()
                    .items_center()
                    .gap_1()
                    .child(self.source_badge(source))
                    .child(
                        hint(move || {
                            if receiving.get() {
                                t!(self.locale(), "stream-receiving")
                            } else {
                                t!(self.locale(), "stream-idle")
                            }
                        })
                        .text_size(px(12.)),
                    ),
            )
            .child(self.input_level(level))
            .child(self.capture_status(stream, key))
            .child(
                row()
                    .flex_none()
                    .gap_1()
                    .child(
                        select_button("stream-preview", move || preview.get(), playing)
                            .w(px(58.))
                            .px_2()
                            .border_color(AdaptiveColor::TRANSPARENT)
                            .disabled(move || !preview_enabled.get())
                            .on_press(move || {
                                if preview_enabled.get_untracked() {
                                    self.send(Command::TogglePreview(key));
                                }
                            }),
                    )
                    .child(self.panel_button(
                        "stream-source",
                        t!(l, "confirm-source"),
                        Panel::Source(key),
                    )),
            )
    }

    fn capture_status(self, stream: ReadSignal<StreamRow>, key: StreamKey) -> View {
        row()
            .w(px(94.))
            .flex_none()
            .justify_center()
            .text_center()
            .child(
                when(
                    move || {
                        self.state
                            .with(|s| s.capture.rule.mode == CaptureMode::PerStream)
                    },
                    move || {
                        check(
                            "stream-capture",
                            t!(self.locale(), "capture-select"),
                            move || {
                                self.latest(|command| match command {
                                    Command::SelectStream { stream, selected }
                                        if *stream == key =>
                                    {
                                        Some(*selected)
                                    }
                                    _ => None,
                                })
                                .unwrap_or_else(|| {
                                    self.state.with(|s| s.capture.streams.contains(&key))
                                })
                            },
                            move |selected| {
                                self.send(Command::SelectStream {
                                    stream: key,
                                    selected,
                                });
                            },
                        )
                        .h(px(24.))
                        .min_h_0()
                        .py_0()
                    },
                )
                .otherwise(move || {
                    let capture = computed(move || stream.with(|s| s.capture));
                    dynamic(move || {
                        let l = self.locale();
                        let status = row()
                            .test_id("capture-status")
                            .gap_1()
                            .text_size(px(12.))
                            .line_height(px(16.));
                        match capture.get() {
                            StreamCapture::Recorded => status
                                .child(view().size(px(6.)).rounded_full().bg(GOOD))
                                .child(text(t!(l, "capture-recorded"))),
                            StreamCapture::OutOfScope => status
                                .text_color(theme().muted_foreground)
                                .child(text(t!(l, "capture-out-of-scope"))),
                            StreamCapture::Undecided => status
                                .text_color(WARNING)
                                .child(text(t!(l, "capture-undecided"))),
                            StreamCapture::Silent => status
                                .text_color(theme().muted_foreground)
                                .child(text(t!(l, "capture-silent"))),
                        }
                    })
                }),
            )
    }

    fn source_badge(self, source: Memo<Source>) -> AnyElement {
        dynamic(move || {
            source.with(|s| {
                let label = self.locale().messages.attribution_status(s.status());
                match s {
                    Source::Confirmed { .. } => row()
                        .gap_1()
                        .text_size(px(12.))
                        .line_height(px(18.))
                        .child(glyph("\u{e73e}").text_size(px(12.)).text_color(GOOD))
                        .child(text(label)),
                    Source::Guessed(_) => badge(label, WARNING),
                    Source::Unknown => badge(label, theme().muted_foreground),
                }
            })
        })
    }

    pub(super) fn source_panel(self, key: StreamKey) -> View {
        let endpoint = self
            .state
            .with_untracked(|s| s.monitor.as_ref().map(|m| m.endpoint));
        let monitor = computed(move || {
            self.state.with(|s| {
                s.monitor
                    .as_ref()
                    .filter(|m| Some(m.endpoint) == endpoint)
                    .cloned()
            })
        });
        let stream = computed(move || {
            self.live
                .with(|live| live.streams.iter().find(|s| s.key == key).cloned())
        });
        let problem = computed(move || {
            monitor.with(|m| {
                let l = self.locale();
                match m {
                    Some(Monitor {
                        error: Some(error), ..
                    }) => Some((theme().destructive, l.monitor_error(error))),
                    Some(_) if stream.with(Option::is_some) => None,
                    _ => Some((
                        WARNING,
                        l.messages.confirm_error(&ConfirmError::NoStream(key)),
                    )),
                }
            })
        });
        let available = computed(move || problem.with(Option::is_none));
        col()
            .child(dynamic(move || {
                problem
                    .get()
                    .map(|(color, label)| notice(color).child(text(label)))
            }))
            .child(when(available, move || {
                let l = self.locale();
                let source = computed(move || {
                    stream.with(|s| s.as_ref().map_or(Source::Unknown, |s| s.source.clone()))
                });
                let name = computed(move || {
                    stream.with(|s| {
                        s.as_ref()
                            .map_or_else(String::new, |s| self.locale().stream_name(s))
                    })
                });
                let format =
                    stream.with_untracked(|s| s.as_ref().map(|s| l.stream_format(s.format)));
                let choices = computed(move || {
                    stream.with(|s| {
                        let Some(s) = s else { return Vec::new() };
                        self.live.with(|live| source_choices(s, &live.apps))
                    })
                });
                let confirm = move |app| {
                    if available.get_untracked() {
                        self.send(Command::ConfirmSource { stream: key, app });
                        self.close_panel();
                    }
                };
                col()
                    .child(heading(move || name.get()))
                    .child(
                        wrap()
                            .child(self.source_badge(source))
                            .children(format.map(hint)),
                    )
                    .child(hint(move || {
                        source.with(|s| self.locale().messages.attribution_basis(s.status()))
                    }))
                    .child(field(t!(l, "column-slot"), text(key.slot.to_string())))
                    .child(hint(t!(l, "streams-note")))
                    .child(dynamic(move || {
                        monitor.with(|m| {
                            let error = m.as_ref()?.confirm_error.as_ref()?;
                            Some(
                                notice(theme().destructive)
                                    .child(text(self.locale().messages.confirm_error(error))),
                            )
                        })
                    }))
                    .child(
                        section(t!(l, "capture-apps")).child(
                            col()
                                .gap_1()
                                .child(each(
                                    choices,
                                    |(app, _)| app.clone(),
                                    move |choice, _| {
                                        let app = choice.with_untracked(|(app, _)| app.clone());
                                        self.source_choice(app, choice, source, confirm)
                                    },
                                ))
                                .child(when(
                                    move || choices.with(Vec::is_empty),
                                    move || hint(t!(self.locale(), "apps-none-running")),
                                )),
                        ),
                    )
                    .child(when(
                        move || source.with(|s| s.user_confirmed().is_some()),
                        move || {
                            button(
                                "stream-clear-source",
                                t!(self.locale(), "confirm-clear"),
                                Kind::Quiet,
                            )
                            .on_press(move || confirm(None))
                        },
                    ))
            }))
    }

    fn source_choice(
        self,
        app: App,
        choice: ReadSignal<(App, bool)>,
        source: Memo<Source>,
        confirm: impl Fn(Option<App>) + 'static,
    ) -> View {
        let label = computed(move || {
            choice.with(|(app, _)| {
                let l = self.locale();
                let name = l.messages.app_name(app);
                if source.with(|s| matches!(s,Source::Guessed(guess) if guess==app)) {
                    t!(l, "confirm-guess", app = name)
                } else {
                    name
                }
            })
        });
        let selected =
            move || choice.with(|(app, _)| source.with(|s| s.user_confirmed() == Some(app)));
        view()
            .style_when(
                move || choice.with(|(_, divider)| *divider),
                |s| s.pt_2().border_t_1().border_color(theme().border),
            )
            .child(
                select_button(
                    &format!("stream-source-app-{app}"),
                    move || label.get(),
                    selected,
                )
                .w_full()
                .min_w_0()
                .justify_start()
                .tooltip(dynamic(move || tooltip(label.get())))
                .on_press(move || confirm(Some(app.clone()))),
            )
    }

    pub(super) fn statistics(self) -> View {
        let l = self.locale();
        let totals = computed(move || self.live.with(|l| l.totals));
        let rows = computed(move || {
            self.live.with(|live| {
                live.streams
                    .iter()
                    .filter_map(|s| {
                        let stats = s.stats?;
                        Some((s.key, self.locale().stream_name(s), s.format, stats))
                    })
                    .collect::<Vec<_>>()
            })
        });
        col()
            .child(hint(move || {
                let total = totals.get();
                t!(
                    l,
                    "stream-totals",
                    gaps = total.gaps,
                    lost = total.lost_frames,
                    overruns = total.overruns,
                    reanchors = total.reanchors,
                    late = total.late_frames
                )
            }))
            .child(when(
                move || rows.with(Vec::is_empty),
                move || hint(t!(self.locale(), "stream-statistics-empty")),
            ))
            .child(each(
                rows,
                |(key, ..)| *key,
                move |stream, _| {
                    let l = self.locale();
                    let (key, _, format, _) = stream.get_untracked();
                    let state = computed(move || stream.with(|(_, _, _, s)| s.state));
                    let metric = |label: String, value: fn(StreamStats) -> String| {
                        col()
                            .gap_0()
                            .child(hint(label))
                            .child(text(move || stream.with(|(_, _, _, s)| value(*s))))
                    };
                    col()
                        .pt_3()
                        .border_t_1()
                        .border_color(theme().border)
                        .child(heading(move || stream.with(|(_, name, ..)| name.clone())))
                        .child(
                            wrap()
                                .child(hint(format!("{} {}", t!(l, "column-slot"), key.slot)))
                                .child(hint(l.stream_format(format))),
                        )
                        .child(
                            view()
                                .grid()
                                .grid_cols(4)
                                .gap_2()
                                .child(
                                    col()
                                        .gap_0()
                                        .items_start()
                                        .child(hint(t!(l, "status")))
                                        .child(dynamic(move || {
                                            let l = self.locale();
                                            match state.get() {
                                                StreamState::Receiving => {
                                                    badge(t!(l, "stream-receiving"), GOOD)
                                                }
                                                StreamState::Idle => badge(
                                                    t!(l, "stream-idle"),
                                                    theme().muted_foreground,
                                                ),
                                                StreamState::Draining => badge(
                                                    t!(l, "stream-draining"),
                                                    theme().muted_foreground,
                                                ),
                                            }
                                        })),
                                )
                                .child(metric(t!(l, "column-drift"), |s| {
                                    let drift = (s.drift_ppm * 10.).round() / 10. + 0.;
                                    format!("{drift:+.1} ppm")
                                }))
                                .child(metric(t!(l, "column-buffer"), |s| {
                                    format!("{:.0} ms", s.buffered * 1000.)
                                }))
                                .child(metric(t!(l, "column-gaps"), |s| {
                                    s.counters.gaps.to_string()
                                }))
                                .child(metric(t!(l, "column-lost"), |s| {
                                    s.counters.lost_frames.to_string()
                                }))
                                .child(metric(t!(l, "column-overruns"), |s| {
                                    s.counters.overruns.to_string()
                                }))
                                .child(metric(t!(l, "column-reanchors"), |s| {
                                    s.counters.reanchors.to_string()
                                }))
                                .child(metric(t!(l, "column-late"), |s| {
                                    s.counters.late_frames.to_string()
                                })),
                        )
                },
            ))
    }
}

// 优先列出已确认项和候选，再用分隔线区分其余运行中的应用。
fn source_choices(stream: &StreamRow, apps: &[wavesprig_control::RunningApp]) -> Vec<(App, bool)> {
    let mut choices = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for app in stream
        .source
        .user_confirmed()
        .into_iter()
        .chain(&stream.candidates)
    {
        if seen.insert(app) {
            choices.push((app.clone(), false));
        }
    }
    let split = choices.len();
    for entry in apps {
        if seen.insert(&entry.app) {
            choices.push((entry.app.clone(), split > 0 && split == choices.len()));
        }
    }
    choices
}
