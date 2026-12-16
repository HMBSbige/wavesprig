//! 后台控制器：在专用线程上执行全部系统访问。界面只发命令、读快照，从不等待。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, PoisonError, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use wavesprig_core::{App, EndpointId, EndpointState, StreamKey};
use wavesprig_deploy::ports::PortError;
use wavesprig_session::{CaptureScope, ConfirmError};
use wavesprig_shm::{qpc_frequency, qpc_now};
use wavesprig_win::{EndpointWatcher, PeakMeter, current_user_sid, io_error, port_error};

use crate::elevate::{self, Launcher, Request, SystemLauncher};
use crate::health::{self, BypassTracker, FAILURE_RECENT, Inputs};
use crate::inventory::{self, SystemReader};
use crate::model::{
    Action, CaptureView, Command, ConfirmFailure, Live, Monitor as MonitorInfo, MonitorError,
    ObsResult, Preview, PreviewState, PreviewSupport, Recording, RecordingError, RecordingState,
    Snapshot, Task, TaskOutcome, TaskState, TaskStep,
};
use crate::monitor::{Monitor, Observers, system_observers};
use crate::preferences::{self, Preferences};
use crate::preview::{PreviewError, PreviewPort, Previewing, system_preview};
use crate::record::Recorder;
use crate::settings::SettingsModel;
use crate::{diagnostics, obs};

const HEALTH_INTERVAL: Duration = Duration::from_secs(1);
const LIVE_INTERVAL: Duration = Duration::from_millis(100);
/// 设备通知后合并刷新的等待时间。
const DEBOUNCE: Duration = Duration::from_millis(400);
/// 没有通知时也定期重读清单，发现驱动更新等外部改动。
const INVENTORY_INTERVAL: Duration = Duration::from_secs(30);
const SETTINGS_INTERVAL: Duration = Duration::from_secs(1);

pub const HELPER_NAME: &str = "wavesprig-setup.exe";

pub struct Config {
    helper: PathBuf,
    apo_dll: PathBuf,
    obs_plugin: PathBuf,
    obs_plugins_dir: PathBuf,
    settings: PathBuf,
    preferences: PathBuf,
    recordings_dir: PathBuf,
    diagnostics_dir: PathBuf,
    launcher: Arc<dyn Launcher>,
    observers: Arc<Observers>,
    preview: Arc<dyn PreviewPort>,
}

impl Config {
    pub fn system() -> Result<Self, String> {
        let exe = std::env::current_exe()
            .map_err(|e| io_error("locate the executable", &e).to_string())?;
        let dir = exe.parent().unwrap_or(&exe);
        let settings = wavesprig_settings::default_path().ok_or("APPDATA is not set")?;
        let data = settings.parent().unwrap_or(&settings);
        let recordings = wavesprig_win::music_folder()
            .map(|music| music.join("WaveSprig"))
            .unwrap_or_else(|_| data.join("Recordings"));
        Ok(Self {
            helper: dir.join(HELPER_NAME),
            apo_dll: dir.join(wavesprig_core::apo::APO_DLL_NAME),
            obs_plugin: dir.join(obs::SOURCE_NAME),
            obs_plugins_dir: obs::default_plugins_dir().ok_or("ProgramData is not set")?,
            preferences: data.join(preferences::FILE_NAME),
            diagnostics_dir: data.join("Diagnostics"),
            settings,
            recordings_dir: recordings,
            launcher: Arc::new(SystemLauncher),
            observers: system_observers(),
            preview: system_preview(),
        })
    }
}

struct Shared {
    snapshot: RwLock<Arc<Snapshot>>,
    live: RwLock<Arc<Live>>,
    notify: Box<dyn Fn() + Send + Sync>,
}

enum Message {
    Command(Command),
    DevicesChanged,
    Task(TaskState),
    Shutdown,
}

