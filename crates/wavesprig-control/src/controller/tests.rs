use std::collections::BTreeSet;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use tempfile::TempDir;
use wavesprig_core::App;
use wavesprig_deploy::helper::Output;
use wavesprig_identify::{CaptureMode, CaptureRule};
use wavesprig_session::{ConfirmError, Observation, Selection};
use wavesprig_win::ElevatedExit;

use super::*;
use crate::monitor::Observe;
use crate::monitor::tests::{app, attributions, key, observation, observed};
use crate::testing::FakeHttp;
use crate::{ProtectionBlock, Release, RouteEdit, UpdateState};

mod hub;
mod tasks;

struct NoElevation;

impl Launcher for NoElevation {
    fn reader_sid(&self) -> Result<String, PortError> {
        panic!("测试不得读取用户 SID")
    }

    fn run_elevated(&self, _: &[String]) -> Result<ElevatedExit, PortError> {
        panic!("测试不得提权")
    }

    fn last_operation(&self) -> Result<Option<Output>, PortError> {
        Ok(None)
    }
}

/// 观察者与试听的替身。`observers` 与 `playing` 的强引用数减一即存活的观察者与试听个数。
struct Fakes {
    observation: Mutex<Arc<Observation>>,
    confirms: Mutex<Vec<(StreamKey, Option<App>)>>,
    observers: Arc<()>,
    raw: Mutex<Option<bool>>,
    checks: AtomicUsize,
    starts: AtomicUsize,
    refuse_raw: Mutex<bool>,
    playing: Arc<()>,
    failure: Arc<Mutex<Option<PortError>>>,
}

struct FakeObserver {
    fakes: Arc<Fakes>,
    _alive: Arc<()>,
}

impl Observe for FakeObserver {
    fn snapshot(&self) -> Arc<Observation> {
        Arc::clone(&self.fakes.observation.lock().unwrap())
    }

    fn confirm(&self, stream: StreamKey, app: Option<App>) -> Result<(), ConfirmError> {
        if self.snapshot().stream(stream).is_none() {
            return Err(ConfirmError::NoStream(stream));
        }
        self.fakes.confirms.lock().unwrap().push((stream, app));
        Ok(())
    }
}

struct FakePlaying {
    failure: Arc<Mutex<Option<PortError>>>,
    _alive: Arc<()>,
}

impl Previewing for FakePlaying {
    fn failure(&self) -> Option<PortError> {
        self.failure.lock().unwrap().clone()
    }
}

impl PreviewPort for Fakes {
    fn supports_raw(&self, _: EndpointId) -> Result<bool, PortError> {
        self.checks.fetch_add(1, Ordering::Relaxed);
        self.raw
            .lock()
            .unwrap()
            .ok_or_else(|| PortError::other("device not found"))
    }

    fn start(&self, _: EndpointId, _: StreamKey) -> Result<Box<dyn Previewing>, PreviewError> {
        self.starts.fetch_add(1, Ordering::Relaxed);
        if *self.refuse_raw.lock().unwrap() {
            return Err(PreviewError::RawUnsupported);
        }
        Ok(Box::new(FakePlaying {
            failure: Arc::clone(&self.failure),
            _alive: Arc::clone(&self.playing),
        }))
    }
}

impl Fakes {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            observation: Mutex::new(Arc::new(observation(Vec::new()))),
            confirms: Mutex::default(),
            observers: Arc::default(),
            raw: Mutex::new(Some(true)),
            checks: AtomicUsize::new(0),
            starts: AtomicUsize::new(0),
            refuse_raw: Mutex::new(false),
            playing: Arc::default(),
            failure: Arc::default(),
        })
    }

    fn observers(&self) -> usize {
        Arc::strong_count(&self.observers) - 1
    }

    fn previews(&self) -> usize {
        Arc::strong_count(&self.playing) - 1
    }

    fn open(&self, slots: &[usize]) {
        let streams = slots
            .iter()
            .zip(attributions(slots, &[]))
            .map(|(&slot, a)| observed(slot, a, true, 0.5))
            .collect();
        *self.observation.lock().unwrap() = Arc::new(observation(streams));
    }
}

