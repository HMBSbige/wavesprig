//! 进程内按端点共享观察线程，最后一个句柄释放时在注册表锁外停止并等待线程。
//! 观察线程在 MTA 中读取各流峰值、枚举会话、同步确认并发布归属快照。
use std::collections::{BTreeMap, HashMap};
use std::mem;
use std::panic::{self, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use wavesprig_capture::{RECEIVING_WINDOW, RawCapture, RawEvent, Selection, receiving};
use wavesprig_core::{
    App, EndpointId, ProcessIdentity, Qpc, QpcFrequency, StreamFormat, StreamKey,
};
use wavesprig_identify::{
    AUDIBLE_PEAK, Attribution, Identifier, SessionActivated, SessionId, SessionState, Snapshot,
    Status,
};
use wavesprig_settings::{ConfirmationError, Confirmations, Present, SettingsError, Watcher};
use wavesprig_shm::{qpc_frequency, qpc_now};
use wavesprig_win::{Endpoints, SessionScanner, port_error};
use windows::Win32::Foundation::RPC_E_DISCONNECTED;
use windows::Win32::Media::Audio::{AUDCLNT_E_DEVICE_INVALIDATED, AUDCLNT_E_SERVICE_NOT_RUNNING};
use windows::Win32::System::Rpc::RPC_S_SERVER_UNAVAILABLE;

use crate::capture::{EndpointHub, endpoint_hub};
use crate::os::{Event, Timer};
use crate::{lock, panic_message};

mod peak;

use peak::RecentPeak;

// 电平匹配每 20 ms 一帧。
const STEP: Duration = Duration::from_millis(20);
const SCAN_UNDECIDED: Duration = Duration::from_millis(200);
const SCAN_DECIDED: Duration = Duration::from_secs(1);
const SCAN_IDLE: Duration = Duration::from_secs(2);
const SCAN_RETRY: Duration = Duration::from_secs(1);
const RECONNECT: Duration = Duration::from_secs(2);
const FILE_POLL: Duration = Duration::from_millis(250);
// 保留已结束流的最终归属，直到引擎排空。
const LINGER: Duration = RECEIVING_WINDOW;
// 确认写回时不能清掉打开不久、可能尚未观察到的流。
const OBSERVED_MARGIN: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, PartialEq)]
pub struct Observation {
    pub endpoint: EndpointId,
    pub at: Qpc,
    pub host: Option<ProcessIdentity>,
    /// 按流身份排序，含刚结束的流。
    pub streams: Vec<ObservedStream>,
    /// 同一应用合并，忽略来源不明的会话。
    pub apps: Vec<RunningApp>,
    pub errors: Vec<IdentifyError>,
}

impl Observation {
    fn empty(endpoint: EndpointId) -> Self {
        Self {
            endpoint,
            at: Qpc::default(),
            host: None,
            streams: Vec::new(),
            apps: Vec::new(),
            errors: Vec::new(),
        }
    }

