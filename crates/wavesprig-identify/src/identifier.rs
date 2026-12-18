use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::iter;
use std::sync::Arc;

use wavesprig_core::{App, Qpc, QpcFrequency};

use crate::attribution::{Attribution, Presence};
use crate::matching::{self, FrameRing, Matcher};
use crate::snapshot::{Session, SessionActivated, SessionId, SessionState, Snapshot};
use crate::start::{Reading, Starts, Track};

// 两条排除规则都要等会话可枚举后才能使用快照。
const OPEN_BEFORE_MS: u64 = 100;
// 连续出声须覆盖枚举前后各一个保护期，包含状态延迟、Stop 后的有声尾段和块时间误差。
// 两次枚举也至少间隔一个保护期，避免同一次短暂停止被重复采到。
const ACTIVE_GUARD_MS: u64 = 100;
// 周期内停止又启动时，流可连续出声而会话短暂不活动。三次均不活动才排除；
// 三次恰好各读到一次短暂停止仍可能误排。
const ACTIVE_READINGS: usize = 3;
/// 排除法的出声门限，约 -100 dBFS。
pub const AUDIBLE_PEAK: f32 = 1e-5;
// 流仍打开时会话应未过期；须覆盖客户端释放到 APO 解锁并关闭流槽的延迟。
const OPEN_AFTER_MS: u64 = 500;
// 须长于两条规则的后置保护期及读取延迟。
const RETAIN_MS: u64 = 1500;
const LEVEL_HOLD_MS: u64 = 1000;

#[derive(Clone, Copy)]
struct Clock {
    active_guard: u64,
    open_before: u64,
    open_after: u64,
    retain: u64,
    level_hold: u64,
    frame: u64,
}

impl Clock {
    fn new(frequency: QpcFrequency) -> Self {
        let ms = |ms: u64| Qpc::from_nanos(ms * 1_000_000, frequency).ticks().max(1);
        Self {
            active_guard: ms(ACTIVE_GUARD_MS),
            open_before: ms(OPEN_BEFORE_MS),
            open_after: ms(OPEN_AFTER_MS),
            retain: ms(RETAIN_MS),
            level_hold: ms(LEVEL_HOLD_MS),
            frame: ms(matching::FRAME_MS),
        }
    }
}

struct Pending {
    seq: u64,
    started: u64,
    finished: u64,
    active: Arc<Presence>,
    present: Presence,
    active_sessions: Vec<SessionId>,
}

struct Run {
    start: u64,
    end: u64,
    period: u64,
    usable_from: u64,
    readings: [Option<Arc<Presence>>; ACTIVE_READINGS],
}

impl Run {
    // 半个周期内算抖动，超过则可能漏了一块。
    fn continues(&self, start: u64) -> bool {
        self.start <= start && start <= self.end.saturating_add(self.period / 2)
    }
}

struct Stream {
    track: Track,
    listed_by: u64,
    attribution: Attribution,
    run: Option<Run>,
    last_audible: Option<u64>,
    next_active: u64,
    next_present: u64,
    matcher: Matcher,
}

impl Stream {
    fn sync(&mut self, sessions: &[Session]) {
        self.matcher.sync(&self.attribution.candidates, sessions);
    }

    fn settle_active(&mut self, pending: &VecDeque<Pending>, clock: &Clock) -> bool {
        let Some(run) = &mut self.run else {
            return false;
        };
        let mut changed = false;
        for p in after(pending, self.next_active) {
            if run.end < p.finished.saturating_add(clock.active_guard) {
                break;
            }
            if run.usable_from.max(self.listed_by) <= p.started {
                run.readings.rotate_left(1);
                run.readings[ACTIVE_READINGS - 1] = Some(Arc::clone(&p.active));
                if run.readings.iter().all(Option::is_some) {
                    let presences = run.readings.iter().flatten().map(Arc::as_ref);
                    changed |= self.attribution.restrict(presences);
                }
                run.usable_from = p.finished.saturating_add(clock.active_guard);
            }
            self.next_active = p.seq + 1;
        }
        changed
    }

    fn settle_present(&mut self, pending: &VecDeque<Pending>, clock: &Clock, now: u64) -> bool {
        let mut changed = false;
        for p in after(pending, self.next_present) {
            if now < p.finished.saturating_add(clock.open_after) {
                break;
            }
            if self.listed_by <= p.started {
                changed |= self.attribution.restrict(iter::once(&p.present));
            }
            self.next_present = p.seq + 1;
        }
        changed
    }

