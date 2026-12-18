//! 流与会话按帧比较对数峰值，搜索固定时移。流响而会话近乎无声时否决该候选；
//! Pearson 相关只统计双方出声的帧，避免同步停顿造成高分。
//! 平滑包络按自相关折算有效样本数。窗口前后半段取较低分，避免一次共同突发声主导。
//! 连续两窗同一候选明显领先且时移相近才推测；对手胜出或连续两窗失去支持则撤回。
//! 起伏不足或有候选缺测时不计票，也不撤回。

use std::collections::HashMap;

use wavesprig_core::App;

use crate::attribution::Candidates;
use crate::snapshot::{Session, SessionId, SessionState};

pub(crate) const FRAME_MS: u64 = 20;
// 会话电平相对流可滞后 0～200 ms。
const LAGS: usize = 11;
// 须覆盖最大时移、处理延迟和读取抖动。
const RING: usize = 64;
// 给迟到的块与电平采样留出时间。
pub(crate) const SETTLE_FRAMES: u64 = 6;
// 电平采样可能跳过设备周期，取相邻两帧的峰值。
const HOLD_FRAMES: u64 = 2;
const HALF_EFFECTIVE: f64 = 20.0;
// 每半窗累计 1～10 s 的出声帧。
const MIN_HALF_FRAMES: u32 = 50;
const MAX_HALF_FRAMES: u32 = 500;
const MIN_COVERAGE: f64 = 0.6;
const MIN_PAIRS: u32 = 25;

const FLOOR_DB: f32 = -90.0;
const AUDIBLE_DB: f32 = -80.0;
const SILENT_DB: f32 = FLOOR_DB + 1.0;
const MIN_STREAM_STD_DB: f64 = 3.0;
const MIN_SESSION_STD_DB: f64 = 1.0;
const LOUD_DB: f32 = -50.0;
const MAX_SILENT_RATIO: f64 = 0.1;

const ENTER_R: f64 = 0.55;
const ENTER_MARGIN: f64 = 0.25;
const KEEP_R: f64 = 0.35;
const KEEP_MARGIN: f64 = 0.1;
const ENTER_VOTES: u32 = 2;
const DROP_MISSES: u32 = 2;
const LAG_TOLERANCE: usize = 2;

pub(crate) fn to_db(peak: f32) -> f32 {
    if peak.is_nan() || peak <= 0.0 {
        FLOOR_DB
    } else {
        (20.0 * peak.log10()).max(FLOOR_DB)
    }
}

#[derive(Clone, Copy)]
struct Slot {
    frame: u64,
    db: f32,
}

const EMPTY: Slot = Slot {
    frame: u64::MAX,
    db: FLOOR_DB,
};

pub(crate) struct FrameRing(Box<[Slot; RING]>);

impl Default for FrameRing {
    fn default() -> Self {
        Self(Box::new([EMPTY; RING]))
    }
}

#[expect(
    clippy::indexing_slicing,
    reason = "读写槽位均由帧号对固定环长 RING 取余得到"
)]
impl FrameRing {
    pub(crate) fn put(&mut self, frame: u64, db: f32) {
        let slot = &mut self.0[(frame % RING as u64) as usize];
        if slot.frame == frame {
            slot.db = slot.db.max(db);
        } else if slot.frame == u64::MAX || slot.frame < frame {
            *slot = Slot { frame, db };
        }
    }

    fn get(&self, frame: u64) -> Option<f32> {
        let slot = self.0[(frame % RING as u64) as usize];
        (slot.frame == frame).then_some(slot.db)
    }

    fn held(&self, frame: u64) -> Option<f32> {
        (0..HOLD_FRAMES.min(frame + 1))
            .filter_map(|back| self.get(frame - back))
            .reduce(f32::max)
    }
}

#[derive(Clone, Copy, Default)]
struct Pairs {
    n: u32,
    sx: f64,
    sy: f64,
    sxx: f64,
    syy: f64,
    sxy: f64,
    loud: u32,
    silent: u32,
}

impl Pairs {
    fn add(&mut self, x: f32, y: f32) {
        let silent = y <= SILENT_DB;
        if x >= LOUD_DB {
            self.loud += 1;
            self.silent += u32::from(silent);
        }
        if silent {
            return;
        }
        let (x64, y64) = (f64::from(x), f64::from(y));
        self.n += 1;
        self.sx += x64;
        self.sy += y64;
        self.sxx += x64 * x64;
        self.syy += y64 * y64;
        self.sxy += x64 * y64;
    }

    fn correlation(&self, min_pairs: u32) -> f64 {
        let n = f64::from(self.n);
        let var_x = (n * self.sxx - self.sx * self.sx).max(0.0);
        let var_y = (n * self.syy - self.sy * self.sy).max(0.0);
        let min = |std: f64| (n * std).powi(2);
        if self.n < min_pairs || var_x < min(MIN_STREAM_STD_DB) || var_y < min(MIN_SESSION_STD_DB) {
            return 0.0;
        }
        (n * self.sxy - self.sx * self.sy) / (var_x * var_y).sqrt()
    }
}