fn test_config(temp: &TempDir) -> Config {
    let dir = temp.path();
    Config {
        obs: obs::Plugin::new(&dir.join("obs-plugins"), b"obs"),
        diagnostics_dir: dir.join("diagnostics"),
        control: ControlConfig {
            apo: b"apo",
            settings: dir.join("settings.json"),
            preferences: dir.join(preferences::FILE_NAME),
            recordings_dir: dir.join("recordings"),
            launcher: Arc::new(NoElevation),
            observers: system_observers(),
            preview: Arc::new(SystemPreview),
            update: update::Config {
                http: FakeHttp::Offline.into_port(),
                exe: dir.join("wavesprig.exe"),
            },
        },
    }
}

fn start_controller(temp: &TempDir) -> (Controller, Receiver<Snapshot>) {
    let (tx, updates) = mpsc::channel();
    let controller = Controller::start(test_config(temp), move |snapshot| {
        let _ = tx.send(snapshot);
    })
    .unwrap();
    (controller, updates)
}

fn wait_for(updates: &Receiver<Snapshot>, condition: impl Fn(&Snapshot) -> bool) -> Snapshot {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let snapshot = updates
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
        if condition(&snapshot) {
            return snapshot;
        }
    }
}

fn new_worker(temp: &TempDir, fakes: &Arc<Fakes>) -> Worker {
    let observers: Arc<Observers> = {
        let fakes = Arc::clone(fakes);
        Arc::new(move |_| {
            Box::new(FakeObserver {
                _alive: Arc::clone(&fakes.observers),
                fakes: Arc::clone(&fakes),
            })
        })
    };
    let config = ControlConfig {
        observers,
        preview: fakes.clone(),
        ..test_config(temp).control
    };
    let preferences = preferences::load(&config.preferences);
    Worker::new(config, preferences, mpsc::channel().0, mpsc::channel().0)
}

fn fake_endpoint(tag: u128) -> EndpointId {
    EndpointId::from_u128(
        0x7e57_c0de_0000_4000_8000_0000_0000_0000 | tag << 32 | u128::from(std::process::id()),
    )
}

fn wait_for_selection(worker: &Worker, expected: &Selection) {
    let selection = worker.monitor.as_ref().unwrap().selection();
    let deadline = Instant::now() + Duration::from_secs(5);
    while selection() != *expected {
        assert!(Instant::now() < deadline, "选择仍为 {:?}", selection());
        thread::sleep(Duration::from_millis(10));
    }
}

fn info(worker: &Worker) -> &MonitorInfo {
    worker.view.monitor.as_ref().unwrap()
}

