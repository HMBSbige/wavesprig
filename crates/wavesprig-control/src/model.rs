use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
pub use wavesprig_capture::StreamCounters as Counters;
use wavesprig_core::{App, EndpointId, EndpointState, OutputLayout, StreamFormat, StreamKey};
use wavesprig_deploy::helper::{Exit, Output};
use wavesprig_deploy::ports::PortError;
use wavesprig_deploy::{Operation, ProtectionBlock, Reason, SignatureStatus};
pub use wavesprig_dsp::ChannelLevel as Level;
use wavesprig_identify::CaptureMode;
pub use wavesprig_session::CaptureScope as CaptureView;
use wavesprig_session::{
    AttributionStatus, ConfirmError, ConfirmedBy, IdentifyError, RunningApp, SessionError,
    SourceError, StreamState,
};
use wavesprig_settings::{RouteSettings, Settings, VolumeFollow};
pub use wavesprig_transport::Failure as ApoFailure;

use crate::health::Health;

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub state: Arc<ControlState>,
    pub live: Arc<Live>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CloseState {
    #[default]
    Open,
    Confirm,
    Quit,
    Restart,
}

#[derive(Clone, Debug, Default)]
pub struct ControlState {
    pub close: CloseState,
    pub endpoints: Arc<[Endpoint]>,
    pub loading: bool,
    pub inventory_errors: Vec<PortError>,
    pub system: SystemStatus,
    pub task: Option<Task>,
    pub monitor: Option<Monitor>,
    pub recording: Option<Recording>,
    pub recordings_dir: PathBuf,
    pub settings: Arc<SettingsView>,
    /// 最后处理的界面命令序号。快照允许合并，不能用收到快照的次数推断。
    pub applied_command: u64,
    pub obs: Option<Arc<ObsView>>,
    pub report: Option<Arc<Result<ReportView, PortError>>>,
    pub language: Option<String>,
    /// 勾选的流只对当前这一代流有效，不保存，流结束即移除。
    pub capture: CaptureView,
    pub update: UpdateView,
    /// 最近一次保存偏好失败的原因；改动在本次运行中仍然生效。
    pub preferences_error: Option<PortError>,
}

impl ControlState {
    pub fn endpoint(&self, id: EndpointId) -> Option<&Endpoint> {
        self.endpoints.iter().find(|e| e.id == id)
    }

    pub fn busy(&self) -> bool {
        self.task
            .as_ref()
            .is_some_and(|t| matches!(t.state, TaskState::Running { .. }))
    }

    pub fn recording_endpoint(&self) -> Option<EndpointId> {
        self.recording
            .as_ref()
            .filter(|r| r.state == RecordingState::Recording)
            .map(|r| r.endpoint)
    }

    pub fn is_recording(&self) -> bool {
        self.recording_endpoint().is_some()
    }

    /// 更新会替换并重启程序，与提权任务和录音互斥。
    pub fn can_run(&self, action: Action) -> bool {
        if self.busy() || self.update.state.installing() {
            return false;
        }
        let system = &self.system;
        match action {
            Action::ProtectAudio => {
                system.audio_process_protected == Some(false)
                    && self.inventory_errors.is_empty()
                    && system.protection_blocks.is_empty()
            }
            Action::UnprotectAudio => system.audio_process_protected == Some(true),
            Action::UpdateComponent => {
                system.component.needs_update()
                    && system.audio_process_protected.is_some()
                    && system.install_refused.is_empty()
            }
            _ => true,
        }
    }

    pub fn can_record(&self, id: EndpointId) -> bool {
        !self.is_recording()
            && !self.update.state.installing()
            && !self
                .monitor
                .as_ref()
                .is_some_and(|m| m.endpoint == id && m.stopped())
    }

    pub fn can_install_update(&self) -> bool {
        !self.busy()
            && !self.is_recording()
            && !self.update.state.installing()
            && self.update.state.release().is_some()
    }