    fn matching(&self) -> bool {
        self.attribution.confirmed.is_none() && self.attribution.candidates.count() >= Some(2)
    }

    fn wants_levels(&self, now: u64, clock: &Clock) -> bool {
        self.matching()
            && self
                .last_audible
                .is_some_and(|t| t.saturating_add(clock.level_hold) >= now)
    }
}

fn after(pending: &VecDeque<Pending>, seq: u64) -> impl Iterator<Item = &Pending> {
    let skip = pending.front().map_or(0, |p| seq.saturating_sub(p.seq));
    pending
        .iter()
        .skip(usize::try_from(skip).unwrap_or(usize::MAX))
}

/// 每端点一个实例。所有事件共用 QPC 时钟，同一流的块按时间、快照按枚举顺序提交。
pub struct Identifier<K> {
    clock: Clock,
    now: u64,
    streams: HashMap<K, Stream>,
    starts: Starts,
    pending: VecDeque<Pending>,
    next_seq: u64,
    next_check: u64,
    sessions: Vec<Session>,
    levels: HashMap<SessionId, FrameRing>,
    needs: Vec<SessionId>,
}

impl<K: Copy + Eq + Hash> Identifier<K> {
    pub fn new(frequency: QpcFrequency) -> Self {
        Self {
            clock: Clock::new(frequency),
            now: 0,
            streams: HashMap::new(),
            starts: Starts::new(frequency),
            pending: VecDeque::new(),
            next_seq: 0,
            next_check: 0,
            sessions: Vec::new(),
            levels: HashMap::new(),
            needs: Vec::new(),
        }
    }

    pub fn stream_opened(&mut self, key: K, opened_at: Qpc) {
        let opened = opened_at.ticks();
        let listed_by = opened.saturating_add(self.clock.open_before);
        self.streams.entry(key).or_insert_with(|| Stream {
            track: Track::new(opened),
            listed_by,
            attribution: Attribution::new(),
            run: None,
            last_audible: None,
            next_active: 0,
            next_present: 0,
            matcher: Matcher::default(),
        });
    }

    /// 必须在推进时钟前报告关闭。最近的块仍参与启动对照。
    pub fn stream_closed(&mut self, key: K) {
        if let Some(stream) = self.streams.remove(&key) {
            self.starts.closed(stream.track, stream.attribution);
        }
    }

    /// `position` 为流内帧位置。静音标志传 `None`，数字零传 `Some(0.0)`。
    pub fn block(&mut self, key: K, at: Qpc, duration: Qpc, position: u64, peak: Option<f32>) {
        let Some(stream) = self.streams.get_mut(&key) else {
            return;
        };
        let (start, period) = (at.ticks(), duration.ticks());
        let end = start.saturating_add(period);
        self.starts
            .block(&mut stream.track, start, period, position, peak.is_some());
        let peak = peak.unwrap_or(0.0);
        if peak > AUDIBLE_PEAK {
            stream.last_audible = Some(stream.last_audible.map_or(end, |t| t.max(end)));
            match &mut stream.run {
                Some(run) if run.continues(start) => {
                    run.end = run.end.max(end);
                    run.period = period;
                }
                run => {
                    *run = Some(Run {
                        start,
                        end,
                        period,
                        usable_from: start.saturating_add(self.clock.active_guard),
                        readings: Default::default(),
                    });
                }
            }
            if stream.settle_active(&self.pending, &self.clock) {
                stream.sync(&self.sessions);
            }
        } else {
            stream.run = None;
        }
        stream
            .matcher
            .push(start / self.clock.frame, matching::to_db(peak));
    }

    /// 下一块之前有数据缺失（覆盖或丢块）。
    pub fn gap(&mut self, key: K) {
        if let Some(stream) = self.streams.get_mut(&key) {
            stream.track.gap();
        }
    }

    pub fn snapshot(&mut self, snapshot: &Snapshot) {
        let (started, finished) = (snapshot.started.ticks(), snapshot.finished.ticks());
        if finished < started {
            return;
        }
        self.starts
            .scanned(started, &self.streams.values().map(|s| &s.track));
        self.pending.push_back(Pending {
            seq: self.next_seq,
            started,
            finished,
            active: Arc::new(Presence::of(&snapshot.sessions, |s| {
                s == SessionState::Active
            })),
            present: Presence::of(&snapshot.sessions, |s| s != SessionState::Expired),
            active_sessions: snapshot
                .sessions
                .iter()
                .filter(|s| s.state == SessionState::Active)
                .map(|s| s.id)
                .collect(),
        });
        self.next_seq += 1;
        self.sessions.clone_from(&snapshot.sessions);
        self.levels
            .retain(|id, _| self.sessions.iter().any(|s| s.id == *id));
        for stream in self.streams.values_mut() {
            stream.settle_active(&self.pending, &self.clock);
            stream.settle_present(&self.pending, &self.clock, self.now);
            stream.sync(&self.sessions);
        }
        self.refresh_needs();
    }

