use nsh_base::theme;
use nsh_core::prelude::*;
use wavesprig_control::{Action, CloseState, Command};

use super::{
    Workspace,
    theme::WARNING,
    widgets::{Kind, button, col, field, hint, path_label, row, section, wrap},
};
use crate::locale::t;

impl Workspace {
    pub(super) fn recovery(self) -> View {
        let l = self.locale();
        let system = computed(move || self.state.with(|s| s.system.clone()));
        let environment = section(t!(l, "environment")).child(dynamic(move || {
            let l = self.locale();
            system.with(|system| {
                let signature = match system.apo_signature {
                    Some(signature) => l.messages.signature(signature),
                    None => t!(l, "apo-unknown-signature"),
                };
                let component = col()
                    .gap(px(4.))
                    .children(system.registered.iter().map(|path| {
                        path_label(path.as_ref())
                            .test_id(&format!("component-path-{path}"))
                            .text_size(px(13.))
                            .text_color(theme().muted_foreground)
                    }))
                    .child(text(l.component(system.component)).text_color(
                        if system.component.needs_update() {
                            WARNING
                        } else {
                            theme().foreground
                        },
                    ));
                let pending = match system.pending {
                    Some(operation) => text(t!(
                        l,
                        "pending-yes",
                        operation = l.messages.operation(operation)
                    ))
                    .text_color(theme().destructive),
                    None => text(t!(l, "none")),
                };
                vec![
                    field(t!(l, "embedded-apo"), text(signature)),
                    field(t!(l, "component"), component),
                    field(t!(l, "pending-operation"), pending),
                ]
            })
        }));

        col()
            .gap(px(20.))
            .child(environment)
            .child(self.recovery_actions())
            .child(self.recovery_report())
            .child(self.recovery_settings())
    }

    fn recovery_actions(self) -> View {
        let l = self.locale();
        let protected = computed(move || self.state.with(|s| s.system.audio_process_protected));
        let blocks = computed(move || self.state.with(|s| s.system.protection_blocks.clone()));
        section(t!(l, "recovery-actions"))
            .child(dynamic(move || {
                let l = self.locale();
                let Some(protected) = protected.get() else {
                    return view().child(hint(t!(l, "protection-unknown")));
                };
                let (action, label, status, explanation) = if protected {
                    (
                        Action::UnprotectAudio,
                        t!(l, "button-unprotect-audio"),
                        t!(l, "protection-on"),
                        t!(l, "protection-on-text"),
                    )
                } else {
                    (
                        Action::ProtectAudio,
                        l.action(Action::ProtectAudio),
                        t!(l, "protection-off"),
                        t!(l, "protection-off-text"),
                    )
                };
                let details = col()
                    .gap(px(4.))
                    .child(text(status))
                    .child(hint(explanation))
                    .child(dynamic(move || {
                        let l = self.locale();
                        blocks.with(|blocks| {
                            blocks
                                .iter()
                                .map(|block| {
                                    hint(t!(
                                        l,
                                        "protection-blocked",
                                        reason = l.messages.protection_block(block)
                                    ))
                                    .text_color(WARNING)
                                })
                                .collect::<Vec<_>>()
                        })
                    }));
                self.recovery_action("recovery-protection", label, action, details)
            }))
            .child(self.recovery_action(
                "recovery-restart-audio",
                t!(l, "button-restart-audio"),
                Action::RestartAudio,
                hint(t!(l, "restart-text")),
            ))
            .child(self.recovery_action(
                "recovery-uninstall",
                t!(l, "button-uninstall"),
                Action::Uninstall,
                hint(t!(l, "uninstall-text")),
            ))
    }

    fn recovery_action(
        self,
        id: &str,
        label: String,
        action: Action,
        details: impl IntoElement,
    ) -> View {
        let kind = if action == Action::Uninstall {
            Kind::Danger
        } else {
            Kind::Normal
        };
        row()
            .items_start()
            .gap(px(12.))
            .child(self.admin(id, label, kind, action).w(px(248.)).flex_none())
            .child(view().flex_1().min_w(px(0.)).child(details))
    }

    fn recovery_report(self) -> View {
        let l = self.locale();
        let report = computed(move || self.state.with(|s| s.report.clone()));
        let buttons = wrap()
            .child(self.command(
                "recovery-export-report",
                t!(l, "export-report"),
                Kind::Primary,
                Command::ExportDiagnostics,
            ))
            .child(when(
                move || report.with(|report| matches!(report.as_deref(), Some(Ok(_)))),
                move || {
                    let l = self.locale();
                    vec![
                        button("recovery-copy-report", t!(l, "copy-text"), Kind::Normal).on_press(
                            move || {
                                if let Some(Ok(report)) =
                                    self.state.get_untracked().report.as_deref()
                                {
                                    self.copy_text(report.text.clone());
                                }
                            },
                        ),
                        button(
                            "recovery-reveal-report",
                            t!(l, "show-in-explorer"),
                            Kind::Normal,
                        )
                        .disabled(move || self.state.with(|s| s.close != CloseState::Open))
                        .on_press(move || {
                            if let Some(Ok(report)) = self.state.get_untracked().report.as_deref() {
                                self.browse(report.text_path.clone(), reveal_path);
                            }
                        }),
                    ]
                },
            ));
        section(t!(l, "report"))
            .child(hint(t!(l, "report-note")))
            .child(buttons)
            .child(dynamic(move || {
                let l = self.locale();
                report.with(|report| match report.as_deref() {
                    Some(Ok(saved)) => Some(hint(t!(
                        l,
                        "report-saved",
                        text = saved.text_path.display().to_string(),
                        json = saved.json_path.display().to_string()
                    ))),
                    Some(Err(error)) => Some(
                        text(t!(l, "report-failed", error = l.messages.port_error(error)))
                            .text_color(theme().destructive),
                    ),
                    None => None,
                })
            }))
    }

    fn recovery_settings(self) -> View {
        let l = self.locale();
        let path = computed(move || self.state.with(|s| s.settings.path.clone()));
        let alert = computed(move || {
            self.state.with(|s| {
                let settings = &s.settings;
                (
                    settings.problem.clone(),
                    settings.changed_on_disk,
                    settings.disk_revision,
                )
            })
        });
        section(t!(l, "settings-file"))
            .child(dynamic(move || {
                path.with(|path| {
                    path_label(path)
                        .test_id("settings-path")
                        .text_size(px(13.))
                        .text_color(theme().muted_foreground)
                })
            }))
            .child(dynamic(move || {
                alert
                    .with(|_| untracked(|| self.settings_alert()))
                    .unwrap_or_else(|| view().child(text(t!(self.locale(), "settings-ok"))))
            }))
    }
}