    pub fn ready_to_restart(&self) -> bool {
        self.close == CloseState::Open
            && self.update.state == UpdateState::Installed
            && !self.settings.dirty
            && !self.is_recording()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SystemStatus {
    /// 音频保护开启时，音频引擎只加载微软签名链的 DLL。
    pub audio_process_protected: Option<bool>,
    pub protection_blocks: Vec<ProtectionBlock>,
    /// 签名未知时按未签名评估。
    pub apo_signature: Option<SignatureStatus>,
    pub registered: Vec<String>,
    pub component: ComponentStatus,
    pub install_refused: Vec<Reason>,
    /// 未完成事务的操作；下一次部署操作会先回滚它。
    pub pending: Option<Operation>,
}

/// 按处理优先级升序排列，多个注册路径取最高优先级。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ComponentStatus {
    #[default]
    Unregistered,
    Current,
    Unknown,
    Outdated,
    Missing,
}

impl ComponentStatus {
    pub fn needs_update(self) -> bool {
        matches!(self, Self::Outdated | Self::Missing)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub id: EndpointId,
    pub name: String,
    pub device: String,
    /// 系统未列出时为 `None`。
    pub state: Option<EndpointState>,
    pub is_default: bool,
    pub format: Option<StreamFormat>,
    pub chain: EffectChain,
    pub deployment: Deployment,
    pub health: Health,
    pub hub: Option<HubView>,
}

/// 系统只要发现 SFX、MFX 或 EFX 就会忽略 LFX/GFX，界面只展示实际生效的链。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EffectChain {
    pub store_present: bool,
    pub effects_disabled: bool,
    pub stream: Vec<Effect>,
    pub mode: Vec<Effect>,
    pub endpoint: Vec<Effect>,
    pub lfx: Option<Effect>,
    pub gfx: Option<Effect>,
}

impl EffectChain {
    pub fn modern(&self) -> bool {
        !(self.stream.is_empty() && self.mode.is_empty() && self.endpoint.is_empty())
    }

    pub fn pre_mix(&self) -> &[Effect] {
        if self.modern() {
            &self.stream
        } else {
            self.lfx.as_slice()
        }
    }

    pub fn post_mix(&self) -> impl Iterator<Item = &Effect> {
        let chains: [&[Effect]; 2] = if self.modern() {
            [&self.mode, &self.endpoint]
        } else {
            [self.gfx.as_slice(), &[]]
        };
        chains.into_iter().flatten()
    }

