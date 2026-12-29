use std::sync::Arc;

use nsh_base::theme;
use nsh_core::prelude::*;
use wavesprig_control::{Command, ObsAction, ObsView, PluginState};

use super::{
    Workspace,
    theme::{GOOD, WARNING},
    widgets::{Kind, badge, col, field, hint, notice, path_label, section, wrap},
};
use crate::locale::t;

impl Workspace {
    pub(super) fn obs(self) -> View {
        let obs = computed(move || self.state.with(|s| s.obs.clone()));
        view().w_full().min_w(px(0.)).child(
            when(
                move || obs.with(Option::is_some),
                move || {
                    let l = self.locale();
                    col()
                        .gap(px(16.))
                        .child(
                            col()
                                .child(hint(t!(l, "obs-intro")))
                                .child(hint(t!(l, "obs-sources"))),
                        )
                        .child(self.obs_installs(obs))
                        .child(self.obs_plugin(obs))
                },
            )
            .otherwise(move || hint(t!(self.locale(), "obs-checking"))),
        )
    }

    fn obs_installs(self, obs: Memo<Option<Arc<ObsView>>>) -> View {
        let l = self.locale();
        let installs = computed(move || obs.with(|obs| obs.as_ref().map(|o| o.installs.clone())));
        let errors =
            computed(move || obs.with(|obs| obs.as_ref().map(|o| o.detection_errors.clone())));
        section(t!(l, "obs-installs"))
            .child(dynamic(move || {
                let l = self.locale();
                installs.with(|installs| {
                    let Some(installs) = installs else {
                        return Vec::new();
                    };
                    if installs.is_empty() {
                        return vec![view().child(hint(t!(l, "obs-none")))];
                    }
                    installs
                        .iter()
                        .map(|install| {
                            let name = match install.version {
                                Some([a, b, c, _]) => {
                                    t!(l, "obs-version", version = format!("{a}.{b}.{c}"))
                                }
                                None => t!(l, "obs-version-unknown"),
                            };
                            let title = wrap()
                                .child(text(name).font_weight(FontWeight::SEMIBOLD))
                                .child(badge(
                                    l.obs_source(install.source),
                                    theme().muted_foreground,
                                ));
                            col().gap(px(4.)).child(title).child(
                                path_label(&install.path)
                                    .test_id(&format!("obs-path-{}", install.path.display()))
                                    .text_size(px(13.))
                                    .text_color(theme().muted_foreground),
                            )
                        })
                        .collect()
                })
            }))
            .child(dynamic(move || {
                let l = self.locale();
                errors.with(|errors| {
                    errors
                        .as_ref()
                        .filter(|errors| !errors.is_empty())
                        .map(|errors| {
                            notice(WARNING).children(
                                errors
                                    .iter()
                                    .map(|error| text(l.messages.port_error(error))),
                            )
                        })
                })
            }))
            .child(wrap().child(self.command(
                "obs-detect",
                t!(l, "obs-detect"),
                Kind::Normal,
                Command::Obs(ObsAction::Refresh),
            )))
    }

    fn obs_plugin(self, obs: Memo<Option<Arc<ObsView>>>) -> View {
        let l = self.locale();
        let plugin = computed(move || obs.with(|obs| obs.as_ref().map(|o| o.plugin)));
        let installed = computed(move || {
            plugin.with(|plugin| plugin.is_some_and(|p| p != PluginState::NotInstalled))
        });
        let path = computed(move || obs.with(|obs| obs.as_ref().map(|o| o.plugin_dir.clone())));
        let result =
            computed(move || obs.with(|obs| obs.as_ref().and_then(|o| o.last_result.clone())));
        section(t!(l, "obs-plugin"))
            .child(
                field(
                    t!(l, "status"),
                    wrap().child(dynamic(move || {
                        let l = self.locale();
                        plugin.get().map(|plugin| {
                            let (label, color) = match plugin {
                                PluginState::NotInstalled => {
                                    (t!(l, "plugin-not-installed"), theme().muted_foreground)
                                }
                                PluginState::Outdated => (t!(l, "plugin-outdated"), WARNING),
                                PluginState::Current => (t!(l, "plugin-current"), GOOD),
                            };
                            badge(label, color)
                        })
                    })),
                )
                .items_center(),
            )
            .child(field(
                t!(l, "plugin-location"),
                dynamic(move || {
                    path.with(|path| {
                        path.as_ref()
                            .map(|path| path_label(path).test_id("obs-plugin-path"))
                    })
                }),
            ))
            .child(when(installed, move || {
                hint(t!(self.locale(), "obs-close-first"))
            }))
            .child(
                wrap()
                    .child(dynamic(move || {
                        let l = self.locale();
                        let label = if installed.get() {
                            t!(l, "update-plugin")
                        } else {
                            t!(l, "install-plugin")
                        };
                        self.command(
                            "obs-install-plugin",
                            label,
                            Kind::Primary,
                            Command::Obs(ObsAction::Install),
                        )
                        .disabled(move || {
                            plugin.with(|p| p.is_none_or(|p| p == PluginState::Current))
                        })
                    }))
                    .child(
                        self.command(
                            "obs-remove-plugin",
                            t!(l, "remove-plugin"),
                            Kind::Danger,
                            Command::Obs(ObsAction::Remove),
                        )
                        .disabled(move || !installed.get()),
                    ),
            )
            .child(dynamic(move || {
                let l = self.locale();
                result.with(|result| {
                    result.as_ref().map(|result| {
                        notice(if result.succeeded() {
                            GOOD
                        } else {
                            theme().destructive
                        })
                        .child(text(l.obs_result(result)))
                    })
                })
            }))
            .child(hint(t!(l, "obs-no-admin")))
    }
}
