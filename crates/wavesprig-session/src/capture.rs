use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use wavesprig_capture::{AudioBlock, Engine, EngineStatus, HubDiagnostics, HubSource, SourceError};
use wavesprig_core::{EndpointId, ProcessIdentity, Qpc};
use wavesprig_shm::{HubName, SharedHubView, is_process_alive, qpc_now};
use wavesprig_transport::SharedMemory;
use wavesprig_win::{Mmcss, port_error};
use windows::core::h;

use crate::os::Timer;
use crate::scope::Posted;
use crate::status::{CaptureHealth, CaptureState, StopReason};
use crate::{Shared, SinkError, lock, panic_message};

type OpenHub = Box<dyn FnMut() -> Result<Arc<dyn SharedMemory>, SourceError> + Send>;
type HostAlive = fn(ProcessIdentity) -> bool;
pub(crate) type EndpointHub = HubSource<OpenHub, HostAlive>;
type HubEngine = Engine<EndpointHub>;

// 每个输出块周期唤醒两次，限制交付抖动。
const PERIOD: Duration = Duration::from_millis(5);
const PUBLISH_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Clone, Debug, Default)]
pub(crate) struct CaptureReport {
    pub health: CaptureHealth,
    pub endpoint: Option<EndpointId>,
    /// 已采用的采集范围的代次。
    pub scope: u64,
    pub engine: Option<EngineStatus>,
    pub hub: Option<HubDiagnostics>,
}

pub(crate) fn run(
    shared: &Shared,
    timer: &Timer,
    mut sink: impl FnMut(&AudioBlock<'_>) -> Result<(), SinkError>,
) {
    let mut report = CaptureReport::default();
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
    // 加入失败时仍按普通线程优先级采集。
    let _mmcss = Mmcss::join(h!("Audio"));
    let publish_interval = Qpc::from_duration(PUBLISH_INTERVAL, shared.frequency).ticks();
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
        if let Some((generation, next)) = try_take(&shared.scope.mailbox) {
            posted = next;
            report.scope = generation;
            next_publish = 0;
            if let Some(engine) = &mut engine {
                engine.set_selection(posted.selection(report.endpoint));
            }
        }
        if let Some(target) = try_take(&shared.target) {
            if let Some(engine) = &mut engine
                && report.endpoint == target.endpoint
            {
                engine.set_mix(target.mix);
            } else {
                engine = Some(Engine::new(
                    endpoint_hub(target.endpoint),
                    shared.frequency,
                    shared.sample_rate,
                    target.mix,
                    posted.selection(target.endpoint),
                ));
            }
            report.endpoint = target.endpoint;
            next_publish = 0;
        }

        if let Some(engine) = &mut engine {
            engine.set_endpoint_gain(f32::from_bits(shared.gain.load(Ordering::Relaxed)));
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

/// 投递方正持有锁时留待下次唤醒，不等待。
fn try_take<T>(slot: &Mutex<Option<T>>) -> Option<T> {
    slot.try_lock().ok()?.take()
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
