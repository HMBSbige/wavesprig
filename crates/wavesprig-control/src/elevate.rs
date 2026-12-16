//! runas 启动的助手没有可读的标准输出；用 PID 核对 LastOperation，避免误读其他调用的结果。

use std::path::Path;

use wavesprig_core::EndpointId;
use wavesprig_deploy::helper::{Action as HelperAction, Exit, Output};
use wavesprig_deploy::ports::PortError;
use wavesprig_deploy::{DeployError, Outcome, Status};
use wavesprig_win::{ElevatedExit, RegistryLayout, RegistryStateStore, port_error, run_elevated};

use crate::model::{Action, TaskOutcome, TaskResult, TaskState, TaskStep};

pub(crate) trait Launcher: Send + Sync {
    fn run_elevated(&self, program: &Path, args: &[String]) -> Result<ElevatedExit, PortError>;
    fn last_operation(&self) -> Result<Option<Output>, PortError>;
}

pub(crate) struct SystemLauncher;

impl Launcher for SystemLauncher {
    fn run_elevated(&self, program: &Path, args: &[String]) -> Result<ElevatedExit, PortError> {
        run_elevated(program, args)
            .map_err(|e| port_error(format!("start {}", program.display()), e))
    }

    fn last_operation(&self) -> Result<Option<Output>, PortError> {
        Output::load(&RegistryStateStore::new(&RegistryLayout::system()))
    }
}

pub(crate) struct Request<'a> {
    pub(crate) action: Action,
    pub(crate) endpoint: Option<EndpointId>,
    pub(crate) reader_sid: &'a str,
}

pub(crate) fn run(
    launcher: &dyn Launcher,
    helper: &Path,
    request: &Request<'_>,
    mut progress: impl FnMut(TaskStep),
) -> TaskState {
    if !helper.is_file() {
        return TaskState::Finished(failure(TaskOutcome::HelperMissing {
            path: helper.to_owned(),
        }));
    }
    if request.action == Action::FinishUninstall {
        progress(TaskStep::RestartingAudio);
        let restart = Request {
            action: Action::RestartAudio,
            ..*request
        };
        match run_once(launcher, helper, &restart) {
            TaskState::Finished(result) if result.success => {}
            other => return other,
        }
        progress(TaskStep::FinishingUninstall);
    } else {
        progress(TaskStep::WaitingForApproval);
    }
    run_once(launcher, helper, request)
}

fn run_once(launcher: &dyn Launcher, helper: &Path, request: &Request<'_>) -> TaskState {
    let Some(args) = arguments(request) else {
        return TaskState::Finished(failure(TaskOutcome::NoEndpoint));
    };
    let (pid, code) = match launcher.run_elevated(helper, &args) {
        Ok(ElevatedExit::Cancelled) => return TaskState::Cancelled,
        Ok(ElevatedExit::Exited { pid, code }) => (pid, code),
        Err(error) => return TaskState::Finished(failure(TaskOutcome::LaunchFailed { error })),
    };
    TaskState::Finished(match launcher.last_operation() {
        Ok(Some(output)) if output.pid == pid => assess(output),
        saved => match Exit::from_code(code) {
            Some(exit) => TaskResult {
                success: exit == Exit::Success,
                outcome: TaskOutcome::Exited {
                    exit,
                    read_error: saved.err(),
                },
                next: None,
            },
            None => failure(TaskOutcome::Crashed { code }),
        },
    })
}

// 提权参数只允许固定命令、端点 ID 和当前用户 SID，禁止透传路径或任意命令行。
fn arguments(request: &Request<'_>) -> Option<Vec<String>> {
    let endpoint = || request.endpoint.map(|e| e.to_string());
    Some(match request.action {
        Action::Enable | Action::Repair => vec![
            "enable".to_owned(),
            "--endpoint".to_owned(),
            endpoint()?,
            "--reader-sid".to_owned(),
            request.reader_sid.to_owned(),
        ],
        Action::Disable => vec!["disable".to_owned(), "--endpoint".to_owned(), endpoint()?],
        Action::Recover => vec!["recover".to_owned()],
        Action::RestartAudio => vec!["restart-audio".to_owned()],
        Action::Uninstall | Action::FinishUninstall => vec!["uninstall".to_owned()],
        Action::UpdateComponent => vec!["update".to_owned()],
        Action::ProtectAudio => vec!["protection".to_owned(), "on".to_owned()],
        Action::UnprotectAudio => vec!["protection".to_owned(), "off".to_owned()],
    })
}

