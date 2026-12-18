use std::panic::{self, AssertUnwindSafe};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use wavesprig_capture::{
    AudioBlock, Engine, EngineConfig, EngineStatus, HubDiagnostics, HubSource, SourceError,
};
use wavesprig_core::{EndpointId, ProcessIdentity, Qpc, QpcFrequency};
use wavesprig_shm::{HubName, SharedHubView, is_process_alive, qpc_now};
use wavesprig_transport::SharedMemory;
use wavesprig_win::port_error;

use crate::os::{Mmcss, Timer};
use crate::scope::Posted;
use crate::status::{CaptureHealth, CaptureState, StopReason};
use crate::{Shared, SinkError, Target, lock, panic_message};

type OpenHub = Box<dyn FnMut() -> Result<Arc<dyn SharedMemory>, SourceError> + Send>;
type HostAlive = fn(ProcessIdentity) -> bool;
pub(crate) type EndpointHub = HubSource<OpenHub, HostAlive>;
type HubEngine = Engine<EndpointHub>;

// 每个输出块周期唤醒两次，限制交付抖动。
const PERIOD: Duration = Duration::from_millis(5);
const PUBLISH_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Clone, Debug)]
pub(crate) struct CaptureReport {
    pub health: CaptureHealth,
    pub endpoint: Option<EndpointId>,
    /// 已采用的采集范围的代次。
    pub scope: u64,
    pub engine: Option<EngineStatus>,
    pub hub: Option<HubDiagnostics>,
}

impl CaptureReport {
    pub(crate) fn new() -> Self {
        Self {
            health: CaptureHealth {
                state: CaptureState::Starting,
                mmcss_error: None,
                stalled: false,
            },
            endpoint: None,
            scope: 0,
            engine: None,
            hub: None,
        }
    }
}

pub(crate) fn run(
    shared: &Shared,
    timer: &Timer,
    mut sink: impl FnMut(&AudioBlock<'_>) -> Result<(), SinkError>,
) {
    let mut report = (**lock(&shared.capture)).clone();
    let reason = panic::catch_unwind(AssertUnwindSafe(|| {
        run_loop(shared, timer, &mut report, &mut sink)
    }))
    .unwrap_or_else(|payload| StopReason::Panicked(panic_message(&*payload)));
    // sink 的析构也可能 panic，同样捕获。
    let _ = panic::catch_unwind(AssertUnwindSafe(move || drop(sink)));
    report.health.state = CaptureState::Stopped(reason);
    *lock(&shared.capture) = Arc::new(report);
}

fn run_loop(
    shared: &Shared,
    timer: &Timer,
    report: &mut CaptureReport,
    sink: &mut dyn FnMut(&AudioBlock<'_>) -> Result<(), SinkError>,
) -> StopReason {
    let mmcss = Mmcss::join();
    report.health.mmcss_error = mmcss
        .as_ref()
        .err()
        .map(|e| port_error("join the MMCSS task", e).to_string());
    let publish_interval =
        Qpc::from_nanos(PUBLISH_INTERVAL.as_nanos() as u64, shared.frequency).ticks();
    let mut engine: Option<HubEngine> = None;
    let mut posted = Posted::NOTHING;
    let mut next_publish = 0;
    report.health.state = CaptureState::Running;
    loop {
        match timer.wait(PERIOD, &shared.stop) {
            Ok(false) => {}
            Ok(true) => return StopReason::Requested,
            Err(e) => return StopReason::Timer(port_error("wait for the timer", &e).to_string()),
        }
        let now = qpc_now();
        shared.heartbeat.store(now.ticks(), Ordering::Relaxed);

        // 范围或目标生效后立即发布，以便调用方确认代次。
        if let Some((generation, next)) = shared.scope.mailbox.take() {
            posted = next;
            report.scope = generation;
            next_publish = 0;
            if let Some(engine) = &mut engine {
                engine.set_selection(posted.selection(report.endpoint));
            }
        }
        if let Some(target) = shared.target.take() {
            if let Some(engine) = &mut engine
                && report.endpoint == target.endpoint
            {
                engine.set_mix(target.mix);
            } else {
                engine = Some(build(shared.frequency, shared.sample_rate, target, &posted));
            }
            report.endpoint = target.endpoint;
            next_publish = 0;
        }

        if let Some(engine) = &mut engine {
            engine.endpoint_gain().set(shared.gain.get());
            while let Some(block) = engine.next_block(now) {
                match panic::catch_unwind(AssertUnwindSafe(|| sink(&block))) {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => return StopReason::Sink(e.to_string()),
                    Err(payload) => return StopReason::SinkPanicked(panic_message(&*payload)),
                }
                if shared.stopping.load(Ordering::Acquire) {
                    return StopReason::Requested;
                }
            }
        }

        if now.ticks() >= next_publish {
            if let Some(engine) = &engine {
                report.engine = Some(engine.status());
                report.hub = engine.source().diagnostics();
            }
            // 读者正持有锁时留待下次唤醒，不等待。
            if let Ok(mut slot) = shared.capture.try_lock() {
                *slot = Arc::new(report.clone());
                next_publish = now.ticks() + publish_interval;
            }
        }
    }
}

fn build(frequency: QpcFrequency, sample_rate: u32, target: Target, posted: &Posted) -> HubEngine {
    let mut config = EngineConfig::new(frequency);
    config.sample_rate = sample_rate;
    Engine::new(
        endpoint_hub(target.endpoint),
        config,
        target.mix,
        posted.selection(target.endpoint),
    )
}

/// 没有默认播放设备时按共享段不存在处理。
pub fn endpoint_hub(endpoint: Option<EndpointId>) -> EndpointHub {
    let name = endpoint.map(HubName::new);
    let open = move || match SharedHubView::open(name.as_ref().ok_or(SourceError::Missing)?) {
        Ok(Some(view)) => Ok(Arc::new(view) as Arc<dyn SharedMemory>),
        Ok(None) => Err(SourceError::Missing),
        Err(e) => Err(SourceError::Failed(e.to_string())),
    };
    HubSource::new(Box::new(open), |host| {
        is_process_alive(host.pid, Some(host.created))
    })
}
