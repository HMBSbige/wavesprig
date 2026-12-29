use nsh_base::{progress, theme};
use nsh_core::prelude::*;
use wavesprig_control::{CloseState, Command, UpdateState};

use super::{
    Workspace,
    theme::{GOOD, WARNING},
    widgets::{Kind, button, check, col, field, heading, hint, notice, section, wrap},
};
use crate::locale::t;

impl Workspace {
    pub(super) fn updates(self) -> View {
        let l = self.locale();
        let status = computed(move || {
            let l = self.locale();
            self.state.with(|s| match &s.update.state {
                UpdateState::Checking { manual: true, .. } => {
                    Some((t!(l, "update-checking"), theme().foreground))
                }
                UpdateState::CheckFailed { error, .. } => Some((
                    format!(
                        "{} {}",
                        t!(l, "update-check-failed"),
                        l.messages.port_error(error)
                    ),
                    theme().destructive,
                )),
                UpdateState::UpToDate => Some((t!(l, "update-up-to-date"), GOOD)),
                UpdateState::Available(_) | UpdateState::Checking { known: Some(_), .. } => {
                    Some((t!(l, "update-available"), theme().primary))
                }
                _ => None,
            })
        });
        section(t!(l, "nav-update"))
            .child(field(
                t!(l, "update-current-version"),
                text(env!("CARGO_PKG_VERSION")),
            ))
            .child(dynamic(move || {
                status.with(|status| {
                    status.as_ref().map(|(label, color)| {
                        field(
                            t!(self.locale(), "status"),
                            text(label.clone()).text_color(*color),
                        )
                    })
                })
            }))
            .child(when(
                move || {
                    self.state
                        .with(|s| matches!(s.update.state, UpdateState::Installed))
                },
                move || notice(WARNING).child(text(t!(self.locale(), "update-installed-unsaved"))),
            ))
            .child(
                wrap()
                    .child(
                        self.command(
                            "update-check-now",
                            t!(l, "update-check-now"),
                            Kind::Normal,
                            Command::CheckForUpdates,
                        )
                        .disabled(move || self.state.with(|s| !s.update.state.can_check())),
                    )
                    .child(check(
                        "update-auto-check",
                        t!(l, "update-auto-check"),
                        move || {
                            self.latest(|command| match command {
                                Command::SetAutoUpdateCheck(enabled) => Some(*enabled),
                                _ => None,
                            })
                            .unwrap_or_else(|| self.state.with(|s| s.update.auto_check))
                        },
                        move |checked| self.send(Command::SetAutoUpdateCheck(checked)),
                    )),
            )
            .child(hint(t!(l, "update-auto-check-note")))
            .child(when(
                move || self.state.with(|s| s.update.state.release().is_some()),
                move || self.update_release(),
            ))
    }

    fn update_release(self) -> View {
        let version = computed(move || {
            self.state
                .with(|s| s.update.state.release().map(|release| release.version))
        });
        col()
            .border_t_1()
            .border_color(theme().border)
            .pt(px(12.))
            .child(dynamic(move || {
                version.get().map(|version| {
                    heading(t!(
                        self.locale(),
                        "nav-update-available",
                        version = version.to_string()
                    ))
                })
            }))
            .child(when(
                move || self.state.with(|s| s.settings.dirty),
                move || notice(WARNING).child(text(t!(self.locale(), "update-unsaved"))),
            ))
            .child(when(
                move || {
                    self.state
                        .with(|s| matches!(s.update.state, UpdateState::Downloading { .. }))
                },
                move || self.update_download(),
            ))
            .child(when(
                move || {
                    self.state
                        .with(|s| matches!(s.update.state, UpdateState::Installing(_)))
                },
                move || {
                    let label = t!(self.locale(), "update-installing");
                    progress()
                        .test_id("update-installing-progress")
                        .indeterminate(true)
                        .accessibility_label(label.clone())
                        .child(text(label).text_color(theme().primary))
                },
            ))
            .child(when(
                move || self.state.with(|s| !s.update.state.installing()),
                move || self.update_ready(),
            ))
    }

