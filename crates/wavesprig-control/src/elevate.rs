//! 无法从 `runas` 获取标准输出，按 PID 匹配 `LastOperation`。

use wavesprig_core::EndpointId;
use wavesprig_deploy::helper::{Action as HelperAction, Exit, Output, SETUP_ARG};
use wavesprig_deploy::ports::PortError;
use wavesprig_deploy::{DeployError, Outcome, Status};
use wavesprig_win::{
    ElevatedExit, RegistryLayout, RegistryStateStore, current_user_sid, io_error, port_error,
    run_elevated,
};

use crate::model::{Action, TaskOutcome, TaskState, TaskStep};

pub(crate) trait Launcher: Send + Sync {
    fn reader_sid(&self) -> Result<String, PortError>;
    fn run_elevated(&self, args: &[String]) -> Result<ElevatedExit, PortError>;
    fn last_operation(&self) -> Result<Option<Output>, PortError>;
}

pub(crate) struct SystemLauncher;

impl Launcher for SystemLauncher {
    fn reader_sid(&self) -> Result<String, PortError> {
        current_user_sid().map_err(|e| port_error("read the current user SID", &e))
    }

    fn run_elevated(&self, args: &[String]) -> Result<ElevatedExit, PortError> {
        let program = std::env::current_exe().map_err(|e| io_error("locate the executable", &e))?;
        run_elevated(&program, args)
            .map_err(|e| port_error(format!("start {}", program.display()), &e))
    }

    fn last_operation(&self) -> Result<Option<Output>, PortError> {
        Output::load(&RegistryStateStore::new(&RegistryLayout::system()))
    }
}

pub(crate) fn run(
    launcher: &dyn Launcher,
    action: Action,
    endpoint: Option<EndpointId>,
    mut progress: impl FnMut(TaskStep),
) -> TaskState {
    let mut run_step = |action, step| match arguments(launcher, action, endpoint) {
        Ok(args) => {
            progress(step);
            run_once(launcher, &args)
        }
        Err(outcome) => TaskState::Finished(outcome),
    };
    if action != Action::FinishUninstall {
        return run_step(action, TaskStep::WaitingForApproval);
    }
    match run_step(Action::RestartAudio, TaskStep::RestartingAudio) {
        TaskState::Finished(result) if result.succeeded() => {
            run_step(action, TaskStep::FinishingUninstall)
        }
        other => other,
    }
}

fn run_once(launcher: &dyn Launcher, args: &[String]) -> TaskState {
    let (pid, code) = match launcher.run_elevated(args) {
        Ok(ElevatedExit::Cancelled) => return TaskState::Cancelled,
        Ok(ElevatedExit::Exited { pid, code }) => (pid, code),
        Err(error) => return TaskState::Finished(TaskOutcome::LaunchFailed { error }),
    };
    let Some(exit) = Exit::from_code(code) else {
        return TaskState::Finished(TaskOutcome::Crashed { code });
    };
    TaskState::Finished(match launcher.last_operation() {
        Ok(Some(output)) if output.pid == pid && output.exit == exit => {
            TaskOutcome::Report(Box::new(output))
        }
        saved => TaskOutcome::Exited {
            exit,
            read_error: saved.err(),
        },
    })
}

