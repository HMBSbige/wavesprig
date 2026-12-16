//! 每条模拟流只写入 7.1 的一个声道，可从输出直接判断哪些流被录入。

use std::collections::HashSet;
use std::hash::{BuildHasher, RandomState};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use wavesprig_core::{
    App, AppName, ChannelMask, EndpointId, OutputLayout, Qpc, StreamFormat, StreamKey,
};
use wavesprig_identify::{
    CaptureMode, CaptureRule, SessionActivated, SessionId, SessionState, Snapshot,
};
use wavesprig_settings::{LimiterSettings, RouteSettings};
use wavesprig_shm::{is_process_alive, open_writer, qpc_frequency, qpc_now};
use wavesprig_transport::{BlockInfo, Samples, StreamWriter};

use crate::scope::CaptureScope;
use crate::watch::{Registry, ScanError, SessionSource, Waker};
use crate::{
    AudioBlock, EndpointChoice, Session, SessionConfig, SessionStatus, SettingsSource, lock,
};

pub const SECOND: Duration = Duration::from_secs(1);
const RATE: u32 = 48_000;
const POSITIONS: [ChannelMask; 8] = [
    ChannelMask::FRONT_LEFT,
    ChannelMask::FRONT_RIGHT,
    ChannelMask::FRONT_CENTER,
    ChannelMask::LOW_FREQUENCY,
    ChannelMask::BACK_LEFT,
    ChannelMask::BACK_RIGHT,
    ChannelMask::SIDE_LEFT,
    ChannelMask::SIDE_RIGHT,
];

pub fn random_endpoint() -> EndpointId {
    let state = RandomState::new();
    EndpointId::from_u128(u128::from(state.hash_one(1)) << 64 | u128::from(state.hash_one(2)))
}

pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("wavesprig-session-{}", random_endpoint()));
        std::fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    pub fn file(&self) -> PathBuf {
        self.0.join("streams.json")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn app(name: &str) -> App {
    App::Process(AppName::new(name).unwrap())
}

pub fn rule(mode: CaptureMode, apps: &[&str]) -> CaptureScope {
    CaptureScope {
        rule: CaptureRule {
            mode,
            apps: apps.iter().map(|a| app(a)).collect(),
            ..Default::default()
        },
        ..Default::default()
    }
}

pub fn wait_until<T>(what: &str, timeout: Duration, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(value) = check() {
            return value;
        }
        assert!(Instant::now() < deadline, "等待{what}超时");
        thread::sleep(Duration::from_millis(5));
    }
}

// 和扫描器一样，首次枚举之后才出现且已活动的会话须补报活动通知。
#[derive(Default)]
pub struct World {
    state: Mutex<WorldState>,
}

#[derive(Default)]
struct WorldState {
    sessions: Vec<wavesprig_identify::Session>,
    scans: u64,
    connects: u64,
    released: u64,
    fail: Option<bool>,
    panic: bool,
    silent: bool,
    /// 各会话来源的唤醒，含已释放的：通知可能在释放之后仍到达。
    wakers: Vec<Waker>,
    created: bool,
    activated: Vec<SessionActivated>,
}

impl World {
    pub fn without_notifications() -> Self {
        let world = Self::default();
        lock(&world.state).silent = true;
        world
    }

    pub fn registry(self: &Arc<Self>, confirmations: Option<PathBuf>) -> Arc<Registry> {
        let world = Arc::clone(self);
        Arc::new(Registry::new(
            Arc::new(move |_, waker| {
                let mut state = lock(&world.state);
                state.connects += 1;
                state.wakers.push(waker);
                Ok(Box::new(Fake {
                    world: Arc::clone(&world),
                    listed: None,
                    activated: Vec::new(),
                }))
            }),
            confirmations,
        ))
    }

    pub fn create(&self, id: u64, name: &str) {
        let mut state = lock(&self.state);
        state.sessions.push(wavesprig_identify::Session {
            id: SessionId::new(id),
            app: Some(app(name)),
            state: SessionState::Inactive,
        });
        state.created = true;
        Self::wake(&state);
    }

