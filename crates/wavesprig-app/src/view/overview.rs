use nsh_base::theme;
use nsh_core::prelude::*;
use wavesprig_control::{
    Action, Command, Deployment, Effect, EffectChain, EffectRole, EndpointId, Health, HubView,
};

use super::{
    Page, Workspace,
    theme::{WARNING, tone},
    widgets::{Kind, button, col, field, heading, hint, notice, section, wrap},
};
use crate::locale::t;

impl Workspace {
    pub(super) fn health(self, id: EndpointId) -> View {
        let health = computed(move || {
            self.state
                .with(|s| s.endpoint(id).map(|e| e.health.clone()))
        });
        let color = computed(move || {
            health.with(|health| {
                health
                    .as_ref()
                    .map_or(theme().muted_foreground, |health| tone(health.tone()))
            })
        });
        let actions = each(
            move || {
                self.state.with(|s| {
                    s.endpoint(id).map_or_else(Vec::new, |endpoint| {
                        endpoint
                            .actions()
                            .into_iter()
                            .enumerate()
                            .map(|(index, action)| {
                                (
                                    action,
                                    index == 0 && !matches!(action, Action::Disable(_)),
                                    matches!(endpoint.health, Health::Overridden),
                                )
                            })
                            .collect()
                    })
                })
            },
            |entry| *entry,
            move |entry, _| {
                let (action, primary, reenable) = entry.get_untracked();
                let l = self.locale();
                let (id, label) = match action {
                    Action::RestartAudio => ("overview-restart", t!(l, "button-restart-audio")),
                    Action::UnprotectAudio => {
                        ("overview-unprotect", t!(l, "button-unprotect-audio"))
                    }
                    Action::Repair(_) if reenable => {
                        ("overview-reenable", t!(l, "button-reenable"))
                    }
                    Action::Repair(_) => ("overview-repair", l.action(action)),
                    Action::Disable(_) => ("overview-disable", l.action(action)),
                    _ => ("overview-action", l.action(action)),
                };
                self.admin(
                    id,
                    label,
                    if primary { Kind::Primary } else { Kind::Normal },
                    action,
                )
            },
        );

        notice(theme().muted_foreground)
            .bg(move || color.get().opacity(0.1))
            .border_color(color)
            .w_full()
            .min_w_0()
            .whitespace_normal()
            .child(dynamic(move || {
                health.with(|health| {
                    let Some(health) = health else {
                        return Vec::new();
                    };
                    let l = self.locale();
                    vec![
                        heading(l.health_title(health))
                            .text_color(tone(health.tone()))
                            .into_element(),
                        text(l.health_reason(health)).into_element(),
                        hint(l.health_advice(health)).into_element(),
                    ]
                })
            }))
            .child(
                wrap()
                    .child(actions)
                    .child(when(
                        move || {
                            health.with(|health| matches!(health, Some(Health::Unknown { .. })))
                        },
                        move || {
                            self.command(
                                "overview-refresh",
                                t!(self.locale(), "refresh"),
                                Kind::Normal,
                                Command::Refresh,
                            )
                        },
                    ))
                    .child(
                        button(
                            "overview-recovery",
                            t!(self.locale(), "go-to-recovery"),
                            Kind::Quiet,
                        )
                        .on_press(move || {
                            self.page.set(Page::Recovery);
                            self.close_panel();
                        }),
                    ),
            )
    }

    pub(super) fn details(self, id: EndpointId) -> View {
        let chain = computed(move || {
            self.state.with(|s| {
                s.endpoint(id).map(|e| {
                    (
                        e.chain.clone(),
                        e.deployment.clone(),
                        matches!(e.health, Health::NotEnabled { .. }),
                    )
                })
            })
        });
        let hub = computed(move || {
            self.state
                .with(|s| s.endpoint(id).and_then(|e| e.hub.clone()))
        });
        col()
            .w_full()
            .min_w_0()
            .gap_4()
            .whitespace_normal()
            .child(self.health(id))
            .child(dynamic(move || {
                chain.with(|snapshot| {
                    snapshot.as_ref().map(|(chain, deployment, _)| {
                        self.overview_signal_path(chain, deployment.entry_present())
                    })
                })
            }))
            .child(dynamic(move || {
                chain.with(|snapshot| {
                    snapshot.as_ref().map(|(chain, deployment, not_enabled)| {
                        self.overview_effect_chain(chain, deployment, *not_enabled)
                    })
                })
            }))
            .child(dynamic(move || {
                hub.with(|hub| self.overview_hub(hub.as_ref()))
            }))
    }