// 提权参数只允许固定命令、端点 ID 和当前用户 SID，禁止透传路径或任意命令行。
fn arguments(
    launcher: &dyn Launcher,
    action: Action,
    endpoint: Option<EndpointId>,
) -> Result<Vec<String>, TaskOutcome> {
    let endpoint = || {
        endpoint
            .map(|e| e.to_string())
            .ok_or(TaskOutcome::NoEndpoint)
    };
    let mut args = vec![SETUP_ARG.to_owned()];
    match action {
        Action::Enable | Action::Repair => args.extend([
            "enable".to_owned(),
            "--endpoint".to_owned(),
            endpoint()?,
            "--reader-sid".to_owned(),
            launcher
                .reader_sid()
                .map_err(|error| TaskOutcome::NoUserSid { error })?,
        ]),
        Action::Disable => {
            args.extend(["disable".to_owned(), "--endpoint".to_owned(), endpoint()?]);
        }
        Action::Recover => args.push("recover".to_owned()),
        Action::RestartAudio => args.push("restart-audio".to_owned()),
        Action::Uninstall | Action::FinishUninstall => args.push("uninstall".to_owned()),
        Action::UpdateComponent => args.push("update".to_owned()),
        Action::ProtectAudio => args.extend(["protection".to_owned(), "on".to_owned()]),
        Action::UnprotectAudio => args.extend(["protection".to_owned(), "off".to_owned()]),
    }
    Ok(args)
}

impl TaskOutcome {
    fn exit(&self) -> Option<Exit> {
        match self {
            Self::Report(output) => Some(output.exit),
            Self::Exited { exit, .. } => Some(*exit),
            _ => None,
        }
    }

    pub fn succeeded(&self) -> bool {
        self.exit() == Some(Exit::Success)
    }

    pub fn next_action(&self) -> Option<Action> {
        match self.exit()? {
            Exit::ServiceFailed => return Some(Action::RestartAudio),
            Exit::RestartRequired => return Some(Action::FinishUninstall),
            _ => {}
        }
        let Self::Report(output) = self else {
            return None;
        };
        match &output.report.as_ref()?.result {
            Status::Failed {
                error: DeployError::RecoveryIncomplete { .. },
            } => Some(Action::Recover),
            Status::Succeeded {
                changed: true,
                outcome:
                    Outcome::Enabled
                    | Outcome::Disabled { .. }
                    | Outcome::Updated { registered: true }
                    | Outcome::AudioProtection { .. },
            } if self.succeeded() && output.command != HelperAction::RestartAudio => {
                Some(Action::RestartAudio)
            }
            _ => None,
        }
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
        sid: Result<String, PortError>,
        script: Mutex<Vec<Step>>,
        saved: Mutex<Option<Output>>,
        calls: Mutex<Vec<Vec<String>>>,
    }

