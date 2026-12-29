use wavesprig_deploy::helper::Exit;

use super::*;

struct GatedLauncher {
    started: Sender<Vec<String>>,
    proceed: Mutex<Receiver<()>>,
    completed: AtomicUsize,
}

impl Launcher for GatedLauncher {
    fn reader_sid(&self) -> Result<String, PortError> {
        panic!("uninstall must not request a reader SID")
    }

    fn run_elevated(&self, args: &[String]) -> Result<ElevatedExit, PortError> {
        self.started.send(args.to_vec()).unwrap();
        self.proceed
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(10))
            .unwrap();
        self.completed.fetch_add(1, Ordering::Release);
        Ok(ElevatedExit::Exited {
            pid: 1,
            code: Exit::Success.code().into(),
        })
    }

    fn last_operation(&self) -> Result<Option<Output>, PortError> {
        Ok(None)
    }
}

#[test]
fn close_and_shutdown_finish_both_uninstall_stages_and_file_jobs() {
    for request_close in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let (started, steps) = mpsc::channel();
        let (proceed, gate) = mpsc::channel();
        let launcher = Arc::new(GatedLauncher {
            started,
            proceed: Mutex::new(gate),
            completed: AtomicUsize::new(0),
        });
        let mut config = test_config(&temp);
        config.control.launcher = launcher.clone();
        let (tx, updates) = mpsc::channel();
        let mut controller = Controller::start(config, move |snapshot| {
            let _ = tx.send(snapshot);
        })
        .unwrap();
        let send = controller.sender();
        send(0, Command::Run(Action::FinishUninstall));
        assert_eq!(
            steps.recv_timeout(Duration::from_secs(10)).unwrap(),
            ["--setup", "restart-audio"]
        );

        // 第一阶段仍在等待时，控制线程必须继续处理界面命令。
        let recordings = temp.path().join("other-recordings");
        send(0, Command::SetRecordingsDir(recordings.clone()));
        wait_for(&updates, |s| s.state.recordings_dir == recordings);
        send(0, Command::Obs(ObsAction::Install));
        if request_close {
            send(0, Command::RequestClose);
            wait_for(&updates, |s| s.state.close == CloseState::Quit);
        }
        let shutdown = thread::spawn(move || {
            controller.shutdown().unwrap();
            launcher.completed.load(Ordering::Acquire)
        });
        proceed.send(()).unwrap();
        assert_eq!(
            steps.recv_timeout(Duration::from_secs(10)).unwrap(),
            ["--setup", "uninstall"]
        );
        proceed.send(()).unwrap();
        assert_eq!(shutdown.join().unwrap(), 2);
        let snapshot = wait_for(&updates, |s| {
            matches!(
                s.state.task.as_ref().map(|t| &t.state),
                Some(TaskState::Finished(result)) if result.succeeded()
            )
        });
        assert!(!snapshot.state.busy());
        assert!(temp.path().join("obs-plugins").exists());
    }
}

#[test]
fn panic_before_progress_is_reported_and_does_not_leave_the_controller_busy() {
    let temp = tempfile::tempdir().unwrap();
    let (mut controller, updates) = start_controller(&temp);
    let send = controller.sender();
    // NoElevation 在读取 SID 时 panic，甚至不会发送第一条进度消息。
    send(0, Command::Run(Action::Enable(fake_endpoint(20))));
    let snapshot = wait_for(&updates, |s| {
        matches!(
            s.state.task.as_ref().map(|t| &t.state),
            Some(TaskState::Finished(TaskOutcome::LaunchFailed { .. }))
        )
    });
    assert!(!snapshot.state.busy());
    send(0, Command::DismissTask);
    wait_for(&updates, |s| s.state.task.is_none());
    controller.shutdown().unwrap();
}

#[test]
fn queued_progress_cannot_overwrite_a_finished_or_new_task() {
    let temp = tempfile::tempdir().unwrap();
    let mut worker = new_worker(&temp, &Fakes::new());
    worker.run_task(Action::Enable(fake_endpoint(21)));
    let previous = worker.task_thread.as_ref().unwrap().thread().id();
    worker.finish_task();
    let finished = worker.view.task.clone();
    worker.handle(Message::Task {
        thread: previous,
        step: TaskStep::WaitingForApproval,
    });
    assert_eq!(worker.view.task, finished);

    worker.run_task(Action::Enable(fake_endpoint(21)));
    worker.handle(Message::Task {
        thread: previous,
        step: TaskStep::WaitingForApproval,
    });
    assert!(matches!(
        worker.view.task.as_ref().map(|t| &t.state),
        Some(TaskState::Running {
            step: TaskStep::Preparing
        })
    ));
    worker.finish_task();
}
