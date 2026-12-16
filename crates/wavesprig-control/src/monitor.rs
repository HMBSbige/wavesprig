//! 监测会话合并来源观察与引擎统计，混音与原始录音共享会话的流选择。

use std::collections::{BTreeSet, HashMap};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use wavesprig_core::{App, EndpointId, StreamFormat, StreamKey};
use wavesprig_deploy::ports::PortError;
use wavesprig_dsp::LevelMeter;
use wavesprig_identify::{CaptureRule, Decision, decide};
use wavesprig_session::{
    Attribution, AttributionStatus, AudioBlock, Candidates, CaptureScope, ConfirmError,
    EndpointChoice, EngineStatus, HubState, Observation, Observer, Phase, SAMPLE_RATES, Selection,
    Session, SessionConfig, SessionError, SettingsSource, StreamState,
};
use wavesprig_settings::RouteSettings;

use crate::model::{Level, LinkState, Live, Source, StreamCapture, StreamRow, StreamStats};
use crate::record::{MixChunk, SelectionSource};

/// 每块 10 ms，最多积压 4 秒。
const MIX_BACKLOG: usize = 400;
const DEFAULT_RATE: u32 = 48_000;
const DORMANT_AFTER: Duration = Duration::from_secs(5);
/// 每次发布（约 100 ms）显示电平最多回落到原来的这个比例（约 3 dB）。
const LEVEL_FALL: f32 = 0.7;
const LEVEL_FLOOR: f32 = 1e-5;

pub(crate) trait Observe: Send {
    fn snapshot(&self) -> Arc<Observation>;
    fn confirm(&self, stream: StreamKey, app: Option<App>) -> Result<(), ConfirmError>;
}

impl Observe for Observer {
    fn snapshot(&self) -> Arc<Observation> {
        Observer::snapshot(self)
    }

    fn confirm(&self, stream: StreamKey, app: Option<App>) -> Result<(), ConfirmError> {
        Observer::confirm(self, stream, app)
    }
}

pub(crate) type Observers = dyn Fn(EndpointId) -> Box<dyn Observe> + Send + Sync;

pub(crate) fn system_observers() -> Arc<Observers> {
    Arc::new(|endpoint| Box::new(Observer::acquire(endpoint)))
}

#[derive(Default)]
struct Tap {
    meter: Mutex<Option<LevelMeter>>,
    mix: Mutex<Option<SyncSender<MixChunk>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Tap {
    fn block(&self, block: &AudioBlock<'_>) {
        let channels = block.channels();
        {
            let mut meter = lock(&self.meter);
            let meter = match &mut *meter {
                Some(m) if m.channels() == channels => m,
                slot => slot.insert(LevelMeter::new(channels)),
            };
            meter.process_planar(block.planar(), block.frames);
        }
        if let Some(tx) = &*lock(&self.mix) {
            let mut samples = vec![0.0; block.frames * channels];
            block.write_interleaved(&mut samples);
            let format = StreamFormat::new(block.sample_rate, channels, block.layout.mask())
                .expect("output layouts are valid formats");
            // 写入线程落后时丢弃，它按帧号补静音并计为缺口。
            let _ = tx.try_send(MixChunk {
                frame: block.frame,
                format,
                samples,
            });
        }
    }

    fn take_levels(&self) -> Vec<Level> {
        let mut meter = lock(&self.meter);
        let Some(meter) = meter.as_mut() else {
            return Vec::new();
        };
        let mut levels = vec![Level::default(); meter.channels()];
        meter.take(&mut levels);
        levels
    }
}

pub(crate) struct Monitor {
    endpoint: EndpointId,
    /// 原始录音线程经弱引用读取流选择。
    session: Arc<Session>,
    observer: Box<dyn Observe>,
    tap: Arc<Tap>,
    rows: Rows,
    observation: Arc<Observation>,
}

impl Monitor {
    /// `rate` 为端点混音格式的采样率；不在支持范围内时用 48 kHz。
    pub(crate) fn start(
        endpoint: EndpointId,
        route: RouteSettings,
        rate: Option<u32>,
        scope: CaptureScope,
        observer: Box<dyn Observe>,
    ) -> Result<Self, PortError> {
        let tap = Arc::new(Tap::default());
        let sink_tap = Arc::clone(&tap);
        let session = Session::start(
            SessionConfig {
                endpoint: EndpointChoice::Fixed(endpoint),
                sample_rate: rate
                    .filter(|r| SAMPLE_RATES.contains(r))
                    .unwrap_or(DEFAULT_RATE),
                settings: SettingsSource::Fixed(route),
                scope,
            },
            move |block| {
                sink_tap.block(block);
                Ok(())
            },
        )
        .map_err(crate::start_error)?;
        let observation = observer.snapshot();
        Ok(Self {
            endpoint,
            session: Arc::new(session),
            observer,
            tap,
            rows: Rows::default(),
            observation,
        })
    }

