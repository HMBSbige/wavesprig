use std::fmt;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use wavesprig_capture::{EngineStatus, HubDiagnostics, HubState, SourceError};
use wavesprig_core::{EndpointId, Qpc};
use wavesprig_settings::RouteSettings;
use wavesprig_shm::qpc_now;
use wavesprig_win::VolumeLevel;

use crate::scope::ScopeStatus;
use crate::{Shared, lock};

const STALL: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, PartialEq)]
pub struct SessionStatus {
    pub endpoint: Option<EndpointId>,
    pub route: RouteSettings,
    /// 加载失败时沿用上次成功的设置。
    pub settings_error: Option<String>,
    /// 是否为端点登记了共享段读者；无法判断时为 `None`。
    pub deployed: Option<bool>,
    pub engine: Option<EngineStatus>,
    pub hub: Option<HubDiagnostics>,
    pub volume: VolumeStatus,
    pub scope: ScopeStatus,
    pub capture: CaptureHealth,
    pub control_error: Option<String>,
    /// 控制或采集线程尚未反映请求。停止或卡住时不再等待。
    pub pending: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VolumeStatus {
    pub level: Option<VolumeLevel>,
    pub gain: f32,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CaptureHealth {
    pub state: CaptureState,
    /// 运行中但超过 1 秒没有唤醒，通常是 sink 阻塞。
    pub stalled: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum CaptureState {
    #[default]
    Starting,
    Running,
    Stopped(StopReason),
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum StopReason {
    #[error("stopped")]
    Requested,
    #[error("output failed: {0}")]
    Sink(String),
    #[error("output panicked: {0}")]
    SinkPanicked(String),
    #[error("capture thread panicked: {0}")]
    CapturePanicked(String),
    #[error("control thread panicked: {0}")]
    ControlPanicked(String),
    #[error("timer failed: {0}")]
    Timer(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    Starting,
    NoEndpoint,
    NotEnabled,
    Waiting,
    /// 有流在接收数据（含静音块），但没有一条在采集范围内（或来源尚未判定）。
    OutOfScope,
    Receiving,
    Error(SessionError),
    Stopped,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SessionError {
    #[error("{0}")]
    Stopped(StopReason),
    #[error("capture thread is not responding")]
    Stalled,
    #[error("hub failed: {0}")]
    Hub(SourceError),
}

impl fmt::Display for Phase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Starting => f.write_str("starting"),
            Self::NoEndpoint => f.write_str("no default playback device"),
            Self::NotEnabled => f.write_str("not enabled for this device"),
            Self::Waiting => f.write_str("waiting for playback"),
            Self::OutOfScope => f.write_str("nothing playing is in the capture scope"),
            Self::Receiving => f.write_str("receiving"),
            Self::Error(e) => write!(f, "error: {e}"),
            Self::Stopped => f.write_str("stopped"),
        }
    }
}

impl SessionStatus {
    pub fn phase(&self) -> Phase {
        match &self.capture.state {
            CaptureState::Starting => return Phase::Starting,
            CaptureState::Stopped(StopReason::Requested) => return Phase::Stopped,
            CaptureState::Stopped(reason) => {
                return Phase::Error(SessionError::Stopped(reason.clone()));
            }
            CaptureState::Running if self.capture.stalled => {
                return Phase::Error(SessionError::Stalled);
            }
            CaptureState::Running => {}
        }
        let Some(engine) = &self.engine else {
            return Phase::Starting;
        };
        match &engine.hub {
            HubState::Receiving => Phase::Receiving,
            HubState::Idle if engine.unselected_receiving > 0 => Phase::OutOfScope,
            HubState::Failed { reason, .. } => Phase::Error(SessionError::Hub(reason.clone())),
            HubState::WaitingForHub { .. } if self.endpoint.is_none() => Phase::NoEndpoint,
            HubState::WaitingForHub {
                reason: SourceError::Missing,
                ..
            } if self.deployed == Some(false) => Phase::NotEnabled,
            HubState::Idle | HubState::WaitingForHub { .. } => Phase::Waiting,
        }
    }
}

pub(crate) fn assemble(shared: &Shared) -> SessionStatus {
    let capture = Arc::clone(&lock(&shared.capture));
    let control = lock(&shared.control).clone();
    let mut health = CaptureHealth::default();
    let last = shared.heartbeat.load(Ordering::Relaxed);
    if let Some(reason) = &capture.stopped {
        health.state = CaptureState::Stopped(reason.clone());
    } else if last != 0 {
        // 首块也可能阻塞输出，早于第一份采集报告。
        health.state = CaptureState::Running;
        health.stalled = qpc_now()
            .saturating_sub(Qpc::from_ticks(last))
            .as_duration(shared.frequency)
            > STALL;
    }
    let pending = capture.stopped.is_none()
        && !health.stalled
        && (control.settings_request != shared.settings_requested.load(Ordering::Relaxed)
            || capture.route_revision == 0
            || capture.route_revision != control.route_revision
            || capture.scope < shared.scope_requested.load(Ordering::Relaxed));
    SessionStatus {
        // 引擎附着前沿用控制线程的选择。
        endpoint: if capture.route_revision == 0 {
            control.endpoint
        } else {
            capture.endpoint
        },
        route: control.route,
        settings_error: control.settings_error,
        deployed: control.deployed,
        engine: capture.engine.clone(),
        hub: capture.hub,
        volume: control.volume,
        scope: shared.scope.status(),
        capture: health,
        control_error: control.error,
        pending,
    }
}
