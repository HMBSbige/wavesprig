use nsh_base::theme;
use nsh_core::prelude::*;
use wavesprig_control::{Action, Command, ComponentStatus, Reason, Task, TaskState};

use super::{
    Page, Panel, Workspace,
    theme::{GOOD, WARNING},
    widgets::{Kind, badge, heading, hint, notice, wrap},
};
use crate::locale::t;

impl Workspace {
    pub(super) fn banners(self) -> [AnyElement; 5] {
        let task = computed(move || {
            self.state.with(|s| {
                let task = s.task.as_ref()?;
                let name = task
                    .action
                    .endpoint()
                    .and_then(|id| s.endpoint(id))
                    .map(|e| self.locale().endpoint_name(e));
                Some((task.clone(), name, s.system.audio_process_protected))
            })
        });
        let pending = computed(move || self.state.with(|s| s.system.pending));
        let component = computed(move || {
            self.state
                .with(|s| (s.system.component, s.system.install_refused.clone()))
        });
        [
            dynamic(move || self.alerts()),
            when(
                move || {
                    self.panel.get() != Some(Panel::Mix) && self.state.with(|s| s.settings.dirty)
                },
                move || self.unsaved_banner(),
            )
            .into_element(),
            dynamic(move || {
                task.with(|t| {
                    t.as_ref().map(|(task, name, protected)| {
                        self.task_banner(task, name.as_deref(), *protected)
                    })
                })
            }),
            dynamic(move || {
                pending.get().map(|pending| {
                    let l = self.locale();
                    notice(theme().destructive)
                        .child(heading(t!(
                            l,
                            "pending-title",
                            operation = l.messages.operation(pending)
                        )))
                        .child(text(t!(l, "pending-text")))
                        .child(wrap().child(self.admin(
                            "banner-recover",
                            l.action(Action::Recover),
                            Kind::Primary,
                            Action::Recover,
                        )))
                })
            }),
            dynamic(move || {
                component.with(|(status, refused)| self.component_banner(*status, refused))
            }),
        ]
    }

    fn alerts(self) -> Vec<View> {
        let snapshot = self.state.get();
        let l = self.locale();
        let mut banners = Vec::new();

        if let Some(failure) = snapshot
            .recording
            .as_ref()
            .and_then(|r| self.recording_failure(r))
        {
            banners.push(notice(theme().destructive).child(text(failure)));
        }
        if let Some(error) = &snapshot.preferences_error {
            banners.push(notice(WARNING).child(text(t!(
                l,
                "preferences-save-failed",
                error = l.messages.port_error(error)
            ))));
        }
        if !snapshot.inventory_errors.is_empty() {
            banners.push(
                notice(WARNING)
                    .child(heading(t!(l, "inventory-error")))
                    .children(
                        snapshot
                            .inventory_errors
                            .iter()
                            .map(|error| text(l.messages.port_error(error))),
                    ),
            );
        }
        banners
    }

    fn unsaved_banner(self) -> View {
        let note = move || {
            self.state.with(|state| {
                let l = self.locale();
                let settings = &state.settings;
                match &settings.problem {
                    Some(problem) => l.settings_problem(problem),
                    None if settings.changed_on_disk => t!(l, "settings-changed-on-disk"),
                    None => t!(l, "unsaved-mix"),
                }
            })
        };
        notice(WARNING).child(
            wrap()
                .justify_between()
                .child(text(note).flex_1().min_w(px(0.)))
                .child(self.settings_actions()),
        )
    }

    fn task_banner(self, task: &Task, name: Option<&str>, protected: Option<bool>) -> View {
        let l = self.locale();
        let action = l.action(task.action);
        let title = match name {
            Some(name) => format!("{action} · {name}"),
            None => action,
        };
        match &task.state {
            TaskState::Running { step } => notice(theme().primary).child(
                wrap()
                    .child(heading(title).flex_1().min_w(px(0.)))
                    .child(badge(l.step(*step), theme().primary)),
            ),
            TaskState::Cancelled => notice(theme().muted_foreground)
                .child(self.banner_task_header(t!(l, "task-cancelled", title = title))),
            TaskState::Finished(outcome) => {
                let success = outcome.succeeded();
                let color = if success { GOOD } else { theme().destructive };
                let title = if success {
                    t!(l, "task-done", title = title)
                } else {
                    t!(l, "task-failed", title = title)
                };
                let explanation = l.outcome(outcome);
                let mut banner = notice(color)
                    .child(self.banner_task_header(title))
                    .child(text(explanation.summary))
                    .children(explanation.notes.into_iter().map(hint));
                if success
                    && matches!(task.action, Action::Uninstall | Action::FinishUninstall)
                    && protected == Some(false)
                {
                    banner = banner.child(hint(t!(
                        l,
                        "uninstall-protection-hint",
                        page = t!(l, "nav-recovery")
                    )));
                }
                if let Some(next) = outcome.next_action() {
                    banner = banner.child(wrap().child(self.admin(
                        "task-follow-up",
                        l.action(next),
                        if next == Action::FinishUninstall {
                            Kind::Danger
                        } else {
                            Kind::Primary
                        },
                        next,
                    )));
                }
                banner
            }
        }
    }

    fn component_banner(self, status: ComponentStatus, refused: &[Reason]) -> Option<View> {
        let l = self.locale();
        let (color, title, explanation) = match status {
            ComponentStatus::Missing => (
                theme().destructive,
                t!(l, "component-missing-title"),
                t!(l, "component-missing-text"),
            ),
            ComponentStatus::Outdated
                if matches!(self.page.get(), Page::Device | Page::Recovery) =>
            {
                (
                    theme().primary,
                    t!(l, "component-outdated-title"),
                    t!(l, "component-outdated-text"),
                )
            }
            _ => return None,
        };
        Some(
            notice(color)
                .child(heading(title))
                .child(text(explanation))
                .children(refused.iter().map(|reason| {
                    hint(t!(l, "update-refused", reason = l.messages.reason(reason)))
                        .text_color(WARNING)
                }))
                .child(wrap().child(self.admin(
                    "banner-update-component",
                    l.action(Action::UpdateComponent),
                    Kind::Primary,
                    Action::UpdateComponent,
                ))),
        )
    }

    fn banner_task_header(self, title: String) -> View {
        wrap()
            .child(heading(title).flex_1().min_w(px(0.)))
            .child(self.command(
                "task-dismiss",
                t!(self.locale(), "close"),
                Kind::Quiet,
                Command::DismissTask,
            ))
    }
}
