use nsh_base::theme;
use nsh_core::prelude::*;
use wavesprig_control::{Command, Endpoint, EndpointId, Health, LinkState};

use super::{
    Panel, Workspace, monitor,
    theme::{GOOD, WARNING, accent},
    widgets::{
        Kind, badge, caption, card, clipped, col, glyph, heading, hint, notice, page_title, row,
        wrap,
    },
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
        let mut details = caption(row())
            .w_full()
            .min_w_0()
            .gap_3()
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
            details = details.child(badge(t!(l, "default"), accent).flex_none());
        }
        col()
            .gap_1()
            .min_w_0()
            .child(page_title(clipped(l.endpoint_name(endpoint))).test_id("device-name"))
            .child(details)
    }

    pub(super) fn device(self, id: EndpointId) -> View {
        let l = self.locale();
        let monitored = computed(move || self.state.with(|s| monitor(s, id).cloned()));
        let active =
            computed(move || monitored.with(|m| m.as_ref().is_some_and(|m| m.error.is_none())));
        let needs_attention = computed(move || {
            self.state.with(|s| {
                s.endpoint(id).is_some_and(|e| {
                    !matches!(e.health, Health::Waiting | Health::Receiving { .. })
                })
            })
        });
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

        let feedback = dynamic(move || {
            monitored.with(|session| {
                let Some(session) = session else {
                    let start = if needs_attention.get() {
                        Kind::Normal
                    } else {
                        Kind::Primary
                    };
                    return Some(self.device_idle(id, start));
                };
                let error = session.error.as_ref()?;
                let l = self.locale();
                Some(
                    notice(theme().destructive)
                        .child(text(l.monitor_error(error)))
                        .child(hint(t!(l, "monitor-retry-hint"))),
                )
            })
        });
        col()
            .gap_4()
            .min_w_0()
            .child(when(needs_attention, move || self.health(id)))
            .child(
                card()
                    .child(
                        wrap().justify_between().child(session).child(
                            self.panel_button(
                                "capture-scope",
                                move || self.locale().capture_mode(mode.get()),
                                Panel::Scope,
                            )
                            .child(glyph("\u{e70d}")),
                        ),
                    )
                    .child(feedback),
            )
            .child(when(active, move || {
                [self.streams(monitored), self.output()]
            }))
    }

    fn device_idle(self, id: EndpointId, start: Kind) -> View {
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
            .child(text(t!(l, "monitor-intro-hint")).text_color(theme().muted_foreground))
            .child(
                wrap()
                    .child(
                        self.command(
                            "monitor-start",
                            t!(l, "start-monitor"),
                            start,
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