    /// 最新快照中未列出的会话按未知来源处理。
    pub fn session_activated(&mut self, event: SessionActivated) {
        let app = self
            .sessions
            .iter()
            .find(|s| s.id == event.id)
            .and_then(|s| s.app.clone());
        self.starts.activated(event.id, app, event.at.ticks());
    }

    pub fn session_level(&mut self, session: SessionId, at: Qpc, peak: f32) {
        if !self.sessions.iter().any(|s| s.id == session) {
            return;
        }
        self.levels
            .entry(session)
            .or_default()
            .put(at.ticks() / self.clock.frame, matching::to_db(peak));
    }

    pub fn confirm(&mut self, key: K, app: Option<App>) {
        if let Some(stream) = self.streams.get_mut(&key) {
            stream.attribution.confirmed = app;
            stream.attribution.guess = None;
            stream.matcher.idle(0);
        }
    }

    /// 推进前须报齐此前的块、缺口、通知和关闭事件；其余流视为此刻仍打开。
    pub fn advance(&mut self, now: Qpc) {
        self.now = self.now.max(now.ticks());
        for stream in self.streams.values_mut() {
            if stream.settle_active(&self.pending, &self.clock)
                | stream.settle_present(&self.pending, &self.clock, self.now)
            {
                stream.sync(&self.sessions);
            }
        }
        self.check_starts();
        let until = (self.now / self.clock.frame).saturating_sub(matching::SETTLE_FRAMES);
        for stream in self.streams.values_mut() {
            if stream.matching() {
                stream
                    .matcher
                    .process(until, &self.levels, &mut stream.attribution.guess);
            } else {
                stream.attribution.guess = None;
                stream.matcher.idle(until);
            }
        }
        while self
            .pending
            .front()
            .is_some_and(|p| p.finished.saturating_add(self.clock.retain) <= self.now)
        {
            self.pending.pop_front();
        }
        self.refresh_needs();
    }

    /// 下一次应调用 `advance` 核对启动的时刻。
    pub fn due(&self) -> Option<Qpc> {
        let next = after(&self.pending, self.next_check).next()?;
        self.starts
            .waiting(next.started)
            .then(|| Qpc::from_ticks(self.starts.until(next.finished)))
    }

    /// 启动对照要求提前枚举会话的时刻。
    pub fn scan_due(&self) -> Option<Qpc> {
        self.starts
            .scan_due(&self.streams.values().map(|s| &s.track))
            .map(Qpc::from_ticks)
    }

    pub fn attribution(&self, key: K) -> Option<&Attribution> {
        self.streams.get(&key).map(|s| &s.attribution)
    }

    pub fn needs_levels(&self) -> &[SessionId] {
        &self.needs
    }

    fn check_starts(&mut self) {
        let mut adopted = Vec::new();
        for p in after(&self.pending, self.next_check) {
            if self.starts.until(p.finished) > self.now {
                break;
            }
            let reading = Reading {
                started: p.started,
                finished: p.finished,
                active: &p.active_sessions,
            };
            let open = self
                .streams
                .iter()
                .map(|(key, s)| (*key, &s.track, &s.attribution));
            self.starts.check(&reading, open, &mut adopted);
            self.next_check = p.seq + 1;
        }
        // 所有核对都基于同一轮排除结果，不能让其中一次认领影响另一次。
        for (key, app) in adopted {
            if let Some(stream) = self.streams.get_mut(&key)
                && stream.attribution.start_with(app)
            {
                stream.sync(&self.sessions);
            }
        }
        // 枚举可能耗时很长，保留最早待核对快照所需的区间。
        let horizon = after(&self.pending, self.next_check)
            .next()
            .map_or(self.now, |p| p.started.min(self.now));
        self.starts
            .forget(horizon, self.streams.values_mut().map(|s| &mut s.track));
    }

    fn refresh_needs(&mut self) {
        self.needs.clear();
        for stream in self.streams.values() {
            if stream.wants_levels(self.now, &self.clock) {
                self.needs.extend(stream.matcher.sessions());
            }
        }
        self.needs.sort_unstable();
        self.needs.dedup();
    }
}
