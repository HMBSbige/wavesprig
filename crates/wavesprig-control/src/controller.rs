//! 控制线程串行处理命令并发布快照；耗时的插件操作和诊断导出不阻塞监测、录音与设置。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle, ThreadId};
use std::time::{Duration, Instant};

use wavesprig_core::{App, EndpointId, StreamKey};
use wavesprig_deploy::ports::PortError;
use wavesprig_session::CaptureScope;
use wavesprig_win::io_error;

use crate::elevate::{self, Launcher, SystemLauncher};
use crate::health::Health;
use crate::inventory::SystemReader;
use crate::model::{
    Action, CloseState, Command, ControlState, Live, Monitor as MonitorInfo, MonitorError,
    ObsAction, ObsView, Preview, PreviewState, PreviewSupport, Recording, RecordingError,
    RecordingProgress, RecordingState, ReportView, Snapshot, Task, TaskOutcome, TaskState,
    TaskStep,
};
use crate::monitor::{Monitor, Observers, system_observers};
use crate::preferences::{self, Preferences};
use crate::preview::{PreviewError, PreviewPort, Previewing, SystemPreview};
use crate::record::Recorder;
use crate::settings::SettingsModel;
use crate::update::{self, Updater};
use crate::{diagnostics, obs};

const HEALTH_INTERVAL: Duration = Duration::from_secs(1);
const LIVE_INTERVAL: Duration = Duration::from_millis(100);
/// 设备通知后合并刷新的等待时间。
const DEBOUNCE: Duration = Duration::from_millis(400);
/// 没有通知时也定期重读清单，发现驱动更新等外部改动。
const INVENTORY_INTERVAL: Duration = Duration::from_secs(30);
const SETTINGS_INTERVAL: Duration = Duration::from_secs(1);

pub struct Config {
    control: ControlConfig,
    obs: obs::Plugin,
    diagnostics_dir: PathBuf,
}

struct ControlConfig {
    apo: &'static [u8],
    settings: PathBuf,
    preferences: PathBuf,
    recordings_dir: PathBuf,
    launcher: Arc<dyn Launcher>,
    observers: Arc<Observers>,
    preview: Arc<dyn PreviewPort>,
    update: update::Config,
}

impl Config {
    pub fn system(apo: &'static [u8], obs: &'static [u8]) -> Result<Self, String> {
        let settings = wavesprig_settings::default_path().ok_or("APPDATA is not set")?;
        let data = settings.parent().unwrap_or(&settings);
        let recordings = wavesprig_win::music_folder()
            .map_or_else(|_| data.join("Recordings"), |music| music.join("WaveSprig"));
        Ok(Self {
            obs: obs::Plugin::system(obs).ok_or("ProgramData is not set")?,
            diagnostics_dir: data.join("Diagnostics"),
            control: ControlConfig {
                apo,
                preferences: data.join(preferences::FILE_NAME),
                update: update::Config::system()?,
                settings,
                recordings_dir: recordings,
                launcher: Arc::new(SystemLauncher),
                observers: system_observers(),
                preview: Arc::new(SystemPreview),
            },
        })
    }
}

enum Message {
    Command(u64, Command),
    DevicesChanged,
    Task { thread: ThreadId, step: TaskStep },
    Update(update::Event),
    Obs(Arc<ObsView>),
    Report(Arc<Result<ReportView, PortError>>),
    Shutdown,
}

enum FileJob {
    Obs(ObsAction),
    Export(Arc<ControlState>),
    Finish(Sender<()>),
}

fn run_files(
    plugin: &obs::Plugin,
    diagnostics_dir: &Path,
    jobs: Receiver<FileJob>,
    tx: &Sender<Message>,
) {
    let mut obs = None;
    for job in jobs {
        let result = match job {
            FileJob::Finish(done) => {
                let _ = done.send(());
                break;
            }
            FileJob::Obs(action) => {
                let current = Arc::new(plugin.apply(action, obs.as_deref()));
                obs = Some(Arc::clone(&current));
                Message::Obs(current)
            }
            FileJob::Export(mut snapshot) => {
                // 导出包含排在它之前的插件操作，其他状态取请求时的快照。
                if snapshot.obs != obs {
                    Arc::make_mut(&mut snapshot).obs.clone_from(&obs);
                }
                Message::Report(Arc::new(diagnostics::export(&snapshot, diagnostics_dir)))
            }
        };
        let _ = tx.send(result);
    }
}