    pub fn change(&self, id: u64, to: SessionState) {
        let mut state = lock(&self.state);
        let id = SessionId::new(id);
        for session in state.sessions.iter_mut().filter(|s| s.id == id) {
            session.state = to;
        }
        if to == SessionState::Active {
            state.activated.push(SessionActivated { id, at: qpc_now() });
            Self::wake(&state);
        }
    }

    pub fn wake_all(&self) {
        Self::wake(&lock(&self.state));
    }

    fn wake(state: &WorldState) {
        if !state.silent {
            state.wakers.iter().for_each(|wake| wake());
        }
    }

    pub fn set(&self, sessions: &[(u64, Option<&str>, SessionState)]) {
        lock(&self.state).sessions = sessions
            .iter()
            .map(|&(id, name, state)| wavesprig_identify::Session {
                id: SessionId::new(id),
                app: name.map(app),
                state,
            })
            .collect();
    }

    pub fn scans(&self) -> u64 {
        lock(&self.state).scans
    }

    pub fn connects(&self) -> u64 {
        lock(&self.state).connects
    }

    pub fn released(&self) -> u64 {
        lock(&self.state).released
    }

    pub fn fail(&self, invalidated: bool) {
        lock(&self.state).fail = Some(invalidated);
    }

    pub fn recover(&self) {
        lock(&self.state).fail = None;
    }

    pub fn panic(&self) {
        lock(&self.state).panic = true;
    }
}

struct Fake {
    world: Arc<World>,
    listed: Option<HashSet<SessionId>>,
    activated: Vec<SessionActivated>,
}

impl SessionSource for Fake {
    fn scan(&mut self) -> Result<Snapshot, ScanError> {
        let started = qpc_now();
        let mut state = lock(&self.world.state);
        assert!(!state.panic, "虚构的会话来源 panic");
        state.scans += 1;
        if let Some(invalidated) = state.fail {
            return Err(ScanError {
                detail: "fake failure".into(),
                invalidated,
            });
        }
        let first = self.listed.is_none();
        let listed = self.listed.get_or_insert_default();
        for session in &state.sessions {
            if listed.insert(session.id) && !first && session.state == SessionState::Active {
                self.activated.push(SessionActivated {
                    id: session.id,
                    at: qpc_now(),
                });
            }
        }
        Ok(Snapshot {
            started,
            finished: qpc_now(),
            sessions: state.sessions.clone(),
        })
    }

    fn level(&self, _: SessionId) -> Option<f32> {
        None
    }

    fn take_notifications(&mut self, activated: &mut Vec<SessionActivated>) -> bool {
        activated.append(&mut self.activated);
        let mut state = lock(&self.world.state);
        if state.silent {
            return false;
        }
        activated.append(&mut state.activated);
        std::mem::take(&mut state.created)
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        lock(&self.world.state).released += 1;
    }
}

enum HostCommand {
    Open(usize, mpsc::Sender<StreamKey>),
    Close(usize, mpsc::Sender<()>),
    Level(usize, f32),
    Stop,
}

pub struct Host {
    tx: mpsc::Sender<HostCommand>,
    thread: Option<JoinHandle<()>>,
}

impl Host {
    pub fn start(endpoint: EndpointId) -> Self {
        let (tx, rx) = mpsc::channel();
        let thread = thread::spawn(move || feed(endpoint, &rx));
        Self {
            tx,
            thread: Some(thread),
        }
    }

    pub fn open(&self, index: usize) -> StreamKey {
        let (tx, rx) = mpsc::channel();
        self.tx.send(HostCommand::Open(index, tx)).unwrap();
        rx.recv_timeout(5 * SECOND).unwrap()
    }

    pub fn play(&self, index: usize) -> StreamKey {
        let key = self.open(index);
        self.level(index, 0.5);
        key
    }

    pub fn close(&self, index: usize) {
        let (tx, rx) = mpsc::channel();
        self.tx.send(HostCommand::Close(index, tx)).unwrap();
        rx.recv_timeout(5 * SECOND).unwrap();
    }

