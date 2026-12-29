use std::collections::{BTreeMap, BTreeSet};

use nsh_base::{input, theme};
use nsh_core::prelude::*;
use wavesprig_control::{App, AppName, CaptureMode, Command};

use super::{
    Workspace,
    theme::{GOOD, WARNING},
    widgets::{Kind, badge, button, check, col, hint, notice, radio_group, row, section, tooltip},
};
use crate::locale::t;

impl Workspace {
    pub(super) fn scope(self) -> View {
        let l = self.locale();
        let mode = computed(move || {
            self.latest(|command| match command {
                Command::SetCaptureMode(mode) => Some(*mode),
                _ => None,
            })
            .unwrap_or_else(|| self.state.with(|s| s.capture.rule.mode))
        });
        let accept_guesses = move || {
            self.latest(|command| match command {
                Command::SetAcceptGuesses(accept) => Some(*accept),
                _ => None,
            })
            .unwrap_or_else(|| self.state.with(|s| s.capture.rule.accept_guesses))
        };
        let draft = signal(String::new());
        let note = {
            let l = l.clone();
            text(move || match mode.get() {
                CaptureMode::All => t!(l, "mode-all-note"),
                CaptureMode::Include => t!(l, "mode-include-note"),
                CaptureMode::Exclude => t!(l, "mode-exclude-note"),
                CaptureMode::PerStream => t!(l, "mode-per-stream-main-note"),
            })
            .text_size(px(13.))
            .line_height(px(19.))
            .text_color(theme().muted_foreground)
        };

        col()
            .child(hint(t!(l, "capture-scope-note")))
            .child(
                radio_group(
                    "scope-mode",
                    move || mode.get(),
                    [
                        CaptureMode::All,
                        CaptureMode::Include,
                        CaptureMode::Exclude,
                        CaptureMode::PerStream,
                    ]
                    .into_iter()
                    .map(|mode| (mode, l.capture_mode(mode))),
                    move |mode| self.send(Command::SetCaptureMode(mode)),
                )
                .accessibility_label(t!(l, "capture-scope")),
            )
            .child(note)
            .child(when(
                move || {
                    mode.get() == CaptureMode::PerStream
                        && self.state.with(|s| s.capture.streams.is_empty())
                },
                move || notice(WARNING).child(text(t!(self.locale(), "mode-per-stream-empty"))),
            ))
            .child(when(
                move || matches!(mode.get(), CaptureMode::Include | CaptureMode::Exclude),
                move || {
                    let l = self.locale();
                    col().child(self.scope_app_list(mode, draft)).child(
                        section(t!(l, "capture-guesses"))
                            .child(check(
                                "scope-guesses",
                                t!(l, "accept-guesses"),
                                accept_guesses,
                                move |accept| self.send(Command::SetAcceptGuesses(accept)),
                            ))
                            .child(hint(t!(l, "accept-guesses-note"))),
                    )
                },
            ))
    }