#[test]
fn capture_scope_is_saved_applied_and_per_stream_choices_are_not_kept() {
    let temp = tempfile::tempdir().unwrap();
    let fakes = Fakes::new();
    let mut worker = new_worker(&temp, &fakes);
    let endpoint = fake_endpoint(1);
    // 未监测时同样保存；指定与排除模式要用系统的观察者，这里不在监测时启用它们。
    let include = CaptureRule {
        mode: CaptureMode::Include,
        apps: [app("Discord.exe")].into(),
        accept_guesses: true,
    };
    worker.command(Command::SetCaptureMode(CaptureMode::Include));
    worker.command(Command::SelectApp {
        app: app("Discord.exe"),
        selected: true,
    });
    worker.command(Command::SetAcceptGuesses(true));
    assert_eq!(
        preferences::load(&temp.path().join(preferences::FILE_NAME)).capture,
        include
    );
    assert_eq!(worker.view.capture.rule, include);
    worker.command(Command::SetCaptureMode(CaptureMode::All));
    worker.command(Command::StartMonitor(endpoint));
    wait_for_selection(&worker, &Selection::All);

    let per_stream = CaptureRule {
        mode: CaptureMode::PerStream,
        ..include
    };
    worker.command(Command::SetCaptureMode(CaptureMode::PerStream));
    wait_for_selection(&worker, &Selection::Streams(BTreeSet::new()));
    fakes.open(&[1, 2]);
    worker.sync_live();
    worker.command(Command::SelectStream {
        stream: key(1),
        selected: true,
    });
    wait_for_selection(&worker, &Selection::Streams([key(1)].into()));
    worker.sync_live();
    assert_eq!(worker.view.capture.streams, [key(1)].into());

    fakes.open(&[2]);
    worker.sync_live();
    assert!(worker.view.capture.streams.is_empty());
    // 给会话线程留出应用新范围的时间。
    thread::sleep(Duration::from_millis(50));
    let selection = worker.monitor.as_ref().unwrap().selection();
    assert_eq!(selection(), Selection::Streams([key(1)].into()));

    fakes.open(&[1, 2]);
    worker.sync_live();
    worker.command(Command::SelectStream {
        stream: key(2),
        selected: true,
    });
    wait_for_selection(&worker, &Selection::Streams([key(2)].into()));
    fakes.open(&[1]);
    worker.command(Command::StartMonitor(fake_endpoint(2)));
    worker.sync_live();
    worker.command(Command::SelectStream {
        stream: key(2),
        selected: true,
    });
    assert!(worker.view.capture.streams.is_empty());
    wait_for_selection(&worker, &Selection::Streams(BTreeSet::new()));
    worker.stop_monitor();
    drop(worker);

    // 重启后仍是逐流选择，但勾选不保存：什么也不录，绝不退回“全部”。
    let mut worker = new_worker(&temp, &fakes);
    let snapshot = &worker.view;
    assert_eq!(snapshot.capture.rule, per_stream);
    assert!(snapshot.capture.streams.is_empty());
    worker.command(Command::StartMonitor(endpoint));
    wait_for_selection(&worker, &Selection::Streams(BTreeSet::new()));
}

#[test]
fn observer_is_held_only_while_monitoring() {
    let temp = tempfile::tempdir().unwrap();
    let fakes = Fakes::new();
    let mut worker = new_worker(&temp, &fakes);
    let endpoint = fake_endpoint(2);
    assert_eq!(fakes.observers(), 0);
    worker.sync_live();
    assert_eq!(fakes.observers(), 0);

    fakes.open(&[1]);
    worker.command(Command::StartMonitor(endpoint));
    worker.sync_live();
    let previous = worker.snapshot().unwrap();
    assert_eq!(previous.live.streams.first().map(|s| s.key), Some(key(1)));
    assert_eq!(fakes.observers(), 1);
    let record = Command::StartRecording {
        endpoint,
        mix: true,
        raw: true,
    };
    worker.command(record.clone());
    assert!(worker.recording.is_some());
    assert_eq!(fakes.observers(), 1);
    worker.command(Command::StopMonitor);
    worker.command(Command::StartMonitor(fake_endpoint(3)));
    assert!(worker.view.is_recording());
    assert_eq!(info(&worker).endpoint, endpoint);
    assert_eq!(fakes.observers(), 1);
    worker.command(Command::StopRecording);
    fakes.open(&[2]);
    worker.command(Command::StartMonitor(fake_endpoint(3)));
    let switched = worker.snapshot().unwrap();
    assert_eq!(
        switched.state.monitor.as_ref().map(|m| m.endpoint),
        Some(fake_endpoint(3))
    );
    assert_eq!(*switched.live, Live::default());
    worker.sync_live();
    let streams = &worker.snapshot().unwrap().live.streams;
    assert!(streams.iter().map(|s| s.key).eq([key(2)]));
    assert_eq!(previous.live.streams.first().map(|s| s.key), Some(key(1)));
    assert_eq!(fakes.observers(), 1);
    worker.command(Command::StopMonitor);
    assert_eq!(fakes.observers(), 0);
    assert_eq!(*worker.live, Live::default());

    worker.command(record);
    worker.sync_live();
    assert!(worker.view.is_recording());
    assert!(worker.live.recording.is_some());
    worker.command(Command::RequestClose);
    assert_eq!(worker.view.close, CloseState::Confirm);
    worker.command(Command::AnswerClose(false));
    assert!(worker.view.is_recording());

    let (tx, rx) = mpsc::channel();
    tx.send(Message::Command(1, Command::RequestClose)).unwrap();
    tx.send(Message::Command(2, Command::AnswerClose(true)))
        .unwrap();
    tx.send(Message::Shutdown).unwrap();
    let mut last = Snapshot::default();
    worker.run(&rx, |snapshot| last = snapshot);
    assert_eq!(fakes.observers(), 0);
    assert!(matches!(
        last.state.recording.as_ref().map(|r| &r.state),
        Some(RecordingState::Stopped { error: None, .. })
    ));
}