    pub fn level(&self, index: usize, level: f32) {
        self.tx.send(HostCommand::Level(index, level)).unwrap();
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.tx.send(HostCommand::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn feed(endpoint: EndpointId, rx: &Receiver<HostCommand>) {
    let (_hub, writer) = open_writer(endpoint, std::iter::empty::<&str>()).unwrap();
    let mut streams: [Option<(StreamWriter, f32)>; 8] = Default::default();
    let (start, origin) = (Instant::now(), qpc_now());
    let period = Qpc::from_nanos(10_000_000, qpc_frequency());
    let mut written = 0_u64;
    let mut block = [0.0_f32; 480];
    loop {
        while let Ok(command) = rx.try_recv() {
            match command {
                HostCommand::Stop => return,
                HostCommand::Open(i, reply) => {
                    let format = StreamFormat::new(RATE, 1, POSITIONS[i]).unwrap();
                    let stream = writer
                        .open_stream(format, qpc_now(), is_process_alive)
                        .unwrap();
                    reply.send(stream.key()).unwrap();
                    streams[i] = Some((stream, 0.0));
                }
                HostCommand::Close(i, reply) => {
                    streams[i] = None;
                    reply.send(()).unwrap();
                }
                HostCommand::Level(i, level) => {
                    if let Some((_, l)) = &mut streams[i] {
                        *l = level;
                    }
                }
            }
        }
        let due = (start.elapsed().as_secs_f64() * f64::from(RATE)) as u64 / 480;
        while written < due {
            // 即使调度迟到后批量补写，也按设备周期标记时间。
            let qpc = Qpc::from_ticks(origin.ticks() + written * period.ticks());
            written += 1;
            let info = BlockInfo {
                frames: 480,
                qpc,
                engine_time: None,
                discontinuity: false,
            };
            for (stream, level) in streams.iter_mut().flatten() {
                let samples = if *level == 0.0 {
                    Samples::Silent
                } else {
                    block.fill(*level);
                    Samples::Interleaved(block.as_ptr())
                };
                // SAFETY: `block` 恰有 480 帧单声道。
                unsafe { stream.push(samples, info) }.unwrap();
            }
        }
        thread::sleep(Duration::from_millis(2));
    }
}

fn route() -> RouteSettings {
    RouteSettings {
        output_layout: OutputLayout::Surround71,
        limiter: LimiterSettings {
            enabled: false,
            ..LimiterSettings::default()
        },
        ..RouteSettings::default()
    }
}

#[derive(Clone, Copy, Default)]
struct Activity {
    first: Option<Instant>,
    last: Option<Instant>,
}

pub struct Recorder {
    pub session: Session,
    heard: Arc<Mutex<[Activity; 8]>>,
}

impl Recorder {
    pub fn start(registry: &Arc<Registry>, endpoint: EndpointId, scope: CaptureScope) -> Self {
        let heard: Arc<Mutex<[Activity; 8]>> = Arc::default();
        let sink = Arc::clone(&heard);
        let session = Session::start_in(
            Arc::clone(registry),
            SessionConfig {
                endpoint: EndpointChoice::Fixed(endpoint),
                sample_rate: RATE,
                settings: SettingsSource::Fixed(route()),
                scope,
            },
            move |block: &AudioBlock<'_>| {
                let now = Instant::now();
                for (c, times) in lock(&sink).iter_mut().enumerate().take(block.channels()) {
                    if block.channel(c).iter().any(|&x| x != 0.0) {
                        times.first.get_or_insert(now);
                        times.last = Some(now);
                    }
                }
                Ok(())
            },
        )
        .unwrap();
        Self { session, heard }
    }

    pub fn first(&self, channel: usize) -> Option<Instant> {
        lock(&self.heard)[channel].first
    }

    pub fn status(&self) -> SessionStatus {
        self.session.status()
    }

    pub fn wait_for_channel(&self, channel: usize, timeout: Duration) {
        wait_until("声道出现", timeout, || self.first(channel));
    }

    pub fn wait_for_channel_after(&self, channel: usize, after: Instant, timeout: Duration) {
        wait_until("声道再次出现", timeout, || {
            self.last_of_channel(channel, after)
        });
    }

    pub fn last_of_channel(&self, channel: usize, after: Instant) -> Option<Instant> {
        lock(&self.heard)[channel].last.filter(|&at| at > after)
    }
}