    pub fn our_position(&self) -> Option<usize> {
        self.pre_mix().iter().position(Effect::is_ours)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Effect {
    pub clsid: String,
    pub name: Option<String>,
    pub role: EffectRole,
}

impl Effect {
    pub fn display_name(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.clsid)
    }

    pub fn is_ours(&self) -> bool {
        self.role != EffectRole::Foreign
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EffectRole {
    Foreign,
    Tap,
    Host { hosted: Box<Effect> },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Deployment {
    Ready,
    Unsupported {
        reasons: Vec<Reason>,
    },
    Enabled,
    /// 有部署记录，但效果链里已没有 WaveSprig（多为驱动更新）。
    Overridden,
    Modified {
        changes: usize,
    },
    /// 效果链中有 WaveSprig 条目，但没有部署记录。
    Unrecorded,
    Unknown {
        error: PortError,
    },
}

impl Deployment {
    pub fn entry_present(&self) -> bool {
        matches!(
            self,
            Self::Enabled | Self::Modified { .. } | Self::Unrecorded
        )
    }

    pub(crate) fn deployed(&self) -> bool {
        self.entry_present() || matches!(self, Self::Overridden)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HubView {
    pub host_pid: Option<u32>,
    pub streams: usize,
    /// 其中最近有数据到达的流（见 [`wavesprig_capture::receiving`]）。播放器暂停后可能保持流打开。
    pub receiving: usize,
    pub streams_opened: u64,
    pub streams_rejected: u64,
    pub failures: u64,
    pub last_failure: Option<ApoFailure>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(tag = "action", content = "endpoint", rename_all = "snake_case")]
pub enum Action {
    Enable(EndpointId),
    Repair(EndpointId),
    Disable(EndpointId),
    Recover,
    RestartAudio,
    Uninstall,
    FinishUninstall,
    UpdateComponent,
    ProtectAudio,
    UnprotectAudio,
}

impl Action {
    pub fn endpoint(self) -> Option<EndpointId> {
        match self {
            Self::Enable(id) | Self::Repair(id) | Self::Disable(id) => Some(id),
            _ => None,
        }
    }

    /// 执行前须在界面中说明影响并二次确认。
    pub fn needs_confirmation(self) -> bool {
        matches!(
            self,
            Self::RestartAudio | Self::Uninstall | Self::FinishUninstall | Self::UnprotectAudio
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Task {
    #[serde(flatten)]
    pub action: Action,
    pub state: TaskState,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum TaskState {
    Running {
        step: TaskStep,
    },
    /// 用户在 UAC 提示中取消，不算错误。
    Cancelled,
    Finished(TaskOutcome),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStep {
    Preparing,
    WaitingForApproval,
    RestartingAudio,
    FinishingUninstall,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TaskOutcome {
    Report(Box<Output>),
    Exited {
        exit: Exit,
        read_error: Option<PortError>,
    },
    Crashed {
        code: u32,
    },
    LaunchFailed {
        error: PortError,
    },
    NoUserSid {
        error: PortError,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Monitor {
    pub endpoint: EndpointId,
    pub error: Option<MonitorError>,
    pub preview_support: PreviewSupport,
    pub preview: Option<Preview>,
    pub confirm_error: Option<ConfirmError>,
}

impl Monitor {
    pub fn playing(&self, key: StreamKey) -> bool {
        self.preview
            .as_ref()
            .is_some_and(|p| p.stream == key && p.state == PreviewState::Playing)
    }

    pub(crate) fn stopped(&self) -> bool {
        matches!(
            self.error,
            Some(MonitorError::Session(SessionError::Stopped(_)))
        )
    }
}

/// 只允许 RAW 播放，避免试听信号再次进入分流点。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum PreviewSupport {
    #[default]
    Unchecked,
    Supported,
    Unsupported,
    /// 无法检查；下次开始监测时重试。
    Failed(PortError),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preview {
    pub stream: StreamKey,
    pub state: PreviewState,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreviewState {
    Playing,
    Failed(PortError),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MonitorError {
    Start(PortError),
    Session(SessionError),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recording {
    pub endpoint: EndpointId,
    pub state: RecordingState,
}

impl Recording {
    pub fn error(&self) -> Option<&RecordingError> {
        match &self.state {
            RecordingState::Stopped { error, .. } => error.as_ref(),
            RecordingState::Recording => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordingState {
    Recording,
    /// 已停止并收尾；`error` 非空表示因错误提前停止，已写入的部分仍可用。
    Stopped {
        files: Vec<PathBuf>,
        progress: RecordingProgress,
        error: Option<RecordingError>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordingError {
    NoMonitor,
    Session(SessionError),
    DiskFull { path: PathBuf },
    Failed(PortError),
}

/// 与监测及录音状态一起发布的实时数据；内容变化时通知界面。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Live {
    pub link: LinkState,
    /// 打开的流，按显示顺序：先出现的在前，长时间没有数据的排在最后，不随电平变化。
    pub streams: Vec<StreamRow>,
    pub apps: Vec<RunningApp>,
    /// 当前范围需要识别、来源未定而未录入的出过声的流数。
    pub undecided: usize,
    pub identify_errors: Vec<IdentifyError>,
    pub layout: OutputLayout,
    pub levels: Vec<Level>,
    pub totals: Counters,
    pub recording: Option<RecordingProgress>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum LinkState {
    #[default]
    Stopped,
    Starting,
    WaitingForHub {
        reason: SourceError,
    },
    Idle,
    /// 有声音在播放，但没有一条在采集范围内（或来源尚未判定）。
    OutOfScope,
    Receiving,
    Failed {
        reason: SourceError,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct StreamRow {
    pub key: StreamKey,
    pub format: StreamFormat,
    /// 最近约 1 秒内有数据到达。
    pub receiving: bool,
    pub dormant: bool,
    pub level: f32,
    pub source: Source,
    pub candidates: Vec<App>,
    pub capture: StreamCapture,
    /// 录入的流的接收统计；未录入的流不经过引擎，没有统计。
    pub stats: Option<StreamStats>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Confirmed { app: App, by: ConfirmedBy },
    Guessed(App),
    Unknown,
}

impl Source {
    pub fn status(&self) -> AttributionStatus<'_> {
        match self {
            Self::Confirmed { app, by } => AttributionStatus::Confirmed { app, by: *by },
            Self::Guessed(app) => AttributionStatus::Guessed(app),
            Self::Unknown => AttributionStatus::Unknown,
        }
    }

    pub fn user_confirmed(&self) -> Option<&App> {
        match self {
            Self::Confirmed {
                app,
                by: ConfirmedBy::User,
            } => Some(app),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamCapture {
    Recorded,
    OutOfScope,
    /// 当前范围需要它的来源，但来源未定，未录入。
    Undecided,
    /// 当前范围需要它的来源，而它打开以来还没出过声，无从识别，未录入。不计入来源未定。
    Silent,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StreamStats {
    pub state: StreamState,
    pub drift_ppm: f64,
    /// 已缓冲的数据（秒）。
    pub buffered: f64,
    pub counters: Counters,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecordingProgress {
    pub duration: Duration,
    pub bytes: u64,
    pub gaps: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SettingsView {
    /// 重新载入或写入磁盘时更新；连续编辑不使保存请求失效。
    pub disk_revision: u64,
    pub path: PathBuf,
    pub current: Settings,
    pub dirty: bool,
    pub problem: Option<SettingsProblem>,
    pub changed_on_disk: bool,
}

impl SettingsView {
    pub fn route(&self, endpoint: EndpointId) -> RouteSettings {
        self.current.route(endpoint)
    }

    pub fn can_save(&self) -> bool {
        self.dirty
            && !self
                .problem
                .as_ref()
                .is_some_and(SettingsProblem::requires_reset)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum SettingsProblem {
    Corrupt(String),
    Unreadable(String),
    SaveFailed(String),
}

impl SettingsProblem {
    pub fn requires_reset(&self) -> bool {
        matches!(self, Self::Corrupt(_) | Self::Unreadable(_))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObsAction {
    Refresh,
    Install,
    Remove,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ObsView {
    pub installs: Vec<ObsInstall>,
    pub detection_errors: Vec<PortError>,
    pub plugin_dir: PathBuf,
    pub plugin: PluginState,
    pub last_result: Option<Arc<ObsResult>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ObsResult {
    Installed { path: PathBuf },
    Updated { path: PathBuf },
    AlreadyCurrent,
    Removed,
    NotInstalled,
    Failed(ObsError),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ObsError {
    InUse { path: PathBuf },
    Write { path: PathBuf, error: PortError },
}

impl ObsResult {
    pub fn succeeded(&self) -> bool {
        !matches!(self, Self::Failed(_))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObsInstall {
    pub source: ObsSource,
    pub path: PathBuf,
    pub version: Option<[u16; 4]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ObsSource {
    Installer,
    Steam,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginState {
    #[default]
    NotInstalled,
    Outdated,
    Current,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReportView {
    pub text_path: PathBuf,
    pub json_path: PathBuf,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UpdateView {
    pub auto_check: bool,
    pub state: UpdateState,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum UpdateState {
    /// 尚无结果：还没检查过，或自动检查失败（不提示）。
    #[default]
    Unknown,
    /// `known` 是此前已发现的新版本，检查期间仍可安装。
    Checking {
        manual: bool,
        known: Option<Release>,
    },
    CheckFailed {
        error: PortError,
        known: Option<Release>,
    },
    UpToDate,
    Available(Release),
    Downloading {
        release: Release,
        received: u64,
    },
    /// 解压并替换；开始替换后不能取消。
    Installing(Release),
    InstallFailed {
        release: Release,
        error: UpdateError,
    },
    /// 已换成新版，等待本进程退出后启动。
    Installed,
}

impl UpdateState {
    pub fn release(&self) -> Option<&Release> {
        match self {
            Self::Checking { known, .. } | Self::CheckFailed { known, .. } => known.as_ref(),
            Self::Available(release)
            | Self::Downloading { release, .. }
            | Self::Installing(release)
            | Self::InstallFailed { release, .. } => Some(release),
            Self::Unknown | Self::UpToDate | Self::Installed => None,
        }
    }

    /// 从开始下载到退出重启。
    pub fn installing(&self) -> bool {
        matches!(
            self,
            Self::Downloading { .. } | Self::Installing(_) | Self::Installed
        )
    }

    pub fn can_check(&self) -> bool {
        !self.installing()
            && !matches!(self, Self::Checking { manual: true, .. })
            && self.recovery_error().is_none()
    }

    /// 不能让下一次检查或退出时的快照合并覆盖旧程序的位置。
    pub fn recovery_error(&self) -> Option<&UpdateError> {
        match self {
            Self::InstallFailed {
                error: error @ UpdateError::NotRestored { .. },
                ..
            } => Some(error),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateError {
    /// 程序所在目录不可写；不为更新提权，由用户自行下载。
    NotWritable {
        dir: PathBuf,
    },
    Download(PortError),
    Failed(PortError),
    /// 替换失败，旧程序也没能改回原名，仍在 `backup`。
    NotRestored {
        backup: PathBuf,
        error: PortError,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    pub size: u64,
    pub sha256: [u8; 32],
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub [u32; 3]);

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [major, minor, patch] = self.0;
        write!(f, "{major}.{minor}.{patch}")
    }
}

/// 连续编辑可能早于上一次快照回传，只向控制器提交本次改变的参数。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RouteEdit {
    Layout(OutputLayout),
    Center(f32),
    Surround(f32),
    Lfe(Option<f32>),
    Output(f32),
    Limiter(bool),
    Ceiling(f32),
    Latency(u32),
    Follow(VolumeFollow),
    Reset,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    RequestClose,
    AnswerClose(bool),
    RestartAfterUpdate,
    Refresh,
    Run(Action),
    DismissTask,
    StartMonitor(EndpointId),
    StopMonitor,
    StartRecording {
        endpoint: EndpointId,
        mix: bool,
        raw: bool,
    },
    StopRecording,
    SetRecordingsDir(PathBuf),
    EditRoute {
        endpoint: EndpointId,
        edit: RouteEdit,
    },
    SaveSettings(u64),
    RevertSettings,
    /// 备份损坏的设置文件后以默认值重建。
    ResetSettings(u64),
    Obs(ObsAction),
    ExportDiagnostics,
    SetLanguage(Option<String>),
    SetCaptureMode(CaptureMode),
    SelectApp {
        app: App,
        selected: bool,
    },
    SetAcceptGuesses(bool),
    SelectStream {
        stream: StreamKey,
        selected: bool,
    },
    ConfirmSource {
        stream: StreamKey,
        app: Option<App>,
    },
    TogglePreview(StreamKey),
    SetAutoUpdateCheck(bool),
    CheckForUpdates,
    InstallUpdate,
    CancelUpdate,
}