type Halves = [Pairs; 2];

fn score(halves: &Halves, min_pairs: [u32; 2]) -> Option<f64> {
    let loud = halves[0].loud + halves[1].loud;
    let silent = halves[0].silent + halves[1].silent;
    if f64::from(silent) > MAX_SILENT_RATIO * f64::from(loud) {
        return None;
    }
    Some(
        halves[0]
            .correlation(min_pairs[0])
            .min(halves[1].correlation(min_pairs[1])),
    )
}

#[derive(Clone, Copy, Default)]
struct Moments {
    n: u32,
    sx: f64,
    sxx: f64,
    adjacent: u32,
    s0: f64,
    s1: f64,
    s01: f64,
}

impl Moments {
    fn add(&mut self, x: f32, previous: Option<f32>) {
        let x = f64::from(x);
        self.n += 1;
        self.sx += x;
        self.sxx += x * x;
        if let Some(p) = previous.map(f64::from) {
            self.adjacent += 1;
            self.s0 += p;
            self.s1 += x;
            self.s01 += p * x;
        }
    }

    fn variance(&self) -> f64 {
        let n = f64::from(self.n.max(1));
        (self.sxx / n - (self.sx / n).powi(2)).max(0.0)
    }

    /// 按 AR(1) 近似的有效样本数。
    fn effective(&self) -> f64 {
        let variance = self.variance();
        if self.adjacent < 2 || variance <= 0.0 {
            return 0.0;
        }
        let m = f64::from(self.adjacent);
        let rho = ((self.s01 / m - self.s0 / m * (self.s1 / m)) / variance).clamp(0.0, 0.99);
        let rho2 = rho * rho;
        f64::from(self.n) * (1.0 - rho2) / (1.0 + rho2)
    }

    fn complete(&self) -> bool {
        self.n >= MAX_HALF_FRAMES || self.n >= MIN_HALF_FRAMES && self.effective() >= HALF_EFFECTIVE
    }

    fn usable(&self) -> Option<u32> {
        (self.effective() >= HALF_EFFECTIVE && self.variance() >= MIN_STREAM_STD_DB.powi(2))
            .then(|| MIN_PAIRS.max(self.n / 3))
    }
}

struct Target {
    app: Option<App>,
    sessions: Vec<SessionId>,
    coverage: u32,
    lags: [Halves; LAGS],
}

impl Target {
    fn new(app: Option<App>) -> Self {
        Self {
            app,
            sessions: Vec::new(),
            coverage: 0,
            lags: [Halves::default(); LAGS],
        }
    }

    fn level(&self, frame: u64, levels: &HashMap<SessionId, FrameRing>) -> Option<f32> {
        self.sessions
            .iter()
            .filter_map(|id| levels.get(id)?.held(frame))
            .reduce(f32::max)
    }

    fn best(&self, min_pairs: [u32; 2]) -> Option<(f64, usize)> {
        self.lags
            .iter()
            .enumerate()
            .filter_map(|(lag, halves)| Some((score(halves, min_pairs)?, lag)))
            .max_by(|a, b| a.0.total_cmp(&b.0))
    }
}

struct Ranking {
    best: usize,
    lag: usize,
    r: f64,
    runner_up: f64,
}

struct Streak {
    app: Option<App>,
    lag: usize,
    votes: u32,
}

#[derive(Default)]
pub(crate) struct Matcher {
    envelope: FrameRing,
    next: Option<u64>,
    half: usize,
    stream: [Moments; 2],
    previous: Option<(u64, f32)>,
    targets: Vec<Target>,
    streak: Option<Streak>,
    misses: u32,
}

impl Matcher {
    pub(crate) fn push(&mut self, frame: u64, db: f32) {
        self.envelope.put(frame, db);
        self.next.get_or_insert(frame);
    }