    impl FakeLauncher {
        fn new(script: Vec<Step>) -> Self {
            Self {
                sid: Ok(SID.to_owned()),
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
        fn reader_sid(&self) -> Result<String, PortError> {
            self.sid.clone()
        }

        fn run_elevated(&self, args: &[String]) -> Result<ElevatedExit, PortError> {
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

    fn run_action(launcher: &FakeLauncher, action: Action) -> (TaskState, Vec<TaskStep>) {
        let mut steps = Vec::new();
        let completion = run(launcher, action, Some(EP), |s| steps.push(s));
        (completion, steps)
    }

    fn finished(completion: TaskState) -> TaskOutcome {
        match completion {
            TaskState::Finished(result) => result,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn arguments_match_helper_cli() {
        let launcher = FakeLauncher::new(Vec::new());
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
            let actual = arguments(&launcher, action, Some(EP)).unwrap();
            assert_eq!(actual[0], "--setup");
            assert_eq!(actual[1..], args);
        }
        assert_eq!(
            arguments(&launcher, Action::Disable, None),
            Err(TaskOutcome::NoEndpoint)
        );
    }

    #[test]
    fn only_enabling_requires_a_reader_sid() {
        let error = PortError::other("read SID");
        let mut launcher = FakeLauncher::new(vec![exited(HelperAction::Disable, Exit::Success)]);
        launcher.sid = Err(error.clone());
        for action in [Action::Enable, Action::Repair] {
            let (state, steps) = run_action(&launcher, action);
            assert_eq!(steps, []);
            assert_eq!(
                finished(state),
                TaskOutcome::NoUserSid {
                    error: error.clone()
                }
            );
        }
        assert_eq!(launcher.calls(), Vec::<Vec<String>>::new());
        assert!(finished(run_action(&launcher, Action::Disable).0).succeeded());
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
        assert!(result.succeeded(), "{result:?}");
        assert_eq!(result, TaskOutcome::Report(Box::new(saved)));
        assert_eq!(result.next_action(), Some(Action::RestartAudio));
        assert_eq!(steps, [TaskStep::WaitingForApproval]);
    }

    #[test]
    fn stale_last_operation_falls_back_to_exit_code() {
        let exit = Exit::RestartRequired;
        for (pid, saved_exit) in [(1, exit), (99, Exit::Success)] {
            let launcher = FakeLauncher::new(vec![(
                Ok(ElevatedExit::Exited {
                    pid: 99,
                    code: exit.code().into(),
                }),
                Some(output(HelperAction::Uninstall, saved_exit, pid, None)),
            )]);
            let result = finished(run_action(&launcher, Action::Uninstall).0);
            assert_eq!(
                result,
                TaskOutcome::Exited {
                    exit,
                    read_error: None
                }
            );
            assert_eq!(result.next_action(), Some(Action::FinishUninstall));
        }

        let crashed = FakeLauncher::new(vec![(
            Ok(ElevatedExit::Exited {
                pid: 5,
                code: 0xC000_0005,
            }),
            None,
        )]);
        let result = finished(run_action(&crashed, Action::Disable).0);
        assert_eq!(result, TaskOutcome::Crashed { code: 0xC000_0005 });
    }

    #[test]
    fn launch_failure_is_reported() {
        let error = PortError::new(PortErrorKind::AccessDenied, "start helper");
        let launcher = FakeLauncher::new(vec![(Err(error.clone()), None)]);
        let result = finished(run_action(&launcher, Action::Recover).0);
        assert_eq!(result, TaskOutcome::LaunchFailed { error });
        assert!(!result.succeeded() && result.next_action().is_none());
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
        let result = TaskOutcome::Report(Box::new(output(
            HelperAction::Enable,
            Exit::Refused,
            3,
            Some(refused),
        )));
        assert!(!result.succeeded());
        assert_eq!(result.next_action(), None);
    }

    #[test]
    fn uninstall_requiring_restart_then_finishes_in_two_runs() {
        let launcher =
            FakeLauncher::new(vec![exited(HelperAction::Uninstall, Exit::RestartRequired)]);
        let result = finished(run_action(&launcher, Action::Uninstall).0);
        assert!(!result.succeeded());
        assert_eq!(result.next_action(), Some(Action::FinishUninstall));

        let launcher = FakeLauncher::new(vec![
            exited(HelperAction::RestartAudio, Exit::Success),
            exited(HelperAction::Uninstall, Exit::Success),
        ]);
        let (completion, steps) = run_action(&launcher, Action::FinishUninstall);
        let result = finished(completion);
        assert!(
            result.succeeded() && result.next_action().is_none(),
            "{result:?}"
        );
        assert_eq!(
            steps,
            [TaskStep::RestartingAudio, TaskStep::FinishingUninstall]
        );
        assert_eq!(
            launcher.calls(),
            [["--setup", "restart-audio"], ["--setup", "uninstall"]]
        );
    }

    #[test]
    fn failed_restart_stops_finish_uninstall() {
        let launcher = FakeLauncher::new(vec![exited(
            HelperAction::RestartAudio,
            Exit::ServiceFailed,
        )]);
        let result = finished(run_action(&launcher, Action::FinishUninstall).0);
        assert!(!result.succeeded());
        assert_eq!(result.next_action(), Some(Action::RestartAudio));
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
        let result = TaskOutcome::Report(Box::new(out));
        assert!(!result.succeeded());
        assert_eq!(result.next_action(), Some(Action::Recover));
    }

    #[test]
    fn restart_is_suggested_only_after_effective_changes() {
        let next = |command, outcome, changed| {
            TaskOutcome::Report(Box::new(output(
                command,
                Exit::Success,
                1,
                Some(succeeded(Command::Enable, outcome, changed)),
            )))
            .next_action()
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