/// 界面持有的句柄。释放时停止后台线程，录音随之收尾。
pub struct Controller {
    tx: Sender<Message>,
    thread: Option<JoinHandle<()>>,
}

impl Controller {
    /// 首帧语言在启动后台线程前发布。后续快照包含完整状态，可覆盖未消费的旧快照。
    pub fn start(
        config: Config,
        mut publish: impl FnMut(Snapshot) + Send + 'static,
    ) -> Result<Self, String> {
        let preferences = preferences::load(&config.control.preferences);
        publish(Snapshot {
            state: Arc::new(ControlState {
                loading: true,
                language: preferences.language.clone(),
                ..ControlState::default()
            }),
            ..Snapshot::default()
        });
        let (tx, rx) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("wavesprig-control".into())
            .spawn({
                let tx = tx.clone();
                move || {
                    // 文件任务和控制器同寿命。即使控制线程异常退出，也先排空文件队列再关闭快照通道。
                    thread::scope(|scope| {
                        let (jobs, files) = mpsc::channel();
                        let replies = tx.clone();
                        scope.spawn(move || {
                            run_files(&config.obs, &config.diagnostics_dir, files, &replies);
                        });
                        Worker::new(config.control, preferences, tx, jobs).run(&rx, &mut publish);
                    });
                }
            })
            .map_err(|e| format!("spawn the control thread: {e}"))?;
        Ok(Self {
            tx,
            thread: Some(thread),
        })
    }

    pub fn sender(&self) -> impl Fn(u64, Command) + use<> {
        let tx = self.tx.clone();
        move |sequence, command| {
            let _ = tx.send(Message::Command(sequence, command));
        }
    }