/// 界面持有的句柄。释放时停止后台线程，录音随之收尾。
pub struct Controller {
    tx: Sender<Message>,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Controller {
    /// 启动后台线程。`notify` 在快照变化时调用（任意线程），界面据此重绘。
    /// 偏好在返回前读出，界面首帧即可按它选择语言。
    pub fn start(config: Config, notify: impl Fn() + Send + Sync + 'static) -> Self {
        let preferences = preferences::load(&config.preferences);
        let shared = Arc::new(Shared {
            snapshot: RwLock::new(Arc::new(Snapshot {
                loading: true,
                language: preferences.language.clone(),
                ..Snapshot::default()
            })),
            live: RwLock::default(),
            notify: Box::new(notify),
        });
        let (tx, rx) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("wavesprig-control".into())
            .spawn({
                let (shared, tx) = (Arc::clone(&shared), tx.clone());
                move || Worker::new(config, preferences, shared, tx).run(&rx)
            })
            .expect("spawn the control thread");
        Self {
            tx,
            shared,
            thread: Some(thread),
        }
    }

    pub fn snapshot(&self) -> Arc<Snapshot> {
        Arc::clone(
            &self
                .shared
                .snapshot
                .read()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }

    pub fn live(&self) -> Arc<Live> {
        Arc::clone(
            &self
                .shared
                .live
                .read()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }

    pub fn send(&self, command: Command) {
        let _ = self.tx.send(Message::Command(command));
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        let _ = self.tx.send(Message::Shutdown);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Worker {
    config: Config,
    shared: Arc<Shared>,
    tx: Sender<Message>,
    reader: Result<SystemReader, PortError>,
    _watcher: Option<EndpointWatcher>,
    view: Snapshot,
    trackers: HashMap<EndpointId, BypassTracker>,
    meters: HashMap<EndpointId, PeakMeter>,
    sid: Result<String, PortError>,
    monitor: Option<Monitor>,
    /// 各端点能否试听；检查要激活设备，每个端点只查一次（出错时下次开始监测再查）。
    preview_support: HashMap<EndpointId, PreviewSupport>,
    previewing: Option<Box<dyn Previewing>>,
    recording: Option<Recorder>,
    settings: SettingsModel,
    dirty: bool,
    refresh_at: Option<Instant>,
    next_inventory: Instant,
    next_health: Instant,
    next_live: Instant,
    next_settings: Instant,
}

impl Worker {
    fn new(
        config: Config,
        preferences: Preferences,
        shared: Arc<Shared>,
        tx: Sender<Message>,
    ) -> Self {
        let reader = SystemReader::new();
        let watcher = reader.as_ref().ok().and_then(|r| {
            let tx = tx.clone();
            r.endpoints
                .watch(move |_| {
                    let _ = tx.send(Message::DevicesChanged);
                })
                .ok()
        });
        let now = Instant::now();
        let settings = SettingsModel::load(&config.settings);
        let view = Snapshot {
            loading: true,
            language: preferences.language,
            capture: CaptureView {
                rule: preferences.capture,
                ..CaptureView::default()
            },
            settings: Arc::new(settings.view()),
            recordings_dir: config.recordings_dir.clone(),
            ..Snapshot::default()
        };
        Self {
            settings,
            view,
            sid: current_user_sid().map_err(|e| port_error("read the current user SID", e)),
            config,
            shared,
            tx,
            reader,
            _watcher: watcher,
            trackers: HashMap::new(),
            meters: HashMap::new(),
            monitor: None,
            preview_support: HashMap::new(),
            previewing: None,
            recording: None,
            dirty: true,
            refresh_at: None,
            next_inventory: now,
            next_health: now,
            next_live: now,
            next_settings: now + SETTINGS_INTERVAL,
        }
    }

    fn run(mut self, rx: &Receiver<Message>) {
        self.refresh_obs(None);
        loop {
            let now = Instant::now();
            let mut deadline = self
                .next_health
                .min(self.next_settings)
                .min(self.next_inventory);
            if let Some(at) = self.refresh_at {
                deadline = deadline.min(at);
            }
            if self.monitor.is_some() {
                deadline = deadline.min(self.next_live);
            }
            match rx.recv_timeout(deadline.saturating_duration_since(now)) {
                Ok(Message::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(message) => self.handle(message),
                Err(RecvTimeoutError::Timeout) => {}
            }
            self.tick();
            if std::mem::take(&mut self.dirty) {
                self.publish();
            }
        }
        self.stop_monitor();
    }

    fn tick(&mut self) {
        let now = Instant::now();
        if self.refresh_at.is_some_and(|at| now >= at) || now >= self.next_inventory {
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
        if self.monitor.is_some() && now >= self.next_live {
            self.next_live = now + LIVE_INTERVAL;
            self.publish_live();
        }
    }

    fn handle(&mut self, message: Message) {
        match message {
            Message::Command(command) => self.command(command),
            Message::DevicesChanged => {
                self.refresh_at.get_or_insert(Instant::now() + DEBOUNCE);
            }
            Message::Task(state) => {
                if !matches!(state, TaskState::Running { .. }) {
                    self.refresh_at = Some(Instant::now());
                }
                if let Some(task) = &mut self.view.task {
                    task.state = state;
                    self.dirty = true;
                }
            }
            Message::Shutdown => {}
        }
    }

    fn command(&mut self, command: Command) {
        self.dirty = true;
        match command {
            Command::Refresh => {
                self.refresh_at = Some(Instant::now());
                self.refresh_obs(None);
            }
            Command::Run { action, endpoint } => self.run_task(action, endpoint),
            Command::DismissTask => {
                if !self.view.busy() {
                    self.view.task = None;
                }
            }
            Command::StartMonitor(endpoint) => self.start_monitor(endpoint),
            Command::StopMonitor => {
                self.stop_monitor();
                self.publish_live();
            }
            Command::StartRecording { endpoint, mix, raw } => {
                self.start_recording(endpoint, mix, raw)
            }
            Command::StopRecording => self.stop_recording(),
            Command::SetRecordingsDir(dir) => self.view.recordings_dir = dir,
            Command::EditRoute { endpoint, route } => {
                self.settings.edit(endpoint, route);
                self.sync_settings();
            }
            Command::SaveSettings => {
                let _ = self.settings.save();
                self.sync_settings();
            }
            Command::RevertSettings => {
                self.settings.revert();
                self.sync_settings();
            }
            Command::ResetSettings => {
                let _ = self.settings.reset();
                self.sync_settings();
            }
            Command::RefreshObs => self.refresh_obs(None),
            Command::InstallObsPlugin => {
                let result = obs::install(&self.config.obs_plugins_dir, &self.config.obs_plugin);
                self.refresh_obs(Some(result));
            }
            Command::RemoveObsPlugin => {
                let result = obs::remove(&self.config.obs_plugins_dir);
                self.refresh_obs(Some(result));
            }
            Command::ExportDiagnostics => {
                self.view.report = Some(diagnostics::export(
                    &self.view,
                    &self.config.diagnostics_dir,
                ));
            }
            Command::Reveal(path) => reveal(&path),
            Command::SetLanguage(tag) => {
                if tag != self.view.language {
                    self.view.language = tag;
                    self.save_preferences();
                }
            }
            Command::SetCaptureRule(rule) => {
                if rule != self.view.capture.rule {
                    self.view.capture.rule = rule;
                    self.save_preferences();
                    self.apply_scope();
                }
            }
            Command::SelectStream { stream, selected } => {
                let changed = if selected {
                    self.view.capture.streams.insert(stream)
                } else {
                    self.view.capture.streams.remove(&stream)
                };
                if changed {
                    self.apply_scope();
                }
            }
            Command::ConfirmSource { stream, app } => self.confirm(stream, app),
            Command::Preview(stream) => self.preview(stream),
        }
    }

    fn save_preferences(&mut self) {
        let preferences = Preferences {
            language: self.view.language.clone(),
            capture: self.view.capture.rule.clone(),
        };
        self.view.capture.save_error =
            preferences::save(&self.config.preferences, &preferences).err();
    }

    fn scope(&self) -> CaptureScope {
        CaptureScope {
            rule: self.view.capture.rule.clone(),
            streams: self.view.capture.streams.clone(),
        }
    }

    fn apply_scope(&self) {
        if let Some(monitor) = &self.monitor {
            monitor.set_scope(self.scope());
        }
    }

    fn confirm(&mut self, stream: StreamKey, app: Option<App>) {
        let (Some(monitor), Some(info)) = (&self.monitor, &mut self.view.monitor) else {
            return;
        };
        info.confirm_error = match monitor.confirm(stream, app) {
            Ok(()) => None,
            Err(ConfirmError::NoStream(_)) => Some(ConfirmFailure::Ended),
            Err(ConfirmError::Save(e)) => Some(ConfirmFailure::NotSaved(e.to_string())),
        };
    }

    fn preview(&mut self, stream: Option<StreamKey>) {
        self.previewing = None;
        let (Some(monitor), Some(info)) = (&self.monitor, &mut self.view.monitor) else {
            return;
        };
        info.preview = None;
        let Some(stream) = stream else {
            return;
        };
        if info.error.is_some() || info.preview_support != PreviewSupport::Supported {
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
        self.view.monitor = None;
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

    fn run_task(&mut self, action: Action, endpoint: Option<EndpointId>) {
        if self.view.busy() {
            return;
        }
        let state = TaskState::Running {
            step: TaskStep::Preparing,
        };
        self.view.task = Some(Task {
            action,
            endpoint,
            state,
        });
        let fail = |outcome| {
            let _ = self
                .tx
                .send(Message::Task(TaskState::Finished(elevate::failure(
                    outcome,
                ))));
        };
        let sid = match &self.sid {
            Ok(sid) => sid.clone(),
            Err(error) if matches!(action, Action::Enable | Action::Repair) => {
                return fail(TaskOutcome::NoUserSid {
                    error: error.clone(),
                });
            }
            Err(_) => String::new(),
        };
        let (launcher, helper, tx) = (
            Arc::clone(&self.config.launcher),
            self.config.helper.clone(),
            self.tx.clone(),
        );
        let spawned = thread::Builder::new()
            .name("wavesprig-elevate".into())
            .spawn(move || {
                let request = Request {
                    action,
                    endpoint,
                    reader_sid: &sid,
                };
                let completion = elevate::run(&*launcher, &helper, &request, |step| {
                    let _ = tx.send(Message::Task(TaskState::Running { step }));
                });
                let _ = tx.send(Message::Task(completion));
            });
        if let Err(e) = spawned {
            fail(TaskOutcome::LaunchFailed {
                error: io_error("spawn thread", &e),
            });
        }
    }

    fn start_monitor(&mut self, endpoint: EndpointId) {
        if self
            .monitor
            .as_ref()
            .is_some_and(|m| m.endpoint() == endpoint)
        {
            return;
        }
        if self.recording.is_some() {
            // 录音期间不切换监测对象，以免录音中断。
            return;
        }
        self.stop_monitor();
        let rate = self
            .view
            .endpoint(endpoint)
            .and_then(|e| e.format.map(|f| f.sample_rate()));
        let observer = (self.config.observers)(endpoint);
        let started = Monitor::start(
            endpoint,
            self.settings.route(endpoint),
            rate,
            self.scope(),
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
        self.view.monitor = Some(MonitorInfo {
            endpoint,
            error,
            preview_support,
            preview: None,
            confirm_error: None,
        });
        self.next_live = Instant::now();
        if self.monitor.is_none() {
            self.publish_live();
        }
    }

    /// 混音与原始录音都按监测会话的采集范围筛选流，所以总要先启动监测。
    fn start_recording(&mut self, endpoint: EndpointId, mix: bool, raw: bool) {
        if self.recording.is_some() || !(mix || raw) {
            return;
        }
        self.start_monitor(endpoint);
        let Some(monitor) = self.monitor.as_ref().filter(|m| m.endpoint() == endpoint) else {
            self.view.recording = Some(failed_recording(endpoint, RecordingError::NoMonitor));
            return;
        };
        let source = mix.then(|| monitor.tap_mix());
        let selection = raw.then(|| monitor.selection());
        match Recorder::start(&self.view.recordings_dir, endpoint, source, selection) {
            Ok(recorder) => {
                self.recording = Some(recorder);
                self.view.recording = Some(Recording {
                    endpoint,
                    state: RecordingState::Recording,
                });
            }
            Err(error) => {
                monitor.untap_mix();
                self.view.recording = Some(failed_recording(endpoint, error));
            }
        }
        self.next_live = Instant::now();
    }

    fn stop_recording(&mut self) {
        let Some(active) = self.recording.take() else {
            return;
        };
        if let Some(monitor) = &self.monitor {
            monitor.untap_mix();
        }
        self.view.recording = Some(Recording {
            endpoint: active.endpoint,
            state: active.finish(),
        });
        self.dirty = true;
    }

    fn sync_settings(&mut self) {
        if let Some(monitor) = &self.monitor {
            let endpoint = monitor.endpoint();
            let route = self.settings.route(endpoint);
            if route != self.view.settings.route(endpoint) {
                monitor.set_route(route);
            }
        }
        self.view.settings = Arc::new(self.settings.view());
        self.dirty = true;
    }

    fn publish_live(&mut self) {
        let mut live = Live::default();
        if let (Some(monitor), Some(info)) = (&mut self.monitor, &mut self.view.monitor) {
            let (status, error) = monitor.live(&self.view.capture.rule);
            live = status;
            let error = error.map(MonitorError::Session);
            if info.error != error {
                info.error = error;
                self.dirty = true;
            }
            self.track_streams();
        }
        if let Some(active) = &self.recording {
            let (progress, failed) = active.progress();
            live.recording = Some(progress);
            if failed {
                self.stop_recording();
            }
        }
        *self
            .shared
            .live
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Arc::new(live);
    }

    /// 流结束时移除它的勾选；正在试听的流结束或播放出错时停止试听。
    /// 会话仍保留结束的流，才能播完延迟缓冲中的尾音；流标识不会复用。
    fn track_streams(&mut self) {
        let (Some(monitor), Some(info)) = (&self.monitor, &mut self.view.monitor) else {
            return;
        };
        let capture = &mut self.view.capture;
        let selected = capture.streams.len();
        capture.streams.retain(|key| !monitor.ended(*key));
        self.dirty |= capture.streams.len() != selected;
        let Some(preview) = &mut info.preview else {
            return;
        };
        if monitor.ended(preview.stream) {
            self.previewing = None;
            info.preview = None;
            self.dirty = true;
        } else if let Some(error) = self.previewing.as_ref().and_then(|p| p.failure()) {
            self.previewing = None;
            preview.state = PreviewState::Failed(error);
            self.dirty = true;
        }
    }

    fn refresh_inventory(&mut self, now: Instant) {
        self.refresh_at = None;
        self.next_inventory = now + INVENTORY_INTERVAL;
        self.view.loading = false;
        let result = self
            .reader
            .as_mut()
            .map_err(|e| e.clone())
            .and_then(|r| r.read(&self.config.apo_dll, &self.config.helper));
        match result {
            Ok(inventory) => {
                self.view.inventory_errors = inventory.errors;
                self.view.system = inventory.system;
                self.view.endpoints = inventory.endpoints.into();
                self.trackers.retain(|id, _| {
                    self.view.endpoint(*id).is_some_and(|e| {
                        e.deployment.entry_present() && e.state == Some(EndpointState::Active)
                    })
                });
                self.meters.clear();
                self.next_health = now;
            }
            Err(e) => self.view.inventory_errors = vec![e],
        }
        self.dirty = true;
    }

    fn observe(&mut self) {
        let Ok(reader) = &self.reader else { return };
        let (now, qpc, frequency) = (Instant::now(), qpc_now(), qpc_frequency());
        for i in 0..self.view.endpoints.len() {
            let endpoint = &self.view.endpoints[i];
            if !endpoint.deployment.entry_present() || endpoint.state != Some(EndpointState::Active)
            {
                continue;
            }
            let id = endpoint.id;
            let hub = inventory::observe_hub(id);
            if let std::collections::hash_map::Entry::Vacant(slot) = self.meters.entry(id)
                && let Ok(meter) = reader.endpoints.meter(id)
            {
                slot.insert(meter);
            }
            let peak = self.meters.get(&id).and_then(|m| m.peak().ok());
            let bypassing = self
                .trackers
                .entry(id)
                .or_default()
                .observe(now, peak, hub.as_ref());
            let recent_failure = hub
                .as_ref()
                .and_then(|h| h.last_failure)
                .filter(|f| qpc.saturating_sub(f.qpc).as_duration(frequency) < FAILURE_RECENT);
            let health = health::classify(&Inputs {
                state: endpoint.state,
                deployment: &endpoint.deployment,
                effects_disabled: endpoint.chain.effects_disabled,
                pending: endpoint.health == health::Health::Pending,
                protected: self.view.system.audio_process_protected,
                hub: hub.as_ref(),
                bypassing,
                recent_failure,
            });
            if endpoint.hub != hub || endpoint.health != health {
                let endpoint = &mut Arc::make_mut(&mut self.view.endpoints)[i];
                endpoint.hub = hub;
                endpoint.health = health;
                self.dirty = true;
            }
        }
    }

    fn refresh_obs(&mut self, result: Option<ObsResult>) {
        let last_result = result.or_else(|| self.view.obs.last_result.clone());
        self.view.obs = Arc::new(obs::view(
            &self.config.obs_plugins_dir,
            &self.config.obs_plugin,
            last_result,
        ));
        self.dirty = true;
    }

    fn publish(&self) {
        let snapshot = Arc::new(self.view.clone());
        *self
            .shared
            .snapshot
            .write()
            .unwrap_or_else(PoisonError::into_inner) = snapshot;
        (self.shared.notify)();
    }
}

fn failed_recording(endpoint: EndpointId, error: RecordingError) -> Recording {
    Recording {
        endpoint,
        state: RecordingState::Stopped {
            files: Vec::new(),
            progress: Default::default(),
            error: Some(error),
        },
    }
}

fn reveal(path: &std::path::Path) {
    use std::os::windows::process::CommandExt;
    let mut command = std::process::Command::new("explorer.exe");
    if path.is_dir() {
        command.arg(path);
    } else {
        command.raw_arg(format!("/select,\"{}\"", path.display()));
    }
    let _ = command.spawn();
}

#[cfg(test)]
mod tests;