    pub(crate) fn sessions(&self) -> impl Iterator<Item = SessionId> + '_ {
        self.targets.iter().flat_map(|t| t.sessions.iter().copied())
    }

    // 候选收窄时保留剩余候选的累计量。
    pub(crate) fn sync(&mut self, candidates: &Candidates, sessions: &[Session]) {
        let Candidates::Among { apps, unidentified } = candidates else {
            self.targets.clear();
            return;
        };
        self.targets.retain(|t| match &t.app {
            Some(app) => apps.contains(app),
            None => *unidentified,
        });
        let wanted = apps.iter().map(Some).chain(unidentified.then_some(None));
        for app in wanted {
            if !self.targets.iter().any(|t| t.app.as_ref() == app) {
                self.targets.push(Target::new(app.cloned()));
            }
        }
        for target in &mut self.targets {
            target.sessions.clear();
            target.sessions.extend(
                sessions
                    .iter()
                    .filter(|s| s.state != SessionState::Expired && s.app == target.app)
                    .map(|s| s.id),
            );
        }
        if self
            .streak
            .as_ref()
            .is_some_and(|s| !self.targets.iter().any(|t| t.app == s.app))
        {
            self.streak = None;
        }
    }

    pub(crate) fn idle(&mut self, until: u64) {
        self.next = self.next.map(|next| next.max(until));
        self.reset_window();
        self.streak = None;
        self.misses = 0;
    }

    pub(crate) fn process(
        &mut self,
        until: u64,
        levels: &HashMap<SessionId, FrameRing>,
        guess: &mut Option<App>,
    ) {
        let Some(next) = self.next else {
            return;
        };
        let oldest = until.saturating_sub((RING - LAGS - HOLD_FRAMES as usize) as u64);
        for frame in next.max(oldest)..until {
            self.frame(frame, levels, guess);
        }
        self.next = Some(next.max(until));
    }

    #[expect(
        clippy::indexing_slicing,
        reason = "half 只在 0 和 1 之间切换，流和候选各有前后两个半窗"
    )]
    fn frame(
        &mut self,
        frame: u64,
        levels: &HashMap<SessionId, FrameRing>,
        guess: &mut Option<App>,
    ) {
        let Some(x) = self.envelope.held(frame).filter(|&x| x >= AUDIBLE_DB) else {
            return;
        };
        let half = self.half;
        let previous = self
            .previous
            .filter(|&(f, _)| f + 1 == frame)
            .map(|(_, x)| x);
        self.stream[half].add(x, previous);
        self.previous = Some((frame, x));
        let delayed: [_; LAGS] = std::array::from_fn(|lag| {
            frame
                .checked_sub(lag as u64)
                .and_then(|f| self.envelope.held(f))
                .filter(|&x| x >= AUDIBLE_DB)
        });
        for target in &mut self.targets {
            let Some(y) = target.level(frame, levels) else {
                continue;
            };
            target.coverage += 1;
            for (halves, &x) in target.lags.iter_mut().zip(&delayed) {
                if let Some(x) = x {
                    halves[half].add(x, y);
                }
            }
        }
        if !self.stream[half].complete() {
            return;
        }
        if half == 0 {
            self.half = 1;
            self.previous = None;
        } else {
            let verdict = self.evaluate();
            self.reset_window();
            if let Some(ranking) = verdict {
                self.conclude(&ranking, guess);
            }
        }
    }

    fn reset_window(&mut self) {
        self.half = 0;
        self.stream = [Moments::default(); 2];
        self.previous = None;
        for target in &mut self.targets {
            target.coverage = 0;
            target.lags = [Halves::default(); LAGS];
        }
    }

    fn evaluate(&self) -> Option<Ranking> {
        let first = self.stream[0].usable()?;
        let second = self.stream[1].usable()?;
        if self.targets.len() < 2 {
            return None;
        }
        let frames = f64::from(self.stream[0].n + self.stream[1].n);
        let mut best: Option<(usize, usize, f64)> = None;
        let mut runner_up = f64::NEG_INFINITY;
        for (i, target) in self.targets.iter().enumerate() {
            if f64::from(target.coverage) < MIN_COVERAGE * frames {
                return None;
            }
            let (r, lag) = target.best([first, second]).unwrap_or((0.0, 0));
            match best {
                Some((_, _, top)) if r <= top => runner_up = runner_up.max(r),
                _ => {
                    runner_up = runner_up.max(best.map_or(f64::NEG_INFINITY, |b| b.2));
                    best = Some((i, lag, r));
                }
            }
        }
        let (best, lag, r) = best?;
        Some(Ranking {
            best,
            lag,
            r,
            runner_up,
        })
    }

    fn conclude(&mut self, ranking: &Ranking, guess: &mut Option<App>) {
        let &Ranking {
            best,
            lag,
            r,
            runner_up,
        } = ranking;
        #[expect(
            clippy::indexing_slicing,
            reason = "best 来自 evaluate 对 targets 的枚举，重置窗口不改变候选列表"
        )]
        let app = &self.targets[best].app;
        let enter = r >= ENTER_R && r - runner_up >= ENTER_MARGIN;
        let keep = r >= KEEP_R && r - runner_up >= KEEP_MARGIN;
        if let Some(current) = guess {
            if app.as_ref() == Some(current) && keep {
                self.misses = 0;
                return;
            }
            if app.as_ref() != Some(current) && enter {
                *guess = None;
                self.misses = 0;
                self.streak = Some(Streak {
                    app: app.clone(),
                    lag,
                    votes: 1,
                });
                return;
            }
            self.misses += 1;
            if self.misses >= DROP_MISSES {
                *guess = None;
                self.misses = 0;
                self.streak = None;
            }
            return;
        }
        if !enter {
            self.streak = None;
            return;
        }
        let votes = match &self.streak {
            Some(s) if s.app == *app && s.lag.abs_diff(lag) <= LAG_TOLERANCE => s.votes + 1,
            _ => 1,
        };
        self.streak = Some(Streak {
            app: app.clone(),
            lag,
            votes,
        });
        if votes >= ENTER_VOTES && app.is_some() {
            guess.clone_from(app);
            self.misses = 0;
        }
    }
}
