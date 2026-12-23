use std::collections::BTreeSet;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use tempfile::TempDir;
use wavesprig_core::App;
use wavesprig_deploy::helper::Output;
use wavesprig_identify::{CaptureMode, CaptureRule};
use wavesprig_session::{Observation, Selection};
use wavesprig_win::ElevatedExit;

use super::*;
use crate::monitor::Observe;
use crate::monitor::tests::{app, attributions, key, observation, observed};
use crate::testing::FakeHttp;
use crate::{Release, UpdateState};

mod hub;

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
        apo: b"apo",
        obs: obs::Plugin::new(&dir.join("obs-plugins"), b"obs"),
        settings: dir.join("settings.json"),
        preferences: dir.join(preferences::FILE_NAME),
        recordings_dir: dir.join("recordings"),
        diagnostics_dir: dir.join("diagnostics"),
        launcher: Arc::new(NoElevation),
        observers: system_observers(),
        preview: Arc::new(SystemPreview),
        update: update::Config {
            http: FakeHttp::Offline.into_port(),
            exe: dir.join("wavesprig.exe"),
        },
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
    let config = Config {
        observers,
        preview: fakes.clone(),
        ..test_config(temp)
    };
    let preferences = preferences::load(&config.preferences);
    let shared = Arc::new(Shared {
        snapshot: RwLock::default(),
        live: RwLock::default(),
        notify: Box::new(|| {}),
    });
    Worker::new(config, preferences, shared, mpsc::channel().0)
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
    worker.command(Command::SetCaptureRule(include.clone()));
    assert_eq!(
        preferences::load(&temp.path().join(preferences::FILE_NAME)).capture,
        include
    );
    assert_eq!(worker.view.capture.rule, include);
    worker.command(Command::SetCaptureRule(CaptureRule::default()));
    worker.command(Command::StartMonitor(endpoint));
    wait_for_selection(&worker, &Selection::All);

    let per_stream = CaptureRule {
        mode: CaptureMode::PerStream,
        ..CaptureRule::default()
    };
    worker.command(Command::SetCaptureRule(per_stream.clone()));
    wait_for_selection(&worker, &Selection::Streams(BTreeSet::new()));
    fakes.open(&[1, 2]);
    worker.command(Command::SelectStream {
        stream: key(1),
        selected: true,
    });
    wait_for_selection(&worker, &Selection::Streams([key(1)].into()));
    worker.publish_live();
    assert_eq!(worker.view.capture.streams, [key(1)].into());

    fakes.open(&[2]);
    worker.publish_live();
    assert!(worker.view.capture.streams.is_empty());
    // 给会话线程留出应用新范围的时间。
    thread::sleep(Duration::from_millis(50));
    let selection = worker.monitor.as_ref().unwrap().selection();
    assert_eq!(selection(), Selection::Streams([key(1)].into()));

    fakes.open(&[1, 2]);
    worker.command(Command::SelectStream {
        stream: key(2),
        selected: true,
    });
    wait_for_selection(&worker, &Selection::Streams([key(2)].into()));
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
    worker.publish_live();
    assert_eq!(fakes.observers(), 0);

    worker.command(Command::StartMonitor(endpoint));
    assert_eq!(fakes.observers(), 1);
    worker.command(Command::StartRecording {
        endpoint,
        mix: true,
        raw: true,
    });
    assert!(worker.recording.is_some());
    assert_eq!(fakes.observers(), 1);
    worker.command(Command::StopRecording);
    worker.command(Command::StartMonitor(fake_endpoint(3)));
    assert_eq!(fakes.observers(), 1);
    worker.command(Command::StopMonitor);
    assert_eq!(fakes.observers(), 0);
    assert_eq!(
        *worker.shared.live.read().unwrap(),
        Arc::new(Live::default())
    );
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
    assert_eq!(info(&worker).confirm_error, Some(ConfirmFailure::Ended));
}

#[test]
fn preview_plays_one_stream_and_stops_with_it() {
    let temp = tempfile::tempdir().unwrap();
    let fakes = Fakes::new();
    let mut worker = new_worker(&temp, &fakes);
    let endpoint = fake_endpoint(5);
    worker.command(Command::Preview(Some(key(1))));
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
    worker.command(Command::Preview(Some(key(1))));
    assert_eq!(info(&worker).preview, playing(key(1)));
    worker.command(Command::Preview(Some(key(2))));
    assert_eq!(fakes.previews(), 1);
    assert_eq!(info(&worker).preview, playing(key(2)));
    worker.command(Command::Preview(None));
    assert_eq!((fakes.previews(), info(&worker).preview.clone()), (0, None));

    worker.command(Command::Preview(Some(key(1))));
    let error = PortError::other("device removed");
    *fakes.failure.lock().unwrap() = Some(error.clone());
    worker.publish_live();
    assert_eq!(fakes.previews(), 0);
    assert_eq!(
        info(&worker).preview,
        Some(Preview {
            stream: key(1),
            state: PreviewState::Failed(error)
        })
    );
    *fakes.failure.lock().unwrap() = None;

    worker.command(Command::Preview(Some(key(2))));
    fakes.open(&[1]);
    worker.publish_live();
    assert_eq!((fakes.previews(), info(&worker).preview.clone()), (0, None));

    worker.command(Command::Preview(Some(key(1))));
    worker.command(Command::StopMonitor);
    assert_eq!(fakes.previews(), 0);
    worker.command(Command::StartMonitor(endpoint));
    worker.command(Command::Preview(Some(key(1))));
    worker.command(Command::StartMonitor(fake_endpoint(6)));
    assert_eq!(fakes.previews(), 0);
    worker.command(Command::StartMonitor(endpoint));
    assert_eq!(fakes.checks.load(Ordering::Relaxed), 2);

    *fakes.refuse_raw.lock().unwrap() = true;
    worker.command(Command::Preview(Some(key(1))));
    assert_eq!(info(&worker).preview_support, PreviewSupport::Unsupported);
    assert_eq!(info(&worker).preview, None);
    let starts = fakes.starts.load(Ordering::Relaxed);
    worker.command(Command::Preview(Some(key(1))));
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
    worker.command(Command::Preview(Some(key(1))));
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

    worker.view.task = Some(Task {
        action: Action::RestartAudio,
        endpoint: None,
        state: TaskState::Running {
            step: TaskStep::WaitingForApproval,
        },
    });
    worker.command(Command::InstallUpdate);
    assert!(!worker.view.update.state.installing());
    worker.view.task = None;

    worker.command(Command::InstallUpdate);
    let downloading = worker.view.update.state.clone();
    assert!(matches!(downloading, UpdateState::Downloading { .. }));
    for state in [downloading, UpdateState::Installed] {
        worker.handle(updating(state));
        worker.command(record.clone());
        worker.command(Command::Run {
            action: Action::RestartAudio,
            endpoint: None,
        });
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
