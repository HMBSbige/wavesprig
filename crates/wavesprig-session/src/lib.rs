//! 控制线程在 MTA 中跟随端点、音量与设置，应用规则还订阅端点共享的观察线程。
//! 采集线程只收邮箱中的最新目标并驱动引擎与 sink，不调用 COM、不读写文件。

mod capture;
mod control;
mod os;
mod scope;
mod status;
mod watch;

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use wavesprig_core::{EndpointId, QpcFrequency};
use wavesprig_deploy::ports::PortError;
use wavesprig_dsp::db_to_gain;
use wavesprig_settings::RouteSettings;
use wavesprig_shm::qpc_frequency;
use wavesprig_win::{io_error, port_error};

pub use capture::endpoint_hub;
pub use scope::{CaptureScope, ScopeStatus};
pub use status::{
    CaptureHealth, CaptureState, Phase, SessionError, SessionStatus, StopReason, VolumeStatus,
};
pub use watch::{ConfirmError, IdentifyError, Observation, ObservedStream, Observer, RunningApp};
pub use wavesprig_capture::{
    AudioBlock, EngineStatus, FailureCode, HubState, Selection, SourceError, StreamCounters,
    StreamState, StreamStatus,
};
use wavesprig_capture::{MixConfig, MixGains};
pub use wavesprig_identify::{Attribution, Candidates, ConfirmedBy, Status as AttributionStatus};

use capture::CaptureReport;
use control::{ControlReport, Message};
use scope::Scope;
use watch::Registry;

pub const SAMPLE_RATES: std::ops::RangeInclusive<u32> = 8_000..=384_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EndpointChoice {
    Fixed(EndpointId),
    /// 跟随控制台角色的默认播放端点，切换时重新附着。
    Default,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SettingsSource {
    Fixed(RouteSettings),
    /// `settings.json`，变化后热加载；首次读取失败用默认值，监听中失败保留最近有效值。
    /// 两种失败都会报告错误，文件恢复后继续加载。
    File(PathBuf),
}

#[derive(Clone, Debug, PartialEq)]
pub struct SessionConfig {
    pub endpoint: EndpointChoice,
    pub sample_rate: u32,
    pub settings: SettingsSource,
    pub scope: CaptureScope,
}

pub type SinkError = Box<dyn std::error::Error + Send + Sync>;

#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error("unsupported output sample rate {0} Hz")]
    SampleRate(u32),
    #[error("{0}")]
    Os(PortError),
}

fn mix_config(route: &RouteSettings) -> MixConfig {
    MixConfig {
        layout: route.output_layout,
        gains: MixGains {
            center: db_to_gain(route.center_gain_db),
            surround: db_to_gain(route.surround_gain_db),
            lfe: route.lfe_gain_db.map_or(0.0, db_to_gain),
        },
        output_gain: db_to_gain(route.output_gain_db),
        limiter: route.limiter.enabled,
        ceiling: db_to_gain(route.limiter.ceiling_db),
        latency: Duration::from_millis(route.latency_ms.into()),
    }
}

struct Shared {
    sample_rate: u32,
    frequency: QpcFrequency,
    stop_reason: OnceLock<StopReason>,
    stop: os::Event,
    scope: Arc<Scope>,
    /// 最近一次 [`Session::set_scope`] 的代次，启动时为 0。
    scope_requested: AtomicU64,
    /// 最近一次 [`Session::set_settings`] 的代次，由控制线程确认。
    settings_requested: AtomicU64,
    /// 采集线程最近一次唤醒的 QPC，用于判断是否卡住。
    heartbeat: AtomicU64,
    capture: Mutex<Arc<CaptureReport>>,
    control: Mutex<ControlReport>,
}

impl Shared {
    fn stop_capture(&self, reason: StopReason) {
        let _ = self.stop_reason.set(reason);
        self.stop.set();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "non-string panic".to_owned())
}

/// 释放时停止并等待工作线程，sink 内释放时跳过自身。
pub struct Session {
    shared: Arc<Shared>,
    control_tx: Sender<Message>,
    threads: Vec<JoinHandle<()>>,
}