    pub(crate) fn endpoint(&self) -> EndpointId {
        self.endpoint
    }

    pub(crate) fn set_route(&self, route: RouteSettings) {
        self.session.set_route(route);
    }

    pub(crate) fn set_scope(&self, scope: CaptureScope) {
        self.session.set_scope(scope);
    }

    pub(crate) fn confirm(&self, stream: StreamKey, app: Option<App>) -> Result<(), ConfirmError> {
        self.observer.confirm(stream, app)
    }

    /// 会话当前的流选择，供原始录音与混音采用同一范围；会话已停止时什么也不选。
    pub(crate) fn selection(&self) -> SelectionSource {
        let session = Arc::downgrade(&self.session);
        Arc::new(move || {
            session
                .upgrade()
                .map_or_else(|| Selection::Streams(BTreeSet::new()), |s| s.selection())
        })
    }

    pub(crate) fn tap_mix(&self) -> Receiver<MixChunk> {
        let (tx, rx) = mpsc::sync_channel(MIX_BACKLOG);
        *lock(&self.tap.mix) = Some(tx);
        rx
    }

    pub(crate) fn untap_mix(&self) {
        lock(&self.tap.mix).take();
    }

    // 未观察到宿主时不能据此清除勾选或停止试听。
    pub(crate) fn ended(&self, key: StreamKey) -> bool {
        self.observation.host.is_some() && self.observation.stream(key).is_none_or(|s| !s.open)
    }

    pub(crate) fn live(&mut self, rule: &CaptureRule) -> (Live, Option<SessionError>) {
        let status = self.session.status();
        self.observation = self.observer.snapshot();
        let streams = self.rows.update(
            Instant::now(),
            &self.observation,
            status.engine.as_ref(),
            &self.session.selection(),
            rule,
        );
        let error = match status.phase() {
            Phase::Error(error) => Some(error),
            _ => None,
        };
        let live = Live {
            streams,
            apps: self.observation.apps.clone(),
            undecided: status.scope.undecided,
            identify_errors: self.observation.errors.clone(),
            layout: status.route.output_layout,
            levels: self.tap.take_levels(),
            link: status.engine.as_ref().map_or(LinkState::Starting, link),
            totals: status.engine.map(|e| e.totals).unwrap_or_default(),
            recording: None,
        };
        (live, error)
    }
}

fn link(engine: &EngineStatus) -> LinkState {
    match &engine.hub {
        HubState::WaitingForHub { reason, .. } => LinkState::WaitingForHub {
            reason: reason.clone(),
        },
        HubState::Idle if engine.unselected_receiving > 0 => LinkState::OutOfScope,
        HubState::Idle => LinkState::Idle,
        HubState::Receiving => LinkState::Receiving,
        HubState::Failed { reason, .. } => LinkState::Failed {
            reason: reason.clone(),
        },
    }
}

#[derive(Default)]
struct Rows {
    seen: HashMap<StreamKey, Seen>,
    next: u64,
}

struct Seen {
    order: u64,
    heard: Instant,
    level: f32,
}

struct Open<'a> {
    key: StreamKey,
    format: StreamFormat,
    receiving: bool,
    peak: f32,
    audible: bool,
    attribution: Option<&'a Attribution>,
}

