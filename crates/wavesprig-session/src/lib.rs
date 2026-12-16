//! 控制线程在 MTA 中跟随端点、音量与设置，应用规则还订阅端点共享的观察线程。
//! 采集线程只收邮箱中的最新目标并驱动引擎与 sink，不调用 COM、不读写文件。

mod capture;
mod control;
mod os;
mod scope;
mod status;
mod watch;

use std::panic::{self, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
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
    AudioBlock, EngineStatus, FailureCode, HubState, Selection, SourceError, StreamState,
    StreamStatus, receiving,
};
use wavesprig_capture::{MixConfig, MixGains, SharedGain};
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
    /// `settings.json`，变化后热加载；读取失败时沿用上次成功的设置并在状态中报告。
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

// 未配置的前置声道折叠系数沿用引擎默认值。
fn mix_config(route: &RouteSettings) -> MixConfig {
    MixConfig {
        layout: route.output_layout,
        gains: MixGains {
            center: db_to_gain(route.center_gain_db),
            surround: db_to_gain(route.surround_gain_db),
            lfe: route.lfe_gain_db.map_or(0.0, db_to_gain),
            ..MixGains::default()
        },
        output_gain: db_to_gain(route.output_gain_db),
        limiter: route.limiter.enabled,
        ceiling: db_to_gain(route.limiter.ceiling_db),
        latency: Duration::from_millis(route.latency_ms.into()),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Target {
    endpoint: Option<EndpointId>,
    mix: MixConfig,
}

/// 多次投递只保留最新值，取件方不能等待写入。
struct Mailbox<T> {
    slot: Mutex<Option<T>>,
    ready: AtomicBool,
}

impl<T> Default for Mailbox<T> {
    fn default() -> Self {
        Self {
            slot: Mutex::new(None),
            ready: AtomicBool::new(false),
        }
    }
}

impl<T> Mailbox<T> {
    fn post(&self, value: T) {
        *lock(&self.slot) = Some(value);
        self.ready.store(true, Ordering::Release);
    }

    fn take(&self) -> Option<T> {
        if !self.ready.swap(false, Ordering::Acquire) {
            return None;
        }
        match self.slot.try_lock() {
            Ok(mut slot) => slot.take(),
            Err(_) => {
                self.ready.store(true, Ordering::Release);
                None
            }
        }
    }
}

struct Shared {
    sample_rate: u32,
    frequency: QpcFrequency,
    stopping: AtomicBool,
    stop: os::Event,
    // 控制线程写入，采集线程每次唤醒时同步到引擎。
    gain: SharedGain,
    target: Mailbox<Target>,
    scope: Arc<Scope>,
    /// 最近一次 [`Session::set_scope`] 的代次，启动时为 0。
    requested: AtomicU64,
    /// 采集线程最近一次唤醒的 QPC，用于判断是否卡住。
    heartbeat: AtomicU64,
    capture: Mutex<Arc<CaptureReport>>,
    control: Mutex<ControlReport>,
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
    threads: [Option<JoinHandle<()>>; 2],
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
        let timer = os::Timer::new().map_err(|e| StartError::Os(port_error("create timer", e)))?;
        let route = match &config.settings {
            SettingsSource::Fixed(route) => *route,
            SettingsSource::File(_) => RouteSettings::default(),
        };
        let shared = Arc::new(Shared {
            sample_rate: config.sample_rate,
            frequency: qpc_frequency(),
            stopping: AtomicBool::new(false),
            stop: os::Event::new().map_err(|e| StartError::Os(port_error("create event", e)))?,
            gain: SharedGain::default(),
            target: Mailbox::default(),
            scope: Scope::new(&config.scope),
            requested: AtomicU64::new(0),
            heartbeat: AtomicU64::new(0),
            capture: Mutex::new(Arc::new(CaptureReport::new())),
            control: Mutex::new(ControlReport::new(route)),
        });
        let (control_tx, control_rx) = mpsc::channel();
        let mut session = Self {
            shared: Arc::clone(&shared),
            control_tx: control_tx.clone(),
            threads: [None, None],
        };
        // 失败时 session 的 Drop 会停止已启动的线程。
        let spawn_error = |e| StartError::Os(io_error("spawn thread", &e));
        session.threads[0] = Some(
            thread::Builder::new()
                .name("wavesprig-session-control".into())
                .spawn({
                    let shared = Arc::clone(&shared);
                    let tx = control_tx.clone();
                    move || control::run(&shared, registry, config, &control_rx, tx)
                })
                .map_err(spawn_error)?,
        );
        session.threads[1] = Some(
            thread::Builder::new()
                .name("wavesprig-session-capture".into())
                .spawn(move || {
                    capture::run(&shared, timer, sink);
                    let _ = control_tx.send(Message::Stop);
                })
                .map_err(spawn_error)?,
        );
        Ok(session)
    }

    /// 采用固定设置，同时停止文件热加载。
    pub fn set_route(&self, route: RouteSettings) {
        let _ = self.control_tx.send(Message::Route(route));
    }

    /// 更换范围不打断时间线，移出的流立即淡出。
    pub fn set_scope(&self, scope: CaptureScope) {
        let generation = self.shared.requested.fetch_add(1, Ordering::Relaxed) + 1;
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

    fn shutdown(&mut self) {
        self.shared.stopping.store(true, Ordering::Release);
        self.shared.stop.set();
        let _ = self.control_tx.send(Message::Stop);
        let current = thread::current().id();
        for handle in self.threads.iter_mut().filter_map(Option::take) {
            // sink 内释放会话时，采集线程从 sink 返回后自行退出。
            if handle.thread().id() != current {
                let _ = handle.join();
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = panic::catch_unwind(AssertUnwindSafe(|| self.shutdown()));
    }
}

#[cfg(test)]
mod testing;
#[cfg(test)]
mod tests;