impl Session {
    /// `sink` 在采集线程上按序接收输出块。返回错误或 panic 会停止会话。
    pub fn start<F>(config: SessionConfig, sink: F) -> Result<Self, StartError>
    where
        F: FnMut(&AudioBlock<'_>) -> Result<(), SinkError> + Send + 'static,
    {
        Self::start_in(Registry::system(), config, sink)
    }

    fn start_in<F>(
        registry: Arc<Registry>,
        config: SessionConfig,
        sink: F,
    ) -> Result<Self, StartError>
    where
        F: FnMut(&AudioBlock<'_>) -> Result<(), SinkError> + Send + 'static,
    {
        if !SAMPLE_RATES.contains(&config.sample_rate) {
            return Err(StartError::SampleRate(config.sample_rate));
        }
        let timer = os::Timer::new().map_err(|e| StartError::Os(port_error("create timer", &e)))?;
        let route = match &config.settings {
            SettingsSource::Fixed(route) => *route,
            SettingsSource::File(_) => RouteSettings::default(),
        };
        let shared = Arc::new(Shared {
            sample_rate: config.sample_rate,
            frequency: qpc_frequency(),
            stop_reason: OnceLock::new(),
            stop: os::Event::new().map_err(|e| StartError::Os(port_error("create event", &e)))?,
            scope: Scope::new(&config.scope),
            scope_requested: AtomicU64::new(0),
            settings_requested: AtomicU64::new(0),
            heartbeat: AtomicU64::new(0),
            capture: Mutex::default(),
            control: Mutex::new(ControlReport::new(route)),
        });
        let (control_tx, control_rx) = mpsc::channel();
        let mut session = Self {
            shared: Arc::clone(&shared),
            control_tx: control_tx.clone(),
            threads: Vec::new(),
        };
        // 失败时 session 的 Drop 会停止已启动的线程。
        let spawn_error = |e| StartError::Os(io_error("spawn thread", &e));
        session.threads.push(
            thread::Builder::new()
                .name("wavesprig-session-control".into())
                .spawn({
                    let shared = Arc::clone(&shared);
                    let tx = control_tx.clone();
                    move || control::run(&shared, registry, config, &control_rx, tx)
                })
                .map_err(spawn_error)?,
        );
        session.threads.push(
            thread::Builder::new()
                .name("wavesprig-session-capture".into())
                .spawn(move || {
                    capture::run(&shared, &timer, sink);
                    let _ = control_tx.send(Message::Stop);
                })
                .map_err(spawn_error)?,
        );
        Ok(session)
    }

    /// 原地切换固定设置或文件热加载，不重建会话。
    /// 重复指定同一文件会保留监听及最近有效值。
    pub fn set_settings(&self, settings: SettingsSource) {
        let generation = self
            .shared
            .settings_requested
            .fetch_add(1, Ordering::Relaxed)
            + 1;
        let _ = self
            .control_tx
            .send(Message::Settings(settings, generation));
    }

    /// 更换范围不打断时间线，移出的流立即淡出。
    pub fn set_scope(&self, scope: CaptureScope) {
        let generation = self.shared.scope_requested.fetch_add(1, Ordering::Relaxed) + 1;
        let _ = self.control_tx.send(Message::Scope(scope, generation));
    }

    /// 原始录音与混音共用选择，指定与排除模式未判定时返回空集。
    pub fn selection(&self) -> Selection {
        let endpoint = lock(&self.shared.control).endpoint;
        self.shared.scope.selection(endpoint)
    }

    pub fn status(&self) -> SessionStatus {
        status::assemble(&self.shared)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.shared.stop_capture(StopReason::Requested);
        let _ = self.control_tx.send(Message::Stop);
        let current = thread::current().id();
        for handle in self.threads.drain(..) {
            // sink 内释放会话时，采集线程从 sink 返回后自行退出。
            if handle.thread().id() != current {
                let _ = handle.join();
            }
        }
    }
}

#[cfg(test)]
mod testing;
#[cfg(test)]
mod tests;