    fn scope_app_list(self, mode: Memo<CaptureMode>, draft: Signal<String>) -> View {
        let l = self.locale();
        let monitored = computed(move || {
            self.state.with(|s| {
                s.monitor
                    .as_ref()
                    .filter(|m| m.error.is_none())
                    .map(|m| m.endpoint)
            })
        });
        // 未回执的取消也要保留该行，允许反选并维持键盘焦点。
        let selected = computed(move || {
            let mut apps = self.state.with(|s| {
                s.capture
                    .rule
                    .apps
                    .iter()
                    .cloned()
                    .map(|app| (app, true))
                    .collect::<BTreeMap<_, _>>()
            });
            self.pending.with(|pending| {
                for (_, command) in pending {
                    if let Command::SelectApp { app, selected } = command {
                        apps.insert(app.clone(), *selected);
                    }
                }
            });
            apps
        });
        let none_selected = move || selected.with(|apps| !apps.values().any(|selected| *selected));
        let select_app = move |app, selected| self.send(Command::SelectApp { app, selected });
        let running_apps = computed(move || {
            let mut apps = BTreeMap::<App, bool>::new();
            if monitored.get().is_some() {
                self.live.with(|live| {
                    for app in &live.apps {
                        *apps.entry(app.app.clone()).or_default() |= app.active;
                    }
                });
            }
            apps
        });
        let apps = computed(move || {
            let mut apps = selected.with(|apps| apps.keys().cloned().collect::<BTreeSet<_>>());
            running_apps.with(|running| apps.extend(running.keys().cloned()));
            apps.into_iter().collect::<Vec<_>>()
        });
        let other_monitor = {
            let l = l.clone();
            computed(move || {
                let endpoint = monitored.get()?;
                if self.selected.get() == Some(endpoint) {
                    return None;
                }
                self.state.with(|s| {
                    s.endpoint(endpoint)
                        .map(|endpoint| t!(l, "monitoring-other", name = l.endpoint_name(endpoint)))
                })
            })
        };
        let list = col()
            .gap(px(2.))
            .child(each(apps, App::clone, move |app, _| {
                let l = self.locale();
                let name = l.messages.app_name(&app.get_untracked());
                let status = computed(move || {
                    match app.with(|app| running_apps.with(|apps| apps.get(app).copied())) {
                        Some(true) => Some((t!(l, "app-active"), GOOD)),
                        None if monitored.get().is_some() => {
                            Some((t!(l, "app-not-running"), theme().muted_foreground))
                        }
                        _ => None,
                    }
                });
                check(
                    &format!("scope-app-{}", app.get_untracked()),
                    name.clone(),
                    move || app.with(|app| selected.with(|apps| apps.get(app) == Some(&true))),
                    move |selected| select_app(app.get_untracked(), selected),
                )
                .grid()
                .grid_template_columns("auto minmax(0, 1fr) auto")
                .w_full()
                .min_w_0()
                .h(px(34.))
                .flex_none()
                .tooltip(tooltip(name))
                .accessibility_description(move || {
                    status.with(|status| {
                        status
                            .as_ref()
                            .map_or_else(String::new, |(label, _)| label.clone())
                    })
                })
                .child(dynamic(move || {
                    status
                        .get()
                        .map(|(label, color)| badge(label, color).ml(auto()).flex_none())
                }))
            }))
            .child(when(
                move || monitored.get().is_none(),
                move || hint(t!(self.locale(), "apps-need-monitor")),
            ))
            .child(when(
                move || monitored.get().is_some() && running_apps.with(BTreeMap::is_empty),
                move || hint(t!(self.locale(), "apps-none-running")),
            ));

        let field = element_ref();
        let error = element_ref();
        let composing = signal(false);
        let valid = computed(move || draft.with(|value| AppName::validate(value.trim()).is_ok()));
        let invalid = computed(move || {
            !composing.get() && !valid.get() && draft.with(|value| !value.trim().is_empty())
        });
        let submit = move || {
            if composing.get_untracked() {
                return;
            }
            let Ok(name) = draft.with_untracked(|value| AppName::new(value.trim())) else {
                return;
            };
            // 连续的提交事件可能仍携带旧文字，只消费一次受控草稿。
            draft.set(String::new());
            select_app(App::Process(name), true);
            field.focus();
        };
        let add = row()
            .child(
                input()
                    .test_id("input-state")
                    .element_ref(&field)
                    .value(draft)
                    .placeholder(t!(l, "add-app-hint"))
                    .label(t!(l, "add-app-hint"))
                    .auto_correct(false)
                    .submit_behavior(SubmitBehavior::Submit)
                    .accessibility_state(move || AccessibilityState {
                        invalid: invalid.get(),
                        ..AccessibilityState::default()
                    })
                    .accessibility_described_by(move || invalid.get().then_some(error))
                    .on_change(move |value: &str| draft.set(value.to_owned()))
                    .on_composition_change(move |composition: &Composition| {
                        composing.set(composition.composing);
                    })
                    .on_submit(move |_: &str| submit())
                    .flex_1()
                    .min_w_0()
                    .h(px(34.))
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(theme().input)
                    .focus(|s| s.border_color(theme().ring)),
            )
            .child(
                button("scope-add-app", t!(l, "add-app"), Kind::Normal)
                    .h(px(34.))
                    .flex_none()
                    .disabled(move || composing.get() || !valid.get())
                    .on_press(submit),
            );

        col()
            .child(dynamic(move || other_monitor.get().map(hint)))
            .child(
                section(t!(l, "capture-apps"))
                    .child(list)
                    .child(add)
                    .child(when(invalid, move || {
                        hint(t!(self.locale(), "add-app-invalid"))
                            .text_color(theme().destructive)
                            .element_ref(&error)
                    }))
                    .child(when(
                        move || none_selected() && mode.get() == CaptureMode::Include,
                        move || {
                            notice(WARNING).child(text(t!(self.locale(), "apps-empty-include")))
                        },
                    ))
                    .child(when(
                        move || none_selected() && mode.get() == CaptureMode::Exclude,
                        move || hint(t!(self.locale(), "apps-empty-exclude")),
                    )),
            )
    }
}