#[test]
fn live_refreshes_share_state_and_stream_changes_preserve_old_snapshots() {
    let temp = tempfile::tempdir().unwrap();
    let fakes = Fakes::new();
    let mut worker = new_worker(&temp, &fakes);
    fakes.open(&[1, 2]);
    worker.command(Command::StartMonitor(fake_endpoint(11)));
    worker.sync_live();
    worker.command(Command::SelectStream {
        stream: key(1),
        selected: true,
    });
    worker.command(Command::TogglePreview(key(1)));
    let first = worker.snapshot().unwrap();
    assert!(Arc::ptr_eq(&first.state, &worker.view));
    assert!(worker.snapshot().is_none());

    {
        let mut current = fakes.observation.lock().unwrap();
        for stream in &mut Arc::make_mut(&mut current).streams {
            stream.peak = 0.9;
        }
    }
    worker.sync_live();
    let louder = worker.snapshot().unwrap();
    assert!(Arc::ptr_eq(&first.state, &louder.state));
    assert!(!Arc::ptr_eq(&first.live, &louder.live));
    assert_eq!(first.live.streams.first().map(|s| s.level), Some(0.5));
    assert_eq!(louder.live.streams.first().map(|s| s.level), Some(0.9));

    // 暂时看不到宿主不等于流已结束，不能清除选择或试听。
    {
        let mut current = fakes.observation.lock().unwrap();
        let current = Arc::make_mut(&mut current);
        current.host = None;
        current.streams.clear();
    }
    worker.sync_live();
    assert!(Arc::ptr_eq(&first.state, &worker.view));
    assert_eq!(fakes.previews(), 1);

    fakes.open(&[2]);
    worker.sync_live();
    let ended = worker.snapshot().unwrap();
    assert!(!Arc::ptr_eq(&first.state, &ended.state));
    assert!(ended.state.capture.streams.is_empty());
    assert!(ended.state.monitor.as_ref().unwrap().preview.is_none());
    assert_eq!(fakes.previews(), 0);
    assert_eq!(first.state.capture.streams, [key(1)].into());
    assert!(first.state.monitor.as_ref().unwrap().playing(key(1)));
}

#[test]
fn confirmations_and_clearing_go_to_the_observer() {
    let temp = tempfile::tempdir().unwrap();
    let fakes = Fakes::new();
    let mut worker = new_worker(&temp, &fakes);
    worker.command(Command::StartMonitor(fake_endpoint(4)));
    fakes.open(&[1]);
    let discord = app("Discord.exe");
    worker.command(Command::ConfirmSource {
        stream: key(1),
        app: Some(discord.clone()),
    });
    worker.command(Command::ConfirmSource {
        stream: key(1),
        app: None,
    });
    assert_eq!(
        *fakes.confirms.lock().unwrap(),
        [(key(1), Some(discord.clone())), (key(1), None)]
    );
    assert_eq!(info(&worker).confirm_error, None);

    worker.command(Command::ConfirmSource {
        stream: key(9),
        app: Some(discord),
    });
    assert_eq!(
        info(&worker).confirm_error,
        Some(ConfirmError::NoStream(key(9)))
    );
}