    fn update_ready(self) -> View {
        let failure = computed(move || {
            self.state.with(|s| match &s.update.state {
                UpdateState::InstallFailed { error, .. } => Some(error.clone()),
                _ => None,
            })
        });
        let size = computed(move || {
            self.state
                .with(|s| s.update.state.release().map(|release| release.size))
        });
        let blocked = computed(move || self.state.with(|s| (s.is_recording(), s.busy())));
        let retry = computed(move || failure.with(Option::is_some));
        col()
            .child(dynamic(move || {
                let l = self.locale();
                failure.with(|failure| match failure {
                    Some(error) => {
                        Some(notice(theme().destructive).child(text(l.update_error(error))))
                    }
                    None => size.get().map(|size| {
                        view().child(hint(t!(
                            l,
                            "update-install-note",
                            size = update_size_text(size)
                        )))
                    }),
                })
            }))
            .child(dynamic(move || {
                let l = self.locale();
                let label = match blocked.get() {
                    (true, _) => t!(l, "update-blocked-recording"),
                    (false, true) => t!(l, "update-blocked-task"),
                    (false, false) => return None,
                };
                Some(notice(WARNING).child(text(label)))
            }))
            .child(dynamic(move || {
                let l = self.locale();
                let (install, page) = if retry.get() {
                    (t!(l, "update-retry"), t!(l, "update-download-page"))
                } else {
                    (t!(l, "update-install"), t!(l, "update-release-notes"))
                };
                wrap()
                    .child(
                        self.command(
                            "update-install",
                            install,
                            Kind::Primary,
                            Command::InstallUpdate,
                        )
                        .disabled(move || self.state.with(|s| !s.can_install_update())),
                    )
                    .child(
                        button("update-release-page", page, Kind::Normal)
                            .disabled(move || self.state.with(|s| s.close != CloseState::Open))
                            .on_press(move || {
                                let state = self.state.get_untracked();
                                if state.close != CloseState::Open
                                    || state.update.state.installing()
                                {
                                    return;
                                }
                                let Some(release) = state.update.state.release() else {
                                    return;
                                };
                                let opened = open_url(release.page());
                                spawn(async move {
                                    if !opened.await {
                                        self.show_error(t!(self.locale(), "update-page-failed"))
                                            .await;
                                    }
                                });
                            }),
                    )
            }))
    }

    fn update_download(self) -> View {
        let l = self.locale();
        let download = computed(move || {
            self.state.with(|s| match &s.update.state {
                UpdateState::Downloading { release, received } => (*received, release.size),
                _ => (0, 0),
            })
        });
        let label = computed(move || {
            let (received, size) = download.get();
            t!(
                self.locale(),
                "update-downloading",
                received = update_size_text(received),
                size = update_size_text(size)
            )
        });
        col()
            .child(
                progress()
                    .test_id("update-download-progress")
                    .value(move || {
                        let (received, size) = download.get();
                        if size == 0 {
                            0.
                        } else {
                            (received.min(size) as f64 / size as f64 * 100.) as f32
                        }
                    })
                    .indeterminate(move || download.get().1 == 0)
                    .accessibility_label(move || Some(label.get().into()))
                    .w_full()
                    .track_style(|s| {
                        s.w_full()
                            .h(px(6.))
                            .rounded(px(3.))
                            .overflow_hidden()
                            .bg(theme().border)
                    })
                    .indicator_style(move |s| {
                        let s = s.h_full().bg(theme().primary);
                        if download.get().1 == 0 {
                            s.w(relative(0.35))
                        } else {
                            s
                        }
                    }),
            )
            .child(wrap().child(text(move || label.get())).child(self.command(
                "update-cancel",
                t!(l, "cancel"),
                Kind::Normal,
                Command::CancelUpdate,
            )))
    }
}

fn update_size_text(bytes: u64) -> String {
    let mib = bytes as f64 / (1024.0 * 1024.0);
    if mib >= 1024.0 {
        format!("{:.2} GiB", mib / 1024.0)
    } else {
        format!("{mib:.1} MiB")
    }
}
