use nsh_base::theme;
use nsh_core::prelude::*;
use wavesprig_control::{Command, Endpoint, EndpointId, Health, LinkState};

use super::{
    Panel, Workspace, monitor,
    theme::{GOOD, WARNING},
    widgets::{Kind, badge, clipped, col, glyph, heading, hint, notice, row, wrap},
};
use crate::locale::t;

impl Workspace {
    pub(super) fn device_header(self, id: EndpointId) -> View {
        let l = self.locale();
        row()
            .gap_3()
            .child(view().min_w_0().flex_1().child(dynamic(move || {
                self.state
                    .with(|s| s.endpoint(id).map(|endpoint| self.device_title(endpoint)))
            })))
            .child(
                row()
                    .flex_none()
                    .child(when(
                        move || self.state.with(|s| monitor(s, id).is_some()),
                        move || {
                            self.command(
                                "monitor-stop",
                                t!(self.locale(), "stop-monitor"),
                                Kind::Quiet,
                                Command::StopMonitor,
                            )
                            .disabled(move || self.state.with(|s| s.is_recording()))
                        },
                    ))
                    .child(self.panel_button(
                        "device-details",
                        t!(l, "device-details"),
                        Panel::Details,
                    )),
            )
    }

    fn device_title(self, endpoint: &Endpoint) -> View {
        let l = self.locale();
        let mut details = row()
            .w_full()
            .min_w_0()
            .gap_3()
            .text_size(px(13.))
            .text_color(theme().muted_foreground);
        if !endpoint.device.is_empty()
            && !endpoint.name.is_empty()
            && !endpoint.name.contains(&endpoint.device)
        {
            details = details.child(
                clipped(endpoint.device.clone())
                    .flex_shrink(1.)
                    .test_id("device-model"),
            );
        }
        if let Some(format) = endpoint.format {
            details = details.child(text(l.stream_format(format)).flex_none());
        }
        if endpoint.is_default {
            details = details.child(badge(t!(l, "default"), theme().primary).flex_none());
        }
        col()
            .gap_1()
            .min_w_0()
            .child(
                clipped(l.endpoint_name(endpoint))
                    .test_id("device-name")
                    .text_size(px(22.))
                    .line_height(px(30.))
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .child(details)
    }

    pub(super) fn device(self, id: EndpointId) -> View {
        let l = self.locale();
        let monitored = computed(move || self.state.with(|s| monitor(s, id).cloned()));
        let active =
            computed(move || monitored.with(|m| m.as_ref().is_some_and(|m| m.error.is_none())));
        let mode = computed(move || self.state.with(|s| s.capture.rule.mode));
        let session = wrap()
            .min_w_0()
            .child(heading(t!(l, "local-capture")))
            .child(when(active, move || {
                let link = computed(move || self.live.with(|live| live.link.clone()));
                dynamic(move || {
                    link.with(|link| {
                        let color = match link {
                            LinkState::OutOfScope => WARNING,
                            LinkState::Receiving => GOOD,
                            _ => theme().muted_foreground,
                        };
                        badge(self.locale().link(link), color).max_w_full()
                    })
                })
            }));

        col()
            .gap_5()
            .min_w_0()
            .child(when(
                move || {
                    self.state.with(|s| {
                        s.endpoint(id).is_some_and(|e| {
                            !matches!(e.health, Health::Waiting | Health::Receiving { .. })
                        })
                    })
                },
                move || self.health(id),
            ))
            .child(
                wrap()
                    .border_t_1()
                    .border_color(theme().border)
                    .pt_4()
                    .justify_between()
                    .child(session)
                    .child(
                        self.panel_button(
                            "capture-scope",
                            move || self.locale().capture_mode(mode.get()),
                            Panel::Scope,
                        )
                        .child(glyph("\u{e70d}")),
                    ),
            )
            .child(
                when(active, move || [self.streams(monitored), self.output()]).otherwise(
                    move || {
                        when(
                            move || self.state.with(|s| monitor(s, id).is_some()),
                            move || {
                                notice(theme().destructive)
                                    .child(text(move || {
                                        self.state.with(|s| {
                                            monitor(s, id)
                                                .and_then(|m| m.error.as_ref())
                                                .map_or_else(String::new, |error| {
                                                    self.locale().monitor_error(error)
                                                })
                                        })
                                    }))
                                    .child(hint(t!(self.locale(), "monitor-retry-hint")))
                            },
                        )
                        .otherwise(move || self.device_idle(id))
                    },
                ),
            )
    }

    fn device_idle(self, id: EndpointId) -> View {
        let l = self.locale();
        let feedback = computed(move || {
            self.state.with(|s| {
                let session = s.monitor.as_ref()?;
                let l = self.locale();
                if session.endpoint == id {
                    session
                        .error
                        .as_ref()
                        .map(|error| (true, l.monitor_error(error)))
                } else if session.error.is_none() {
                    s.endpoint(session.endpoint).map(|other| {
                        (
                            false,
                            t!(l, "monitoring-other", name = l.endpoint_name(other)),
                        )
                    })
                } else {
                    None
                }
            })
        });
        col()
            .gap_3()
            .child(hint(t!(l, "monitor-intro-hint")))
            .child(
                wrap()
                    .child(
                        self.command(
                            "monitor-start",
                            t!(l, "start-monitor"),
                            Kind::Primary,
                            Command::StartMonitor(id),
                        )
                        .disabled(move || self.state.with(|s| s.is_recording())),
                    )
                    .child(self.panel_button("mix", t!(l, "mix-settings"), Panel::Mix)),
            )
            .child(dynamic(move || {
                feedback.with(|feedback| {
                    feedback.as_ref().map(|(error, message)| {
                        if *error {
                            text(message.clone()).text_color(theme().destructive)
                        } else {
                            hint(message.clone())
                        }
                    })
                })
            }))
    }
}