#[test]
fn preview_plays_one_stream_and_stops_with_it() {
    let temp = tempfile::tempdir().unwrap();
    let fakes = Fakes::new();
    let mut worker = new_worker(&temp, &fakes);
    let endpoint = fake_endpoint(5);
    worker.command(Command::TogglePreview(key(1)));
    assert_eq!(fakes.starts.load(Ordering::Relaxed), 0);

    worker.command(Command::StartMonitor(endpoint));
    assert_eq!(info(&worker).preview_support, PreviewSupport::Supported);
    fakes.open(&[1, 2]);
    let playing = |stream| {
        Some(Preview {
            stream,
            state: PreviewState::Playing,
        })
    };
    worker.command(Command::TogglePreview(key(1)));
    assert_eq!(info(&worker).preview, playing(key(1)));
    worker.command(Command::TogglePreview(key(2)));
    assert_eq!(fakes.previews(), 1);
    assert_eq!(info(&worker).preview, playing(key(2)));
    worker.command(Command::TogglePreview(key(2)));
    assert_eq!((fakes.previews(), info(&worker).preview.clone()), (0, None));

    worker.command(Command::TogglePreview(key(1)));
    let error = PortError::other("device removed");
    *fakes.failure.lock().unwrap() = Some(error.clone());
    worker.sync_live();
    assert_eq!(fakes.previews(), 0);
    assert_eq!(
        info(&worker).preview,
        Some(Preview {
            stream: key(1),
            state: PreviewState::Failed(error)
        })
    );
    *fakes.failure.lock().unwrap() = None;
    worker.command(Command::TogglePreview(key(1)));
    assert_eq!(info(&worker).preview, playing(key(1)));

    worker.command(Command::TogglePreview(key(2)));
    fakes.open(&[1]);
    worker.sync_live();
    assert_eq!((fakes.previews(), info(&worker).preview.clone()), (0, None));

    worker.command(Command::TogglePreview(key(1)));
    worker.command(Command::StopMonitor);
    assert_eq!(fakes.previews(), 0);
    worker.command(Command::StartMonitor(endpoint));
    worker.command(Command::TogglePreview(key(1)));
    worker.command(Command::StartMonitor(fake_endpoint(6)));
    assert_eq!(fakes.previews(), 0);
    worker.command(Command::StartMonitor(endpoint));
    assert_eq!(fakes.checks.load(Ordering::Relaxed), 2);

    *fakes.refuse_raw.lock().unwrap() = true;
    worker.command(Command::TogglePreview(key(1)));
    assert_eq!(info(&worker).preview_support, PreviewSupport::Unsupported);
    assert_eq!(info(&worker).preview, None);
    let starts = fakes.starts.load(Ordering::Relaxed);
    worker.command(Command::TogglePreview(key(1)));
    assert_eq!(fakes.starts.load(Ordering::Relaxed), starts);
}

#[test]
fn unsupported_or_unknown_raw_support_offers_no_preview() {
    let temp = tempfile::tempdir().unwrap();
    let fakes = Fakes::new();
    *fakes.raw.lock().unwrap() = Some(false);
    let mut worker = new_worker(&temp, &fakes);
    worker.command(Command::StartMonitor(fake_endpoint(7)));
    fakes.open(&[1]);
    worker.command(Command::TogglePreview(key(1)));
    assert_eq!(info(&worker).preview_support, PreviewSupport::Unsupported);
    assert_eq!(fakes.starts.load(Ordering::Relaxed), 0);

    *fakes.raw.lock().unwrap() = None;
    worker.command(Command::StartMonitor(fake_endpoint(8)));
    assert!(matches!(
        info(&worker).preview_support,
        PreviewSupport::Failed(_)
    ));
    *fakes.raw.lock().unwrap() = Some(true);
    worker.command(Command::StopMonitor);
    worker.command(Command::StartMonitor(fake_endpoint(8)));
    assert_eq!(info(&worker).preview_support, PreviewSupport::Supported);
}