    fn overview_signal_path(self, chain: &EffectChain, entry_present: bool) -> View {
        let l = self.locale();
        let theme = theme();
        let node = |label: String, tap: bool| {
            let (bg, fg) = if tap {
                (theme.primary, theme.primary_foreground)
            } else {
                (theme.secondary, theme.secondary_foreground)
            };
            view()
                .rounded_md()
                .px_2()
                .py_1()
                .max_w_full()
                .text_color(fg)
                .bg(bg)
                .child(text(label))
        };
        let next = |path: View, label, tap| path.child(hint("→")).child(node(label, tap));
        let effect = |path: View, effect: &Effect| {
            let path = if effect.is_ours() {
                next(path, "WaveSprig".to_owned(), true)
            } else {
                path
            };
            match &effect.role {
                EffectRole::Tap => path,
                EffectRole::Foreign => next(path, effect.display_name().to_owned(), false),
                EffectRole::Host { hosted } => next(path, hosted.display_name().to_owned(), false),
            }
        };
        let start = wrap().gap_1().child(node(t!(l, "node-apps"), false));
        let input = chain.pre_mix().iter().fold(start, effect);
        let mix = next(input, t!(l, "node-mix"), false);
        let output = chain.post_mix().fold(mix, effect);
        let path = next(output, t!(l, "node-device"), false);
        let (branch, color) = if entry_present {
            (t!(l, "path-active"), theme.primary)
        } else {
            (t!(l, "path-inactive"), theme.muted_foreground)
        };

        section(t!(l, "signal-path"))
            .child(field(t!(l, "overview-main-path"), path).items_center())
            .child(field(
                t!(l, "overview-tap-branch"),
                text(branch).min_w_0().text_color(color),
            ))
            .child(hint(t!(l, "overview-signal-note")))
    }

    fn overview_effect_chain(
        self,
        chain: &EffectChain,
        deployment: &Deployment,
        not_enabled: bool,
    ) -> View {
        let l = self.locale();
        let mut section = section(t!(l, "chain-title"));
        if chain.modern() {
            section = section.child(self.overview_effects(t!(l, "chain-sfx"), &chain.stream));
            if !chain.mode.is_empty() {
                section = section.child(self.overview_effects(t!(l, "chain-mfx"), &chain.mode));
            }
            if !chain.endpoint.is_empty() {
                section = section.child(self.overview_effects(t!(l, "chain-efx"), &chain.endpoint));
            }
        } else {
            section =
                section.child(self.overview_effects(t!(l, "chain-lfx"), chain.lfx.as_slice()));
            if let Some(gfx) = &chain.gfx {
                section = section
                    .child(self.overview_effects(t!(l, "chain-gfx"), std::slice::from_ref(gfx)));
            }
        }
        section = section.child(field(
            t!(l, "position"),
            text(match chain.our_position() {
                Some(0) => t!(l, "position-first"),
                Some(index) => t!(l, "position-later", position = (index + 1)),
                None => t!(l, "position-none"),
            }),
        ));
        if !chain.store_present {
            section = section.child(field(
                t!(l, "effect-store"),
                text(t!(l, "effect-store-missing")),
            ));
        }
        if chain.effects_disabled {
            section = section.child(field(
                t!(l, "enhancements"),
                text(t!(l, "enhancements-off")).text_color(WARNING),
            ));
        }
        let mut assessment = col().gap_1().child(text(l.assessment(deployment)));
        if let Deployment::Unsupported { reasons } = deployment
            && !not_enabled
        {
            assessment =
                assessment.children(reasons.iter().map(|reason| hint(l.messages.reason(reason))));
        }
        section.child(field(t!(l, "assessment"), assessment))
    }

    fn overview_effects(self, title: String, effects: &[Effect]) -> View {
        let l = self.locale();
        let mut list = col().min_w_0().gap_1();
        if effects.is_empty() {
            list = list.child(hint(t!(l, "none")));
        }
        for (index, effect) in effects.iter().enumerate() {
            let mut entry = wrap().min_w_0().child(
                text(format!("{}. {}", index + 1, l.effect_name(effect)))
                    .min_w_0()
                    .max_w_full()
                    .when(effect.is_ours(), |s| s.font_weight(FontWeight::SEMIBOLD)),
            );
            if effect.is_ours() || effect.display_name() != effect.clsid {
                entry = entry.child(hint(effect.clsid.clone()).min_w_0().max_w_full());
            }
            list = list.child(entry);
        }
        field(title, list)
    }

    fn overview_hub(self, hub: Option<&HubView>) -> View {
        let l = self.locale();
        let section = section(t!(l, "hub-title"));
        let Some(hub) = hub else {
            return section.child(hint(t!(l, "overview-hub-absent")));
        };
        section
            .child(field(
                t!(l, "hub-host"),
                text(
                    hub.host_pid
                        .map_or_else(|| t!(l, "hub-host-none"), |pid| format!("PID {pid}")),
                ),
            ))
            .child(field(
                t!(l, "hub-streams"),
                text(t!(
                    l,
                    "hub-streams-value",
                    open = hub.streams,
                    receiving = hub.receiving,
                    opened = hub.streams_opened,
                    rejected = hub.streams_rejected
                )),
            ))
            .child(field(
                t!(l, "hub-failures"),
                text(match hub.last_failure {
                    Some(failure) => t!(
                        l,
                        "hub-failures-last",
                        count = hub.failures,
                        failure = l.messages.apo_failure(failure.code, failure.hresult)
                    ),
                    None => t!(l, "hub-failures-value", count = hub.failures),
                }),
            ))
    }
}