    pub fn stream(&self, key: StreamKey) -> Option<&ObservedStream> {
        self.streams.iter().find(|s| s.key == key)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ObservedStream {
    pub key: StreamKey,
    pub format: StreamFormat,
    pub open: bool,
    pub receiving: bool,
    /// 近 100 ms 的线性峰值。
    pub peak: f32,
    /// 空闲流也会收到静音块，正在接收不等于出过声。
    pub audible: bool,
    pub attribution: Attribution,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningApp {
    pub app: App,
    pub active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum IdentifyError {
    #[error("audio sessions unavailable: {0}")]
    Sessions(String),
    #[error("stream confirmations unavailable: {0}")]
    Confirmations(String),
    #[error("source identification stopped: {0}")]
    Stopped(String),
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ConfirmError {
    #[error("stream {0} is not available for confirmation")]
    NoStream(StreamKey),
    #[error("confirmation applies here but wasn't saved: {0}")]
    Save(String),
}

pub(crate) trait Subscriber: Send + Sync {
    fn observe(&self, observation: &Observation);
}

#[derive(Debug)]
pub(crate) struct ScanError {
    pub detail: String,
    /// 扫描器已失效（端点移除、音频服务停止），须重建。
    pub invalidated: bool,
}

pub(crate) trait SessionSource {
    fn scan(&mut self) -> Result<Snapshot, ScanError>;
    /// 最近一次枚举中的会话的峰值；没有或读取失败时为 `None`。
    fn level(&self, id: SessionId) -> Option<f32>;
    /// 追加活动通知；有新会话时返回 true，以便立即枚举。
    fn take_notifications(&mut self, activated: &mut Vec<SessionActivated>) -> bool;
}

// 系统回调只置位唤醒事件。
pub(crate) type Waker = Arc<dyn Fn() + Send + Sync>;

pub(crate) type Connect =
    dyn Fn(EndpointId, Waker) -> Result<Box<dyn SessionSource>, ScanError> + Send + Sync;

impl SessionSource for SessionScanner {
    fn scan(&mut self) -> Result<Snapshot, ScanError> {
        SessionScanner::scan(self).map_err(|e| scan_error("enumerate audio sessions", &e))
    }

    fn level(&self, id: SessionId) -> Option<f32> {
        SessionScanner::level(self, id).ok().flatten()
    }

    fn take_notifications(&mut self, activated: &mut Vec<SessionActivated>) -> bool {
        SessionScanner::take_notifications(self, activated)
    }
}

fn scan_error(context: &str, error: &windows::core::Error) -> ScanError {
    let invalidated = [
        AUDCLNT_E_DEVICE_INVALIDATED,
        AUDCLNT_E_SERVICE_NOT_RUNNING,
        RPC_E_DISCONNECTED,
        RPC_S_SERVER_UNAVAILABLE.to_hresult(),
    ]
    .contains(&error.code());
    ScanError {
        detail: port_error(context, error).to_string(),
        invalidated,
    }
}

fn connect_scanner(endpoint: EndpointId, wake: Waker) -> Result<Box<dyn SessionSource>, ScanError> {
    let endpoints = Endpoints::new().map_err(|e| scan_error("access audio endpoints", &e))?;
    let scanner = SessionScanner::new(&endpoints, endpoint, move || wake())
        .map_err(|e| scan_error("open audio sessions", &e))?;
    Ok(Box::new(scanner))
}

pub(crate) struct Registry {
    observers: Mutex<HashMap<EndpointId, Weak<Inner>>>,
    connect: Arc<Connect>,
    confirmations: Option<PathBuf>,
}

static SYSTEM: LazyLock<Arc<Registry>> = LazyLock::new(|| {
    Arc::new(Registry::new(
        Arc::new(connect_scanner),
        Confirmations::default_path(),
    ))
});

impl Registry {
    pub(crate) fn system() -> Arc<Self> {
        Arc::clone(&SYSTEM)
    }

    pub(crate) fn new(connect: Arc<Connect>, confirmations: Option<PathBuf>) -> Self {
        Self {
            observers: Mutex::default(),
            connect,
            confirmations,
        }
    }

    pub(crate) fn acquire(&self, endpoint: EndpointId) -> Observer {
        let mut observers = lock(&self.observers);
        if let Some(inner) = observers.get(&endpoint).and_then(Weak::upgrade) {
            return Observer(inner);
        }
        observers.retain(|_, w| w.strong_count() > 0);
        let inner = Arc::new(Inner::spawn(
            endpoint,
            Arc::clone(&self.connect),
            self.confirmations.clone(),
        ));
        observers.insert(endpoint, Arc::downgrade(&inner));
        Observer(inner)
    }
}

#[derive(Clone)]
pub struct Observer(Arc<Inner>);

impl Observer {
    pub fn acquire(endpoint: EndpointId) -> Self {
        Registry::system().acquire(endpoint)
    }

    pub fn endpoint(&self) -> EndpointId {
        self.0.state.endpoint
    }

    pub fn snapshot(&self) -> Arc<Observation> {
        Arc::clone(&lock(&self.0.state.observation))
    }

    /// 仅对当前流代次生效。先通知本地采集，再同步保存；写入失败不撤销本地更正。
    pub fn confirm(&self, key: StreamKey, app: Option<App>) -> Result<(), ConfirmError> {
        // 同一端点的写入与回执按序提交；观察线程不取这把锁。
        let _writer = lock(&self.0.writer);
        let observation = self.snapshot();
        let host = observation
            .host
            .filter(|_| observation.stream(key).is_some_and(|s| s.open))
            .ok_or(ConfirmError::NoStream(key))?;
        let state = &self.0.state;
        state.send(Confirm::Apply {
            key,
            app: app.clone(),
        });
        let Some(path) = &self.0.confirmations else {
            return Ok(());
        };
        let saved = {
            let live: Vec<_> = observation
                .streams
                .iter()
                .filter(|s| s.open)
                .map(|s| s.key)
                .collect();
            let margin = Qpc::from_duration(OBSERVED_MARGIN, qpc_frequency());
            let present = Present {
                host,
                streams: &live,
                observed: observation.at.saturating_sub(margin),
            };
            Confirmations::update(path, self.endpoint(), &present, key, app)
        };
        let (local, result) = match saved {
            Ok(()) => (LocalConfirmation::UntilReadable, Ok(())),
            Err(ConfirmationError::Unavailable(e)) => (
                LocalConfirmation::UntilReadable,
                Err(ConfirmError::Save(e.to_string())),
            ),
            Err(ConfirmationError::NotSaved { previous, source }) => (
                LocalConfirmation::Unsaved(previous),
                Err(ConfirmError::Save(source.to_string())),
            ),
        };
        state.send(Confirm::Finished { key, local });
        result
    }

    pub(crate) fn subscribe(&self, subscriber: Weak<dyn Subscriber>) {
        lock(&self.0.state.subscribers).push(subscriber);
    }

    pub(crate) fn unsubscribe(&self, subscriber: &Weak<dyn Subscriber>) {
        lock(&self.0.state.subscribers).retain(|s| !s.ptr_eq(subscriber));
    }
}

struct Inner {
    state: Arc<State>,
    writer: Mutex<()>,
    confirmations: Option<PathBuf>,
    thread: Option<JoinHandle<()>>,
}

impl Inner {
    fn spawn(endpoint: EndpointId, connect: Arc<Connect>, confirmations: Option<PathBuf>) -> Self {
        let wake = Event::new().map(Arc::new);
        let state = Arc::new(State {
            endpoint,
            observation: Mutex::new(Arc::new(Observation::empty(endpoint))),
            stop: AtomicBool::new(false),
            wake: wake.as_ref().ok().cloned(),
            inbox: Mutex::default(),
            subscribers: Mutex::default(),
        });
        let spawned = match wake {
            Err(e) => Err(port_error("create event", &e).to_string()),
            Ok(event) => thread::Builder::new()
                .name("wavesprig-observer".into())
                .spawn({
                    let state = Arc::clone(&state);
                    let path = confirmations.clone();
                    move || run(&state, &event, connect.as_ref(), path)
                })
                .map_err(|e| format!("spawn the observer thread: {e}")),
        };
        let thread = spawned.map_err(|e| state.fail(e)).ok();
        Self {
            state,
            writer: Mutex::new(()),
            confirmations,
            thread,
        }
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.state.stop.store(true, Ordering::Release);
        self.state.wake();
        if let Some(thread) = self.thread.take()
            && thread.thread().id() != thread::current().id()
        {
            let _ = thread.join();
        }
    }
}

enum Confirm {
    Apply {
        key: StreamKey,
        app: Option<App>,
    },
    Finished {
        key: StreamKey,
        local: LocalConfirmation,
    },
}

// 已确认的值（含明确清除）只保存在 Identifier；这里只记何时恢复跟随文件。
enum LocalConfirmation {
    Pending,
    UntilReadable,
    Unsaved(Option<App>),
}

struct State {
    endpoint: EndpointId,
    observation: Mutex<Arc<Observation>>,
    stop: AtomicBool,
    // 事件创建失败时不启动线程。
    wake: Option<Arc<Event>>,
    inbox: Mutex<Vec<Confirm>>,
    subscribers: Mutex<Vec<Weak<dyn Subscriber>>>,
}

impl State {
    fn send(&self, confirm: Confirm) {
        lock(&self.inbox).push(confirm);
        self.wake();
    }

    fn wake(&self) {
        if let Some(wake) = &self.wake {
            wake.set();
        }
    }

    fn publish(&self, observation: Observation, notify: bool) {
        let observation = Arc::new(observation);
        *lock(&self.observation) = Arc::clone(&observation);
        if !notify {
            return;
        }
        let subscribers = {
            let mut list = lock(&self.subscribers);
            list.retain(|s| s.strong_count() > 0);
            list.clone()
        };
        for subscriber in subscribers.iter().filter_map(Weak::upgrade) {
            subscriber.observe(&observation);
        }
    }

    // 发布空集使所有依赖识别的订阅者停止录入。
    fn fail(&self, detail: String) {
        self.publish(
            Observation {
                at: qpc_now(),
                errors: vec![IdentifyError::Stopped(detail)],
                ..Observation::empty(self.endpoint)
            },
            true,
        );
    }
}

fn run(state: &State, wake: &Arc<Event>, connect: &Connect, confirmations: Option<PathBuf>) {
    let result = panic::catch_unwind(AssertUnwindSafe(|| {
        let timer = Timer::new().map_err(|e| port_error("create timer", &e).to_string())?;
        // 会话通知可能在观察线程退出之后仍到达，所以只持有事件本身。
        let event = Arc::clone(wake);
        let waker: Waker = Arc::new(move || event.set());
        let mut worker = Worker::new(state, connect, waker, confirmations);
        while !state.stop.load(Ordering::Acquire) {
            let delay = worker.step();
            match timer.wait(delay, wake) {
                Ok(true) => wake.reset(),
                Ok(false) => {}
                Err(e) => return Err(port_error("wait for the timer", &e).to_string()),
            }
        }
        Ok(())
    }));
    match result {
        Ok(Ok(())) => {}
        Ok(Err(e)) => state.fail(e),
        Err(payload) => state.fail(format!("panicked: {}", panic_message(&*payload))),
    }
}

struct Tracked {
    format: StreamFormat,
    closed: Option<u64>,
    last_block: Option<Qpc>,
    peak: RecentPeak,
    audible: bool,
    local: Option<LocalConfirmation>,
    attribution: Attribution,
}

struct Worker<'a> {
    state: &'a State,
    connect: &'a Connect,
    waker: Waker,
    frequency: QpcFrequency,
    raw: RawCapture<EndpointHub>,
    identifier: Identifier<StreamKey>,
    streams: BTreeMap<StreamKey, Tracked>,
    sessions: Option<Box<dyn SessionSource>>,
    activated: Vec<SessionActivated>,
    rescan: bool,
    next_connect: u64,
    last_scan: Option<u64>,
    retry_scan: u64,
    apps: Vec<RunningApp>,
    scan_error: Option<IdentifyError>,
    file: Option<Watcher<Confirmations>>,
    file_confirmations: HashMap<StreamKey, App>,
    file_error: Option<IdentifyError>,
    next_file_poll: u64,
}

impl<'a> Worker<'a> {
    fn new(
        state: &'a State,
        connect: &'a Connect,
        waker: Waker,
        confirmations: Option<PathBuf>,
    ) -> Self {
        let frequency = qpc_frequency();
        let (watcher, loaded) = confirmations.map(Watcher::<Confirmations>::load).unzip();
        let mut worker = Self {
            state,
            connect,
            waker,
            frequency,
            raw: RawCapture::new(
                endpoint_hub(Some(state.endpoint)),
                frequency,
                Selection::All,
            ),
            identifier: Identifier::new(frequency),
            streams: BTreeMap::new(),
            sessions: None,
            activated: Vec::new(),
            rescan: false,
            next_connect: 0,
            last_scan: None,
            retry_scan: 0,
            apps: Vec::new(),
            scan_error: None,
            file: watcher,
            file_confirmations: HashMap::new(),
            file_error: None,
            next_file_poll: 0,
        };
        if let Some(loaded) = loaded {
            worker.apply_confirmations(loaded);
        }
        worker
    }

    fn ticks(&self, d: Duration) -> u64 {
        Qpc::from_duration(d, self.frequency).ticks()
    }

    fn peak_bucket(&self, now: Qpc) -> u64 {
        now.ticks() / self.ticks(STEP)
    }

    fn step(&mut self) -> Duration {
        // 在读通知与 Hub 前取时刻，保证 advance 不越过尚未读到的事件。
        let now = qpc_now();
        // 新会话仅在枚举时注册通知，尽早注册才能捕获首次活动。
        self.rescan |= self.take_notifications();
        if self.rescan {
            self.scan(now.ticks(), true);
        }
        let mut changed = self.read_hub(now);
        let (applied, reload) = self.take_confirmations();
        // 即使保存回执已到达，也先发布本地选择，不能让读回文件拖延切流。
        if applied {
            changed |= self.collect(now);
            self.publish(now, changed);
            changed = false;
        }
        self.sync_file(now, reload);
        let wanted = self.scan_wanted().is_some_and(|at| at <= now);
        self.scan(now.ticks(), wanted);
        self.read_levels();
        self.identifier.advance(now);
        let collected = self.collect(now);
        self.publish(now, changed || collected);
        // 启动对照可提前唤醒；到期后至少等 1 ms，避免空转。
        [self.identifier.due(), self.scan_wanted()]
            .into_iter()
            .flatten()
            .min()
            .map_or(STEP, |at| {
                at.saturating_sub(qpc_now())
                    .as_duration(self.frequency)
                    .clamp(Duration::from_millis(1), STEP)
            })
    }

    // 扫描器不可用或尚在退避时，启动对照也不能触发枚举。
    fn scan_wanted(&self) -> Option<Qpc> {
        self.sessions.as_ref()?;
        let at = self.identifier.scan_due()?;
        Some(at.max(Qpc::from_ticks(self.retry_scan)))
    }

    fn take_notifications(&mut self) -> bool {
        let Some(sessions) = &mut self.sessions else {
            return false;
        };
        let created = sessions.take_notifications(&mut self.activated);
        for event in self.activated.drain(..) {
            self.identifier.session_activated(event);
        }
        created
    }

    fn read_hub(&mut self, now: Qpc) -> bool {
        let bucket = self.peak_bucket(now);
        let Self {
            raw,
            identifier,
            streams,
            file_confirmations,
            frequency,
            ..
        } = self;
        let mut changed = false;
        raw.poll(now, |event| match event {
            RawEvent::Started { key, format } => {
                identifier.stream_opened(key, key.opened);
                if let Some(app) = file_confirmations.get(&key) {
                    identifier.confirm(key, Some(app.clone()));
                }
                streams.insert(
                    key,
                    Tracked {
                        format,
                        closed: None,
                        last_block: None,
                        peak: RecentPeak::default(),
                        audible: false,
                        local: None,
                        #[expect(
                            clippy::expect_used,
                            reason = "stream_opened 已登记该代次，confirm 不移除流"
                        )]
                        attribution: identifier
                            .attribution(key)
                            .expect("stream was just reported")
                            .clone(),
                    },
                );
                changed = true;
            }
            RawEvent::Block {
                key,
                header,
                samples,
            } => {
                let Some(stream) = streams.get_mut(&key) else {
                    return;
                };
                // 与混音路径一样，非有限采样按静音处理。
                let peak = (!header.silent).then(|| {
                    samples
                        .iter()
                        .filter(|x| x.is_finite())
                        .fold(0.0_f32, |m, x| m.max(x.abs()))
                });
                let rate = stream.format.sample_rate().into();
                identifier.block(
                    key,
                    header.qpc,
                    Qpc::from_rate(header.frames.into(), *frequency, rate),
                    header.frame_position,
                    peak,
                );
                let peak = peak.unwrap_or(0.0);
                stream.last_block = Some(header.qpc);
                stream.peak.add(bucket, peak);
                if !stream.audible && peak > AUDIBLE_PEAK {
                    stream.audible = true;
                    changed = true;
                }
            }
            RawEvent::Gap { key, .. } => identifier.gap(key),
            RawEvent::Ended { key } => {
                if let Some(stream) = streams.get_mut(&key) {
                    if let Some(attribution) = identifier.attribution(key) {
                        stream.attribution = attribution.clone();
                    }
                    stream.closed = Some(now.ticks());
                }
                identifier.stream_closed(key);
                changed = true;
            }
        });
        changed
    }

    fn take_confirmations(&mut self) -> (bool, bool) {
        let confirms = mem::take(&mut *lock(&self.state.inbox));
        let mut applied = false;
        let mut reload = false;
        for confirm in confirms {
            match confirm {
                Confirm::Apply { key, app } => {
                    if let Some(stream) = self.streams.get_mut(&key).filter(|s| s.closed.is_none())
                    {
                        stream.local = self.file.as_ref().map(|_| LocalConfirmation::Pending);
                        self.identifier.confirm(key, app);
                        applied = true;
                    }
                }
                Confirm::Finished { key, local } => {
                    if let Some(stream) = self.streams.get_mut(&key) {
                        stream.local = Some(local);
                    }
                    reload = true;
                }
            }
        }
        (applied, reload)
    }

    fn sync_file(&mut self, now: Qpc, reload: bool) {
        if !reload && now.ticks() < self.next_file_poll {
            return;
        }
        self.next_file_poll = now.ticks() + self.ticks(FILE_POLL);
        let Some(file) = &mut self.file else { return };
        // 保存失败时内容可能没变，仍需按写入前的值判断能否恢复跟随文件。
        if reload {
            let loaded = file.reload();
            self.apply_confirmations(loaded);
        } else if let Some(loaded) = file.poll() {
            self.apply_confirmations(loaded);
        }
    }

    fn apply_confirmations(&mut self, loaded: Result<Confirmations, SettingsError>) {
        let endpoint = self.state.endpoint;
        self.file_confirmations.clear();
        match loaded {
            Ok(confirmations) => {
                self.file_confirmations.extend(
                    confirmations
                        .streams
                        .into_iter()
                        .filter(|c| c.endpoint == endpoint)
                        .map(|c| (c.stream, c.app)),
                );
                self.file_error = None;
            }
            Err(e) => self.file_error = Some(IdentifyError::Confirmations(e.to_string())),
        }
        for (&key, stream) in &mut self.streams {
            if stream.closed.is_some() {
                continue;
            }
            let persisted = self.file_confirmations.get(&key);
            if let Some(local) = &stream.local {
                if self.file_error.is_some()
                    || matches!(local, LocalConfirmation::Pending)
                    || matches!(local, LocalConfirmation::Unsaved(base) if base.as_ref() == persisted)
                {
                    continue;
                }
                stream.local = None;
            }
            let current = self
                .identifier
                .attribution(key)
                .and_then(Attribution::user_confirmed);
            if current != persisted {
                self.identifier.confirm(key, persisted.cloned());
            }
        }
    }

    fn scan(&mut self, now: u64, now_due: bool) {
        if self.sessions.is_none() && now >= self.next_connect {
            self.next_connect = now + self.ticks(RECONNECT);
            match (self.connect)(self.state.endpoint, Arc::clone(&self.waker)) {
                Ok(sessions) => self.sessions = Some(sessions),
                Err(e) => self.scan_error = Some(IdentifyError::Sessions(e.detail)),
            }
        }
        let interval = self.ticks(self.scan_interval());
        let due = if now_due {
            self.retry_scan
        } else {
            self.last_scan
                .map_or(0, |t| t + interval)
                .max(self.retry_scan)
        };
        let Some(sessions) = self.sessions.as_mut().filter(|_| now >= due) else {
            return;
        };
        let scanned = sessions.scan();
        self.last_scan = Some(now);
        self.rescan = false;
        match scanned {
            Ok(snapshot) => {
                self.identifier.snapshot(&snapshot);
                self.apps = running_apps(&snapshot);
                self.scan_error = None;
            }
            Err(e) => {
                if e.invalidated {
                    self.sessions = None;
                    self.next_connect = now + self.ticks(RECONNECT);
                } else {
                    self.retry_scan = now + self.ticks(SCAN_RETRY);
                }
                self.scan_error = Some(IdentifyError::Sessions(e.detail));
            }
        }
        // 先交快照再交通知，枚举期间补报的会话才有对应的应用。
        self.rescan |= self.take_notifications();
    }

    fn scan_interval(&self) -> Duration {
        let mut interval = SCAN_IDLE;
        for (&key, stream) in &self.streams {
            if stream.closed.is_some() {
                continue;
            }
            if self
                .identifier
                .attribution(key)
                .is_none_or(|a| !matches!(a.status(), Status::Confirmed { .. }))
            {
                return SCAN_UNDECIDED;
            }
            interval = SCAN_DECIDED;
        }
        interval
    }

    fn read_levels(&mut self) {
        let Some(sessions) = &self.sessions else {
            return;
        };
        for id in self.identifier.needs_levels() {
            if let Some(peak) = sessions.level(id) {
                self.identifier.session_level(id, qpc_now(), peak);
            }
        }
    }

    fn collect(&mut self, now: Qpc) -> bool {
        let mut changed = false;
        for (&key, stream) in &mut self.streams {
            if stream.closed.is_none()
                && let Some(attribution) = self.identifier.attribution(key)
                && *attribution != stream.attribution
            {
                stream.attribution = attribution.clone();
                changed = true;
            }
        }
        let linger = self.ticks(LINGER);
        let before = self.streams.len();
        self.streams
            .retain(|_, s| s.closed.is_none_or(|t| now.ticks() < t + linger));
        changed || self.streams.len() != before
    }

    fn publish(&self, now: Qpc, changed: bool) {
        let errors: Vec<_> = [&self.scan_error, &self.file_error]
            .into_iter()
            .flatten()
            .cloned()
            .collect();
        let previous = Arc::clone(&lock(&self.state.observation));
        let host = self.raw.host();
        let changed = changed || errors != previous.errors || host != previous.host;
        let bucket = self.peak_bucket(now);
        let observation = Observation {
            endpoint: self.state.endpoint,
            at: now,
            host,
            streams: self
                .streams
                .iter()
                .map(|(&key, s)| ObservedStream {
                    key,
                    format: s.format,
                    open: s.closed.is_none(),
                    receiving: s.closed.is_none() && receiving(s.last_block, now, self.frequency),
                    peak: s.peak.get(bucket),
                    audible: s.audible,
                    attribution: s.attribution.clone(),
                })
                .collect(),
            apps: self.apps.clone(),
            errors,
        };
        // 首次空快照也要发布。只变了电平或应用列表时，界面可见，无须重算范围。
        let visible = previous.at == Qpc::default()
            || observation.streams != previous.streams
            || observation.apps != previous.apps;
        if changed || visible {
            self.state.publish(observation, changed);
        }
    }
}

fn running_apps(snapshot: &Snapshot) -> Vec<RunningApp> {
    let mut apps = BTreeMap::<&App, bool>::new();
    for session in &snapshot.sessions {
        if session.state != SessionState::Expired
            && let Some(app) = &session.app
        {
            *apps.entry(app).or_default() |= session.state == SessionState::Active;
        }
    }
    apps.into_iter()
        .map(|(app, active)| RunningApp {
            app: app.clone(),
            active,
        })
        .collect()
}

#[cfg(test)]
mod tests;