impl Rows {
    fn update(
        &mut self,
        now: Instant,
        observation: &Observation,
        engine: Option<&EngineStatus>,
        selection: &Selection,
        rule: &CaptureRule,
    ) -> Vec<StreamRow> {
        let engine_streams = engine.map_or(&[][..], |e| &e.streams);
        let observed = observation.streams.iter().filter(|s| s.open).map(|s| Open {
            key: s.key,
            format: s.format,
            receiving: s.receiving,
            peak: s.peak,
            audible: s.audible,
            attribution: Some(&s.attribution),
        });
        // 引擎已经接收、观察者尚未看到的流也应显示。
        let unobserved = engine_streams
            .iter()
            .filter(|s| s.state != StreamState::Draining && observation.stream(s.key).is_none())
            .map(|s| Open {
                key: s.key,
                format: s.format,
                receiving: s.state == StreamState::Receiving,
                peak: 0.0,
                audible: false,
                attribution: None,
            });

        let Self { seen, next } = self;
        let mut rows: Vec<_> = observed
            .chain(unobserved)
            .map(|s| {
                let state = seen.entry(s.key).or_insert_with(|| {
                    *next += 1;
                    Seen {
                        order: *next,
                        heard: now,
                        level: 0.0,
                    }
                });
                if s.receiving {
                    state.heard = now;
                }
                state.level = s.peak.max(state.level * LEVEL_FALL);
                if state.level < LEVEL_FLOOR {
                    state.level = 0.0;
                }
                let stats = engine_streams
                    .iter()
                    .find(|e| e.key == s.key)
                    .map(|e| StreamStats {
                        state: e.state,
                        drift_ppm: e.drift_ppm,
                        buffered: e.buffered,
                        counters: e.counters,
                    });
                StreamRow {
                    key: s.key,
                    format: s.format,
                    receiving: s.receiving,
                    dormant: !s.receiving && now.duration_since(state.heard) >= DORMANT_AFTER,
                    level: state.level,
                    source: s.attribution.map_or(Source::Unknown, source),
                    candidates: s
                        .attribution
                        .map_or_else(Vec::new, |a| match a.candidates() {
                            Candidates::Any => Vec::new(),
                            Candidates::Among { apps, .. } => apps.iter().cloned().collect(),
                        }),
                    capture: capture(selection, rule, &s),
                    stats,
                }
            })
            .collect();
        seen.retain(|key, _| rows.iter().any(|s| s.key == *key));
        rows.sort_unstable_by_key(|row| (row.dormant, seen[&row.key].order));
        rows
    }
}

fn source(attribution: &Attribution) -> Source {
    match attribution.status() {
        AttributionStatus::Confirmed { app, by } => Source::Confirmed {
            app: app.clone(),
            by,
        },
        AttributionStatus::Guessed(app) => Source::Guessed(app.clone()),
        AttributionStatus::Unknown => Source::Unknown,
    }
}

/// 以会话的实际选择为准；从未出声的流缺少识别证据，不计入来源未定。
fn capture(selection: &Selection, rule: &CaptureRule, stream: &Open<'_>) -> StreamCapture {
    if selection.contains(&stream.key) {
        StreamCapture::Recorded
    } else if stream.attribution.and_then(|a| decide(rule, a)) != Some(Decision::Undecided) {
        StreamCapture::OutOfScope
    } else if stream.audible {
        StreamCapture::Undecided
    } else {
        StreamCapture::Silent
    }
}

#[cfg(test)]
pub(crate) mod tests;