    /// 最终结果仍通过快照发布；等待文件队列和后台线程全部退出。
    pub fn shutdown(&mut self) -> thread::Result<()> {
        let Some(thread) = self.thread.take() else {
            return Ok(());
        };
        let _ = self.tx.send(Message::Shutdown);
        thread.join()
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

struct Worker {
    config: ControlConfig,
    jobs: Sender<FileJob>,
    published: Snapshot,
    tx: Sender<Message>,
    reader: Option<SystemReader>,
    task_thread: Option<JoinHandle<TaskState>>,
    view: Arc<ControlState>,
    live: Arc<Live>,
    monitor: Option<Monitor>,
    /// 各端点能否试听；检查要激活设备，每个端点只查一次（出错时下次开始监测再查）。
    preview_support: HashMap<EndpointId, PreviewSupport>,
    previewing: Option<Box<dyn Previewing>>,
    recording: Option<Recorder>,
    settings: SettingsModel,
    updater: Updater,
    next_inventory: Instant,
    next_health: Instant,
    next_live: Instant,
    next_settings: Instant,
}

impl Worker {
    fn new(
        config: ControlConfig,
        preferences: Preferences,
        tx: Sender<Message>,
        jobs: Sender<FileJob>,
    ) -> Self {
        let updater = Updater::new(config.update.clone(), &preferences.update, {
            let tx = tx.clone();
            move |event| {
                let _ = tx.send(Message::Update(event));
            }
        });
        let now = Instant::now();
        let settings = SettingsModel::load(&config.settings);
        let view = Arc::new(ControlState {
            loading: true,
            language: preferences.language,
            capture: CaptureScope {
                rule: preferences.capture,
                ..CaptureScope::default()
            },
            settings: Arc::new(settings.view()),
            recordings_dir: config.recordings_dir.clone(),
            update: updater.view().clone(),
            ..ControlState::default()
        });
        Self {
            settings,
            updater,
            view,
            live: Arc::default(),
            config,
            jobs,
            published: Snapshot::default(),
            tx,
            reader: None,
            task_thread: None,
            monitor: None,
            preview_support: HashMap::new(),
            previewing: None,
            recording: None,
            next_inventory: now,
            next_health: now,
            next_live: now,
            next_settings: now + SETTINGS_INTERVAL,
        }
    }

    fn view_mut(&mut self) -> &mut ControlState {
        Arc::make_mut(&mut self.view)
    }

    fn run(mut self, rx: &Receiver<Message>, mut publish: impl FnMut(Snapshot)) {
        let _ = self.jobs.send(FileJob::Obs(ObsAction::Refresh));
        loop {
            let now = Instant::now();
            let mut deadline = self
                .next_health
                .min(self.next_settings)
                .min(self.next_inventory);
            if self.monitor.is_some() {
                deadline = deadline.min(self.next_live);
            }
            match rx.recv_timeout(deadline.saturating_duration_since(now)) {
                Ok(Message::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(message) => self.handle(message),
                Err(RecvTimeoutError::Timeout) => {}
            }
            let closing = matches!(self.view.close, CloseState::Quit | CloseState::Restart);
            if !closing {
                self.tick();
            }
            if let Some(snapshot) = self.snapshot() {
                publish(snapshot);
            }
            if closing {
                break;
            }
        }
        let (done, files) = mpsc::channel();
        let _ = self.jobs.send(FileJob::Finish(done));
        self.stop_monitor();
        self.finish_task();
        // 退出可能与更新替换并发。等到回滚结束，再发布旧程序所在位置。
        self.updater.stop_job();
        let _ = files.recv();
        for message in rx.try_iter() {
            if matches!(
                message,
                Message::Obs(_) | Message::Report(_) | Message::Update(update::Event::Install(_))
            ) {
                self.handle(message);
            }
        }
        if let Some(snapshot) = self.snapshot() {
            publish(snapshot);
        }
    }

    fn tick(&mut self) {
        if self
            .task_thread
            .as_ref()
            .is_some_and(JoinHandle::is_finished)
        {
            self.finish_task();
        }
        let now = Instant::now();
        if now >= self.next_inventory {
            self.refresh_inventory(now);
        }
        if now >= self.next_health {
            self.next_health = now + HEALTH_INTERVAL;
            self.observe();
        }
        if now >= self.next_settings {
            self.next_settings = now + SETTINGS_INTERVAL;
            if self.settings.poll() {
                self.sync_settings();
            }
        }
        if self.updater.poll() {
            self.sync_update();
        }
        if self.monitor.is_some() && now >= self.next_live {
            self.next_live = now + LIVE_INTERVAL;
            self.sync_live();
        }
    }

    fn handle(&mut self, message: Message) {
        match message {
            Message::Command(sequence, command) => {
                // 即使命令无效或正在等待退出确认，也要发布回执，让控件恢复到实际值。
                self.view_mut().applied_command = sequence;
                self.command(command);
            }
            Message::DevicesChanged => {
                self.next_inventory = self.next_inventory.min(Instant::now() + DEBOUNCE);
            }
            Message::Task { thread, step } => {
                // 已回收线程的排队进度不能覆盖终态或下一项任务。
                if self
                    .task_thread
                    .as_ref()
                    .is_some_and(|task| task.thread().id() == thread)
                    && let Some(task) = &mut self.view_mut().task
                {
                    task.state = TaskState::Running { step };
                }
            }
            Message::Update(event) => {
                let checked = matches!(event, update::Event::Checked(_));
                self.updater.handle(event);
                self.sync_update();
                if checked {
                    self.save_preferences();
                }
            }
            Message::Obs(obs) => self.view_mut().obs = Some(obs),
            Message::Report(report) => self.view_mut().report = Some(report),
            Message::Shutdown => {}
        }
    }

    fn command(&mut self, command: Command) {
        match command {
            Command::AnswerClose(confirmed) => {
                if self.view.close != CloseState::Confirm {
                    return;
                }
                self.view_mut().close = if confirmed {
                    CloseState::Quit
                } else {
                    CloseState::Open
                };
            }
            _ if self.view.close != CloseState::Open => {}
            Command::EditRoute { endpoint, edit } => {
                if self.settings.edit(endpoint, edit) {
                    self.sync_settings();
                }
            }
            Command::RequestClose => {
                self.view_mut().close = if self.view.settings.dirty || self.view.is_recording() {
                    CloseState::Confirm
                } else {
                    CloseState::Quit
                };
            }
            Command::RestartAfterUpdate => {
                if !self.view.ready_to_restart() {
                    return;
                }
                self.view_mut().close = CloseState::Restart;
            }
            Command::Refresh => {
                self.next_inventory = Instant::now();
                let _ = self.jobs.send(FileJob::Obs(ObsAction::Refresh));
            }
            Command::Run(action) => self.run_task(action),
            Command::DismissTask => {
                if !self.view.busy() {
                    self.view_mut().task = None;
                }
            }
            Command::StartMonitor(endpoint) => self.start_monitor(endpoint),
            Command::StopMonitor => {
                if self.recording.is_none() {
                    self.stop_monitor();
                }
            }
            Command::StartRecording { endpoint, mix, raw } => {
                self.start_recording(endpoint, mix, raw);
            }
            Command::StopRecording => self.stop_recording(),
            Command::SetRecordingsDir(dir) => self.view_mut().recordings_dir = dir,
            Command::SaveSettings(revision) => {
                self.settings.save(revision);
                self.sync_settings();
            }
            Command::RevertSettings => {
                self.settings.revert();
                self.sync_settings();
            }
            Command::ResetSettings(revision) => {
                self.settings.reset(revision);
                self.sync_settings();
            }
            Command::Obs(action) => {
                let _ = self.jobs.send(FileJob::Obs(action));
            }
            Command::ExportDiagnostics => {
                let _ = self.jobs.send(FileJob::Export(Arc::clone(&self.view)));
            }
            Command::SetLanguage(tag) => {
                if tag != self.view.language {
                    self.view_mut().language = tag;
                    self.save_preferences();
                }
            }
            Command::SetCaptureMode(mode) => {
                if self.view.capture.rule.mode != mode {
                    self.view_mut().capture.rule.mode = mode;
                    self.save_rule();
                }
            }
            Command::SetAcceptGuesses(accept) => {
                if self.view.capture.rule.accept_guesses != accept {
                    self.view_mut().capture.rule.accept_guesses = accept;
                    self.save_rule();
                }
            }
            Command::SelectApp { app, selected } => {
                let apps = &mut self.view_mut().capture.rule.apps;
                let changed = if selected {
                    apps.insert(app)
                } else {
                    apps.remove(&app)
                };
                if changed {
                    self.save_rule();
                }
            }
            Command::SelectStream { stream, selected } => {
                if !self.live.streams.iter().any(|row| row.key == stream) {
                    return;
                }
                let streams = &mut self.view_mut().capture.streams;
                let changed = if selected {
                    streams.insert(stream)
                } else {
                    streams.remove(&stream)
                };
                if changed {
                    self.apply_scope();
                }
            }
            Command::ConfirmSource { stream, app } => self.confirm(stream, app),
            Command::TogglePreview(stream) => self.toggle_preview(stream),
            Command::SetAutoUpdateCheck(enabled) => {
                if enabled != self.view.update.auto_check {
                    self.updater.set_auto_check(enabled);
                    self.sync_update();
                    self.save_preferences();
                }
            }
            Command::CheckForUpdates => {
                self.updater.check(true);
                self.sync_update();
            }
            Command::InstallUpdate => {
                if self.view.can_install_update() {
                    self.updater.install();
                    self.sync_update();
                }
            }
            Command::CancelUpdate => self.updater.cancel(),
        }
    }

    fn save_preferences(&mut self) {
        let preferences = Preferences {
            language: self.view.language.clone(),
            capture: self.view.capture.rule.clone(),
            update: self.updater.preferences(),
        };
        self.view_mut().preferences_error =
            preferences::save(&self.config.preferences, &preferences).err();
    }

    fn save_rule(&mut self) {
        self.save_preferences();
        self.apply_scope();
    }

    fn apply_scope(&self) {
        if let Some(monitor) = &self.monitor {
            monitor.set_scope(self.view.capture.clone());
        }
    }

    fn confirm(&mut self, stream: StreamKey, app: Option<App>) {
        let (Some(monitor), Some(info)) =
            (&self.monitor, &mut Arc::make_mut(&mut self.view).monitor)
        else {
            return;
        };
        info.confirm_error = monitor.confirm(stream, app).err();
    }

    fn toggle_preview(&mut self, stream: StreamKey) {
        self.previewing = None;
        let (Some(monitor), Some(info)) =
            (&self.monitor, &mut Arc::make_mut(&mut self.view).monitor)
        else {
            return;
        };
        let stop = info.playing(stream);
        info.preview = None;
        if stop || info.error.is_some() || info.preview_support != PreviewSupport::Supported {
            return;
        }
        match self.config.preview.start(monitor.endpoint(), stream) {
            Ok(playing) => {
                self.previewing = Some(playing);
                info.preview = Some(Preview {
                    stream,
                    state: PreviewState::Playing,
                });
            }
            Err(PreviewError::RawUnsupported) => {
                info.preview_support = PreviewSupport::Unsupported;
                self.preview_support
                    .insert(monitor.endpoint(), PreviewSupport::Unsupported);
            }
            Err(PreviewError::Failed(error)) => {
                info.preview = Some(Preview {
                    stream,
                    state: PreviewState::Failed(error),
                });
            }
        }
    }

    fn stop_monitor(&mut self) {
        self.previewing = None;
        self.stop_recording();
        self.monitor = None;
        if self.view.monitor.is_some() || !self.view.capture.streams.is_empty() {
            let view = self.view_mut();
            view.capture.streams.clear();
            view.monitor = None;
        }
        self.sync_live();
    }

    fn check_preview(&mut self, endpoint: EndpointId) -> PreviewSupport {
        if let Some(known @ (PreviewSupport::Supported | PreviewSupport::Unsupported)) =
            self.preview_support.get(&endpoint)
        {
            return known.clone();
        }
        let support = match self.config.preview.supports_raw(endpoint) {
            Ok(true) => PreviewSupport::Supported,
            Ok(false) => PreviewSupport::Unsupported,
            Err(error) => PreviewSupport::Failed(error),
        };
        self.preview_support.insert(endpoint, support.clone());
        support
    }

    fn run_task(&mut self, action: Action) {
        if !self.view.can_run(action) {
            return;
        }
        let launcher = Arc::clone(&self.config.launcher);
        let tx = self.tx.clone();
        let spawned = thread::Builder::new()
            .name("wavesprig-elevate".into())
            .spawn(move || {
                let thread = thread::current().id();
                elevate::run(&*launcher, action, |step| {
                    let _ = tx.send(Message::Task { thread, step });
                })
            });
        let state = match spawned {
            Ok(thread) => {
                self.task_thread = Some(thread);
                TaskState::Running {
                    step: TaskStep::Preparing,
                }
            }
            Err(e) => TaskState::Finished(TaskOutcome::LaunchFailed {
                error: io_error("spawn thread", &e),
            }),
        };
        self.view_mut().task = Some(Task { action, state });
    }

    /// 运行中只回收已结束的线程；退出时等待完整流程，包括卸载的第二阶段。
    fn finish_task(&mut self) {
        let Some(thread) = self.task_thread.take() else {
            return;
        };
        let state = thread.join().unwrap_or_else(|_| {
            TaskState::Finished(TaskOutcome::LaunchFailed {
                error: PortError::other("elevated task thread panicked"),
            })
        });
        if let Some(task) = &mut self.view_mut().task {
            task.state = state;
        }
        self.next_inventory = Instant::now();
    }

    fn start_monitor(&mut self, endpoint: EndpointId) {
        // 录音期间不切换监测对象，以免录音中断。
        if self.recording.is_some()
            || self
                .monitor
                .as_ref()
                .is_some_and(|m| m.endpoint() == endpoint)
        {
            return;
        }
        self.stop_monitor();
        let rate = self
            .view
            .endpoint(endpoint)
            .and_then(|e| e.format.map(wavesprig_core::StreamFormat::sample_rate));
        let observer = (self.config.observers)(endpoint);
        let started = Monitor::start(
            endpoint,
            self.settings.route(endpoint),
            rate,
            self.view.capture.clone(),
            observer,
        );
        let (error, preview_support) = match started {
            Ok(monitor) => {
                self.monitor = Some(monitor);
                (None, self.check_preview(endpoint))
            }
            Err(error) => (
                Some(MonitorError::Start(error)),
                self.preview_support
                    .get(&endpoint)
                    .cloned()
                    .unwrap_or_default(),
            ),
        };
        self.view_mut().monitor = Some(MonitorInfo {
            endpoint,
            error,
            preview_support,
            preview: None,
            confirm_error: None,
        });
        self.next_live = Instant::now();
    }

    /// 混音与原始录音都按监测会话的采集范围筛选流，所以总要先启动监测。
    fn start_recording(&mut self, endpoint: EndpointId, mix: bool, raw: bool) {
        if !self.view.can_record(endpoint) || !(mix || raw) {
            return;
        }
        self.start_monitor(endpoint);
        let Some(monitor) = self.monitor.as_ref().filter(|m| m.endpoint() == endpoint) else {
            self.view_mut().recording = Some(failed_recording(endpoint, RecordingError::NoMonitor));
            return;
        };
        if let Some(error) = monitor.stopped() {
            self.view_mut().recording =
                Some(failed_recording(endpoint, RecordingError::Session(error)));
            return;
        }
        let source = mix.then(|| monitor.mix());
        let selection = raw.then(|| monitor.selection());
        match Recorder::start(&self.view.recordings_dir, endpoint, source, selection) {
            Ok(recorder) => {
                self.recording = Some(recorder);
                self.view_mut().recording = Some(Recording {
                    endpoint,
                    state: RecordingState::Recording,
                });
            }
            Err(error) => {
                self.view_mut().recording = Some(failed_recording(endpoint, error));
            }
        }
        self.next_live = Instant::now();
    }

    fn stop_recording(&mut self) {
        let Some(active) = self.recording.take() else {
            return;
        };
        let failure = self
            .monitor
            .as_ref()
            .and_then(Monitor::stopped)
            .map(RecordingError::Session);
        self.view_mut().recording = Some(active.finish(failure));
        if self.live.recording.is_some() {
            Arc::make_mut(&mut self.live).recording = None;
        }
    }

    fn sync_settings(&mut self) {
        if let Some(monitor) = &self.monitor {
            let endpoint = monitor.endpoint();
            let route = self.settings.route(endpoint);
            if route != self.view.settings.route(endpoint) {
                monitor.set_route(route);
            }
        }
        self.view_mut().settings = Arc::new(self.settings.view());
    }

    fn sync_update(&mut self) {
        self.view_mut().update = self.updater.view().clone();
    }

    fn sync_live(&mut self) {
        let mut live = Live::default();
        if let (Some(monitor), Some(info)) = (&mut self.monitor, &self.view.monitor) {
            let (status, error) = monitor.live(&self.view.capture.rule);
            live = status;
            let error = error.map(MonitorError::Session);
            if info.error != error
                && let Some(info) = &mut self.view_mut().monitor
            {
                info.error = error;
            }
            self.track_streams();
        }
        if let Some(active) = &self.recording {
            let (progress, failed) = active.progress();
            if failed || self.view.monitor.as_ref().is_some_and(MonitorInfo::stopped) {
                self.stop_recording();
            } else {
                live.recording = Some(progress);
            }
        }
        if *self.live != live {
            self.live = Arc::new(live);
        }
    }

    /// 流结束时移除它的勾选；正在试听的流结束或播放出错时停止试听。
    /// 会话仍保留结束的流，才能播完延迟缓冲中的尾音；流标识不会复用。
    fn track_streams(&mut self) {
        let Some(monitor) = &self.monitor else {
            return;
        };
        // ended 会查找观察到的流，只检查一遍；没有结束的勾选时不复制状态或集合。
        let ended: Vec<_> = self
            .view
            .capture
            .streams
            .iter()
            .copied()
            .filter(|key| monitor.ended(*key))
            .collect();
        if !ended.is_empty() {
            let capture = &mut Arc::make_mut(&mut self.view).capture;
            for key in ended {
                capture.streams.remove(&key);
            }
        }
        let Some(preview) = self
            .view
            .monitor
            .as_ref()
            .and_then(|info| info.preview.as_ref())
        else {
            return;
        };
        let preview = if monitor.ended(preview.stream) {
            None
        } else if let Some(error) = self.previewing.as_ref().and_then(|p| p.failure()) {
            Some(Preview {
                stream: preview.stream,
                state: PreviewState::Failed(error),
            })
        } else {
            return;
        };
        self.previewing = None;
        if let Some(info) = &mut self.view_mut().monitor {
            info.preview = preview;
        }
    }

    fn refresh_inventory(&mut self, now: Instant) {
        self.next_inventory = now + INVENTORY_INTERVAL;
        let result = (|| {
            let reader = match &mut self.reader {
                Some(reader) => reader,
                None => self.reader.insert(SystemReader::new(self.config.apo)?),
            };
            let tx = self.tx.clone();
            reader.read(move || {
                let _ = tx.send(Message::DevicesChanged);
            })
        })();
        let view = Arc::make_mut(&mut self.view);
        view.loading = false;
        match result {
            Ok(inventory) => {
                view.inventory_errors = inventory.errors;
                view.system = inventory.system;
                view.endpoints = inventory.endpoints.into();
                self.next_health = now;
            }
            Err(error) => {
                view.system.audio_process_protected = None;
                for endpoint in Arc::make_mut(&mut view.endpoints) {
                    endpoint.health = Health::Unknown {
                        error: error.clone(),
                    };
                }
                view.inventory_errors = vec![error];
            }
        }
    }

    fn observe(&mut self) {
        let Some(reader) = &mut self.reader else {
            return;
        };
        if self.view.system.audio_process_protected.is_none() {
            return;
        }
        #[expect(
            clippy::indexing_slicing,
            reason = "i 始终在切片内；仅在观察结果变化时写时复制，不改变长度"
        )]
        for i in 0..self.view.endpoints.len() {
            if let Some((hub, health)) = reader.observe(&self.view.endpoints[i]) {
                let view = Arc::make_mut(&mut self.view);
                let endpoint = &mut Arc::make_mut(&mut view.endpoints)[i];
                endpoint.hub = hub;
                endpoint.health = health;
            }
        }
    }

    fn snapshot(&mut self) -> Option<Snapshot> {
        // 仅电平变化时复用控制状态，切换设备时两者仍作为一个整体发布。
        if Arc::ptr_eq(&self.published.state, &self.view)
            && Arc::ptr_eq(&self.published.live, &self.live)
        {
            return None;
        }
        self.published.state.clone_from(&self.view);
        self.published.live.clone_from(&self.live);
        Some(self.published.clone())
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // 控制线程异常退出时也不能遗弃已启动的提权流程。
        self.finish_task();
    }
}

fn failed_recording(endpoint: EndpointId, error: RecordingError) -> Recording {
    Recording {
        endpoint,
        state: RecordingState::Stopped {
            files: Vec::new(),
            progress: RecordingProgress::default(),
            error: Some(error),
        },
    }
}

#[cfg(test)]
mod tests;