#[test]
fn diagnostics_follow_plugin_writes_and_shutdown_flushes_pending_work() {
    let temp = tempfile::tempdir().unwrap();
    let (mut controller, updates) = start_controller(&temp);
    let send = controller.sender();
    send(0, Command::Obs(ObsAction::Install));
    send(0, Command::ExportDiagnostics);
    let check_report = |snapshot: &Snapshot, plugin: &str| {
        let report = snapshot.state.report.as_deref().unwrap().as_ref().unwrap();
        let json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&report.json_path).unwrap()).unwrap();
        assert_eq!(json["obs"]["plugin"], plugin);
    };
    let snapshot = wait_for(&updates, |s| s.state.report.is_some());
    check_report(&snapshot, "current");

    send(0, Command::Obs(ObsAction::Remove));
    send(0, Command::ExportDiagnostics);
    controller.shutdown().unwrap();
    let last = updates.try_iter().last().unwrap();
    check_report(&last, "not_installed");
    let obs = last.state.obs.as_ref().unwrap();
    assert_eq!(obs.last_result.as_deref(), Some(&crate::ObsResult::Removed));
    assert!(!obs.plugin_dir.exists());
}

#[test]
fn no_op_and_rejected_edits_acknowledge_the_input_without_changing_settings() {
    let temp = tempfile::tempdir().unwrap();
    let mut worker = new_worker(&temp, &Fakes::new());
    let edit = |sequence, db| {
        Message::Command(
            sequence,
            Command::EditRoute {
                endpoint: fake_endpoint(1),
                edit: RouteEdit::Output(db),
            },
        )
    };
    worker.handle(edit(1, -3.));
    let first = worker.snapshot().unwrap();

    worker.handle(edit(2, -3.));
    let repeated = worker.snapshot().unwrap();
    assert_eq!(repeated.state.applied_command, 2);
    assert_eq!(first.state.applied_command, 1);
    assert!(Arc::ptr_eq(&first.state.settings, &repeated.state.settings));

    worker.command(Command::RequestClose);
    let confirming = worker.snapshot().unwrap();
    worker.handle(edit(3, -6.));
    let rejected = worker.snapshot().unwrap();
    assert_eq!(rejected.state.applied_command, 3);
    assert_eq!(rejected.state.close, CloseState::Confirm);
    assert_eq!(confirming.state.applied_command, 2);
    assert!(Arc::ptr_eq(&first.state.settings, &rejected.state.settings));
    worker.command(Command::AnswerClose(false));
    let resumed = worker.snapshot().unwrap();
    assert_eq!(resumed.state.applied_command, 3);
    assert_eq!(resumed.state.close, CloseState::Open);
    assert!(Arc::ptr_eq(&first.state.settings, &resumed.state.settings));
}

#[test]
fn pending_edit_blocks_restart_and_requires_confirmation_before_quit() {
    let temp = tempfile::tempdir().unwrap();
    let mut worker = new_worker(&temp, &Fakes::new());
    worker.handle(Message::Update(update::Event::Install(
        UpdateState::Installed,
    )));
    assert!(worker.view.ready_to_restart());

    let (tx, rx) = mpsc::channel();
    for command in [
        Command::EditRoute {
            endpoint: fake_endpoint(1),
            edit: RouteEdit::Output(-3.),
        },
        Command::RestartAfterUpdate,
        Command::RequestClose,
        Command::AnswerClose(false),
        Command::SaveSettings(worker.view.settings.disk_revision),
        Command::RestartAfterUpdate,
    ] {
        tx.send(Message::Command(0, command)).unwrap();
    }
    tx.send(Message::Shutdown).unwrap();

    let mut decisions = Vec::new();
    worker.run(&rx, |snapshot| {
        let state = snapshot.state;
        if state.close != CloseState::Open {
            decisions.push((state.close, state.settings.dirty));
        }
    });
    assert_eq!(
        decisions,
        [(CloseState::Confirm, true), (CloseState::Restart, false)]
    );
}