pub(crate) fn failure(outcome: TaskOutcome) -> TaskResult {
    TaskResult {
        success: false,
        outcome,
        next: None,
    }
}

fn assess(output: Output) -> TaskResult {
    let next = match (&output.exit, output.report.as_ref().map(|r| &r.result)) {
        (Exit::ServiceFailed, _) => Some(Action::RestartAudio),
        (Exit::RestartRequired, _) => Some(Action::FinishUninstall),
        (
            _,
            Some(Status::Failed {
                error: DeployError::RecoveryIncomplete { .. },
            }),
        ) => Some(Action::Recover),
        (
            Exit::Success,
            Some(Status::Succeeded {
                changed: true,
                outcome:
                    Outcome::Enabled
                    | Outcome::Disabled { .. }
                    | Outcome::Updated { registered: true }
                    | Outcome::AudioProtection { .. },
            }),
        ) if output.command != HelperAction::RestartAudio => Some(Action::RestartAudio),
        _ => None,
    };
    TaskResult {
        success: output.exit == Exit::Success,
        next,
        outcome: TaskOutcome::Report(Box::new(output)),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use wavesprig_deploy::ports::PortErrorKind;
    use wavesprig_deploy::{Command, Merge, Reason, Report};

    use super::*;

    const EP: EndpointId = EndpointId::from_u128(0x0a00_0000_0000_4000_8000_0000_0000_0001);
    const SID: &str = "S-1-5-21-1-2-3-1001";

    type Step = (Result<ElevatedExit, PortError>, Option<Output>);

    struct FakeLauncher {
        script: Mutex<Vec<Step>>,
        saved: Mutex<Option<Output>>,
        calls: Mutex<Vec<Vec<String>>>,
    }

    impl FakeLauncher {
        fn new(script: Vec<Step>) -> Self {
            Self {
                script: Mutex::new(script),
                saved: Mutex::new(None),
                calls: Mutex::new(Vec::new()),
            }
        }

        fn calls(&self) -> Vec<Vec<String>> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl Launcher for FakeLauncher {
        fn run_elevated(&self, _: &Path, args: &[String]) -> Result<ElevatedExit, PortError> {
            self.calls.lock().unwrap().push(args.to_vec());
            let (launch, output) = self.script.lock().unwrap().remove(0);
            if output.is_some() {
                *self.saved.lock().unwrap() = output;
            }
            launch
        }

        fn last_operation(&self) -> Result<Option<Output>, PortError> {
            Ok(self.saved.lock().unwrap().clone())
        }
    }

    fn output(command: HelperAction, exit: Exit, pid: u32, report: Option<Report>) -> Output {
        Output {
            command,
            exit,
            pid,
            finished_at: 1,
            error: None,
            report,
            install: None,
            service: None,
            notes: Vec::new(),
        }
    }

    fn report(operation: Command, result: Status) -> Report {
        Report {
            operation,
            endpoint: Some(EP),
            recovered: None,
            result,
        }
    }

    fn succeeded(operation: Command, outcome: Outcome, changed: bool) -> Report {
        report(operation, Status::Succeeded { outcome, changed })
    }

    fn exited(command: HelperAction, exit: Exit) -> Step {
        (
            Ok(ElevatedExit::Exited {
                pid: 10,
                code: exit.code().into(),
            }),
            Some(output(command, exit, 10, None)),
        )
    }

    fn helper() -> std::path::PathBuf {
        // 只检查存在性，用测试程序自身代替。
        std::env::current_exe().unwrap()
    }

    fn run_action(launcher: &FakeLauncher, action: Action) -> (TaskState, Vec<TaskStep>) {
        let mut steps = Vec::new();
        let completion = run(
            launcher,
            &helper(),
            &Request {
                action,
                endpoint: Some(EP),
                reader_sid: SID,
            },
            |s| steps.push(s),
        );
        (completion, steps)
    }

    fn finished(completion: TaskState) -> TaskResult {
        match completion {
            TaskState::Finished(result) => result,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn arguments_match_helper_cli() {
        let request = |action| Request {
            action,
            endpoint: Some(EP),
            reader_sid: SID,
        };
        let ep = EP.to_string();
        for (action, args) in [
            (
                Action::Enable,
                vec!["enable", "--endpoint", &ep, "--reader-sid", SID],
            ),
            (
                Action::Repair,
                vec!["enable", "--endpoint", &ep, "--reader-sid", SID],
            ),
            (Action::Disable, vec!["disable", "--endpoint", &ep]),
            (Action::Recover, vec!["recover"]),
            (Action::RestartAudio, vec!["restart-audio"]),
            (Action::Uninstall, vec!["uninstall"]),
            (Action::UpdateComponent, vec!["update"]),
            (Action::ProtectAudio, vec!["protection", "on"]),
            (Action::UnprotectAudio, vec!["protection", "off"]),
        ] {
            assert_eq!(arguments(&request(action)).unwrap(), args);
        }
        assert_eq!(
            arguments(&Request {
                endpoint: None,
                ..request(Action::Disable)
            }),
            None
        );
    }

    #[test]
    fn cancelled_uac_is_not_an_error() {
        let launcher = FakeLauncher::new(vec![(Ok(ElevatedExit::Cancelled), None)]);
        assert_eq!(
            run_action(&launcher, Action::Enable).0,
            TaskState::Cancelled
        );
    }

    #[test]
    fn enable_result_is_read_from_matching_pid() {
        let enabled = succeeded(Command::Enable, Outcome::Enabled, true);
        let saved = output(HelperAction::Enable, Exit::Success, 77, Some(enabled));
        let launcher = FakeLauncher::new(vec![(
            Ok(ElevatedExit::Exited { pid: 77, code: 0 }),
            Some(saved.clone()),
        )]);
        let (completion, steps) = run_action(&launcher, Action::Enable);
        let result = finished(completion);
        assert!(result.success, "{result:?}");
        assert_eq!(result.outcome, TaskOutcome::Report(Box::new(saved)));
        assert_eq!(result.next, Some(Action::RestartAudio));
        assert_eq!(steps, [TaskStep::WaitingForApproval]);
        assert_eq!(launcher.calls()[0][0], "enable");
    }

    #[test]
    fn stale_last_operation_falls_back_to_exit_code() {
        let stale = output(HelperAction::Disable, Exit::Success, 1, None);
        let launcher = FakeLauncher::new(vec![(
            Ok(ElevatedExit::Exited { pid: 99, code: 8 }),
            Some(stale),
        )]);
        let result = finished(run_action(&launcher, Action::Enable).0);
        assert!(!result.success);
        assert_eq!(
            result.outcome,
            TaskOutcome::Exited {
                exit: Exit::Busy,
                read_error: None
            }
        );

        let crashed = FakeLauncher::new(vec![(
            Ok(ElevatedExit::Exited {
                pid: 5,
                code: 0xC000_0005,
            }),
            None,
        )]);
        let result = finished(run_action(&crashed, Action::Disable).0);
        assert_eq!(result.outcome, TaskOutcome::Crashed { code: 0xC000_0005 });
    }

    #[test]
    fn launch_failure_is_reported() {
        let error = PortError::new(PortErrorKind::AccessDenied, "start helper");
        let launcher = FakeLauncher::new(vec![(Err(error.clone()), None)]);
        let result = finished(run_action(&launcher, Action::Recover).0);
        assert_eq!(result.outcome, TaskOutcome::LaunchFailed { error });
        assert!(!result.success && result.next.is_none());
    }

    #[test]
    fn refusal_suggests_no_follow_up() {
        let refused = report(
            Command::Enable,
            Status::Failed {
                error: DeployError::Refused {
                    reasons: vec![Reason::SystemEffectsDisabled],
                },
            },
        );
        let launcher = FakeLauncher::new(vec![(
            Ok(ElevatedExit::Exited { pid: 3, code: 4 }),
            Some(output(
                HelperAction::Enable,
                Exit::Refused,
                3,
                Some(refused),
            )),
        )]);
        let result = finished(run_action(&launcher, Action::Repair).0);
        assert!(!result.success);
        assert_eq!(result.next, None);
    }

    #[test]
    fn uninstall_requiring_restart_then_finishes_in_two_runs() {
        let launcher =
            FakeLauncher::new(vec![exited(HelperAction::Uninstall, Exit::RestartRequired)]);
        let result = finished(run_action(&launcher, Action::Uninstall).0);
        assert!(!result.success);
        assert_eq!(result.next, Some(Action::FinishUninstall));

        let launcher = FakeLauncher::new(vec![
            exited(HelperAction::RestartAudio, Exit::Success),
            exited(HelperAction::Uninstall, Exit::Success),
        ]);
        let (completion, steps) = run_action(&launcher, Action::FinishUninstall);
        let result = finished(completion);
        assert!(result.success && result.next.is_none(), "{result:?}");
        assert_eq!(
            steps,
            [TaskStep::RestartingAudio, TaskStep::FinishingUninstall]
        );
        let commands: Vec<_> = launcher.calls().into_iter().map(|c| c[0].clone()).collect();
        assert_eq!(commands, ["restart-audio", "uninstall"]);
    }

    #[test]
    fn failed_restart_stops_finish_uninstall() {
        let launcher = FakeLauncher::new(vec![exited(
            HelperAction::RestartAudio,
            Exit::ServiceFailed,
        )]);
        let result = finished(run_action(&launcher, Action::FinishUninstall).0);
        assert!(!result.success);
        assert_eq!(result.next, Some(Action::RestartAudio));
        assert_eq!(launcher.calls().len(), 1);
    }

    #[test]
    fn incomplete_recovery_suggests_recover() {
        let out = output(
            HelperAction::Disable,
            Exit::Store,
            2,
            Some(report(
                Command::Disable,
                Status::Failed {
                    error: DeployError::RecoveryIncomplete {
                        error: PortError::other("write State"),
                        conflicts: Vec::new(),
                    },
                },
            )),
        );
        let result = assess(out);
        assert!(!result.success);
        assert_eq!(result.next, Some(Action::Recover));
    }

    #[test]
    fn missing_helper_is_reported_without_launching() {
        let launcher = FakeLauncher::new(Vec::new());
        let path = Path::new(r"C:\does-not-exist\wavesprig-setup.exe");
        let result = run(
            &launcher,
            path,
            &Request {
                action: Action::Recover,
                endpoint: None,
                reader_sid: SID,
            },
            |_| {},
        );
        assert_eq!(
            result,
            TaskState::Finished(failure(TaskOutcome::HelperMissing {
                path: path.to_owned()
            }))
        );
        assert!(launcher.calls().is_empty());
    }

    #[test]
    fn restart_is_suggested_only_after_effective_changes() {
        let next = |command, outcome, changed| {
            assess(output(
                command,
                Exit::Success,
                1,
                Some(succeeded(Command::Enable, outcome, changed)),
            ))
            .next
        };
        for (command, outcome) in [
            (
                HelperAction::Disable,
                Outcome::Disabled {
                    merge: Merge::RestoreOriginal,
                },
            ),
            (HelperAction::Update, Outcome::Updated { registered: true }),
            (
                HelperAction::AudioProtection,
                Outcome::AudioProtection { protected: false },
            ),
        ] {
            assert_eq!(
                next(command, outcome.clone(), true),
                Some(Action::RestartAudio)
            );
            assert_eq!(next(command, outcome, false), None);
        }
        assert_eq!(
            next(
                HelperAction::Update,
                Outcome::Updated { registered: false },
                true
            ),
            None
        );
        assert_eq!(next(HelperAction::Recover, Outcome::Recovered, true), None);
    }
}