#[test]
fn audio_protection_requires_a_complete_unblocked_inventory() {
    let temp = tempfile::tempdir().unwrap();
    let mut worker = new_worker(&temp, &Fakes::new());
    let rejected = |worker: &mut Worker| {
        worker.command(Command::Run(Action::ProtectAudio));
        assert!(worker.view.task.is_none());
    };
    rejected(&mut worker);
    worker.view_mut().system.audio_process_protected = Some(false);
    assert!(worker.view.can_run(Action::ProtectAudio));

    worker
        .view_mut()
        .inventory_errors
        .push(PortError::other("incomplete"));
    rejected(&mut worker);
    worker.view_mut().inventory_errors.clear();
    worker
        .view_mut()
        .system
        .protection_blocks
        .push(ProtectionBlock::Pending);
    rejected(&mut worker);
}

#[test]
fn update_excludes_recording_and_elevated_tasks() {
    let temp = tempfile::tempdir().unwrap();
    let mut worker = new_worker(&temp, &Fakes::new());
    let updating = |state| Message::Update(update::Event::Install(state));
    let record = Command::StartRecording {
        endpoint: fake_endpoint(10),
        mix: true,
        raw: false,
    };
    worker.handle(updating(UpdateState::Available(Release::default())));

    worker.command(record.clone());
    worker.command(Command::InstallUpdate);
    assert!(worker.recording.is_some());
    assert!(!worker.view.update.state.installing());
    worker.command(Command::StopRecording);

    worker.view_mut().task = Some(Task {
        action: Action::RestartAudio,
        state: TaskState::Running {
            step: TaskStep::WaitingForApproval,
        },
    });
    worker.command(Command::InstallUpdate);
    assert!(!worker.view.update.state.installing());
    worker.view_mut().task = None;

    worker.command(Command::InstallUpdate);
    let downloading = worker.view.update.state.clone();
    assert!(matches!(downloading, UpdateState::Downloading { .. }));
    for state in [downloading, UpdateState::Installed] {
        worker.handle(updating(state));
        worker.command(record.clone());
        worker.command(Command::Run(Action::RestartAudio));
        assert!(worker.recording.is_none());
        assert_eq!(worker.view.task, None);
    }
}

#[test]
fn update_preferences_are_kept() {
    let temp = tempfile::tempdir().unwrap();
    let fakes = Fakes::new();
    new_worker(&temp, &fakes).command(Command::SetAutoUpdateCheck(false));

    let mut worker = new_worker(&temp, &fakes);
    assert!(!worker.view.update.auto_check);
    assert!(!worker.updater.poll());
    worker.command(Command::SetAutoUpdateCheck(true));
    assert!(worker.updater.poll());
    worker.handle(Message::Update(update::Event::Checked(Err(
        PortError::other("offline"),
    ))));
    assert!(!new_worker(&temp, &fakes).updater.poll());
}

#[test]
fn close_joins_the_update_before_collecting_its_final_result() {
    let temp = tempfile::tempdir().unwrap();
    let mut config = test_config(&temp).control;
    std::fs::write(&config.update.exe, b"old").unwrap();
    config.update.http = FakeHttp::Stalled.into_port();
    let (tx, rx) = mpsc::channel();
    let preferences = preferences::load(&config.preferences);
    let mut worker = Worker::new(config, preferences, tx.clone(), mpsc::channel().0);
    let available = UpdateState::Available(Release::default());
    worker.handle(Message::Update(update::Event::Install(available.clone())));
    worker.command(Command::InstallUpdate);
    assert!(worker.view.update.state.installing());

    // 下载只会在退出取消后返回，终态不可能预先排入队列。
    tx.send(Message::Command(1, Command::RequestClose)).unwrap();
    tx.send(Message::Command(2, Command::Refresh)).unwrap();
    let mut last = Snapshot::default();
    worker.run(&rx, |snapshot| last = snapshot);
    assert_eq!(last.state.applied_command, 1);
    assert_eq!(last.state.update.state, available);
}
