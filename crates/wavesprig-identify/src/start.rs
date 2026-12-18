//! 启动对照：位置为零的首块须与活动通知吻合，且没有其他可能来源同时吻合。
//! 稍后枚举时该会话仍活动，且可能属于该应用并在运行的流只有这一条，才收窄候选。
//!
//! 活动会话至少有一条运行流。引擎从 Start 后的下一周期起送数据，Stop 后约 20 ms 起送静音标志。
//! 核对窗口从枚举前的状态延迟算起，两端各留一个周期和抖动余量。读完整个窗口才裁决；
//! 带数据的块（含数字零）和缺失区间都算可能运行，已关闭的流也算。
//! 若真实流绕过分流点或只送静音标志，恰好同时启动的其他流仍可能被误认。

use std::collections::VecDeque;

use wavesprig_core::{App, Qpc, QpcFrequency};

use crate::attribution::Attribution;
use crate::snapshot::SessionId;

// 覆盖活动通知和枚举状态相对实际变化的延迟。
const LAG_MS: u64 = 30;
// 首块允许晚于下一周期的调度抖动。
const MARGIN_MS: u64 = 10;
// 等状态更新；此延迟加一个周期和余量须覆盖 LAG_MS，给竞争通知留足时间。
const VERIFY_AFTER_MS: u64 = 20;
// 候选可能继续收窄，有效期内每次枚举都可重试。
const EDGE_LIFE_MS: u64 = 2000;
const DEFAULT_PERIOD_MS: u64 = 10;

#[derive(Clone, Copy)]
struct Clock {
    lag: u64,
    margin: u64,
    after: u64,
    life: u64,
}

impl Clock {
    fn matches(self, by: u64, at: u64, duration: u64) -> bool {
        by.saturating_sub(self.lag) <= at && at <= by + duration + self.margin
    }

    fn scan_at<'a>(self, by: u64, tracks: impl Iterator<Item = &'a Track>) -> Option<u64> {
        tracks
            .filter_map(|t| t.launch)
            .filter(|&(at, duration)| self.matches(by, at, duration))
            .map(|(at, _)| at.max(by) + self.after)
            .max()
    }
}

pub(crate) struct Track {
    opened: u64,
    // 只有从位置零开始观察的流才有启动时刻。
    launch: Option<(u64, u64)>,
    // 按时间排序、互不相交的可能运行区间。
    running: VecDeque<(u64, u64)>,
    end: Option<u64>,
    gap: bool,
}

impl Track {
    pub(crate) fn new(opened: u64) -> Self {
        Self {
            opened,
            launch: None,
            running: VecDeque::new(),
            end: None,
            gap: false,
        }
    }

    fn block(&mut self, at: u64, duration: u64, position: u64, data: bool) {
        match self.end {
            None if position == 0 => self.launch = Some((at, duration)),
            None => self.mark(self.opened.min(at), at, 0),
            Some(end) if self.gap => self.mark(end.min(at), at, 0),
            Some(_) => {}
        }
        self.gap = false;
        self.end = Some(at + duration);
        if data {
            self.mark(at, at + duration, duration / 2);
        }
    }

    pub(crate) fn gap(&mut self) {
        self.gap = true;
    }

    fn mark(&mut self, from: u64, to: u64, slack: u64) {
        match self.running.back_mut() {
            Some(last) if from <= last.1 + slack => last.1 = last.1.max(to),
            _ => self.running.push_back((from, to)),
        }
    }

    fn running_in(&self, from: u64, to: u64) -> bool {
        self.running
            .iter()
            .rev()
            .take_while(|&&(_, end)| end >= from)
            .any(|&(start, _)| start <= to)
    }

    fn forget(&mut self, before: u64) {
        while self.running.front().is_some_and(|&(_, end)| end < before) {
            self.running.pop_front();
        }
    }
}

struct Edge {
    session: SessionId,
    // 未知来源只能阻止其他应用认领。
    app: Option<App>,
    by: u64,
    scanned: bool,
    done: bool,
}

pub(crate) struct Reading<'a> {
    pub(crate) started: u64,
    pub(crate) finished: u64,
    pub(crate) active: &'a [SessionId],
}

pub(crate) struct Starts {
    clock: Clock,
    period: u64,
    edges: Vec<Edge>,
    closed: Vec<(Track, Attribution)>,
}

impl Starts {
    pub(crate) fn new(frequency: QpcFrequency) -> Self {
        let ms = |ms: u64| Qpc::from_nanos(ms * 1_000_000, frequency).ticks().max(1);
        Self {
            clock: Clock {
                lag: ms(LAG_MS),
                margin: ms(MARGIN_MS),
                after: ms(VERIFY_AFTER_MS),
                life: ms(EDGE_LIFE_MS),
            },
            period: ms(DEFAULT_PERIOD_MS),
            edges: Vec::new(),
            closed: Vec::new(),
        }
    }

    pub(crate) fn block(
        &mut self,
        track: &mut Track,
        at: u64,
        duration: u64,
        position: u64,
        data: bool,
    ) {
        self.period = self.period.max(duration);
        track.block(at, duration, position, data);
    }

    pub(crate) fn closed(&mut self, track: Track, attribution: Attribution) {
        if !track.running.is_empty() {
            self.closed.push((track, attribution));
        }
    }

    pub(crate) fn activated(&mut self, session: SessionId, app: Option<App>, by: u64) {
        self.edges.push(Edge {
            session,
            app,
            by,
            scanned: false,
            done: false,
        });
    }

    pub(crate) fn scanned<'a>(
        &mut self,
        started: u64,
        tracks: &(impl Iterator<Item = &'a Track> + Clone),
    ) {
        let clock = self.clock;
        for edge in self.edges.iter_mut().filter(|e| !e.scanned) {
            edge.scanned = clock
                .scan_at(edge.by, tracks.clone())
                .is_some_and(|at| at <= started);
        }
    }

    // 每个通知最多触发一次提前枚举，之后按正常周期核对。
    pub(crate) fn scan_due<'a>(
        &self,
        tracks: &(impl Iterator<Item = &'a Track> + Clone),
    ) -> Option<u64> {
        self.edges
            .iter()
            .filter(|e| e.app.is_some() && !e.scanned && !e.done)
            .filter_map(|e| self.clock.scan_at(e.by, tracks.clone()))
            .min()
    }

    pub(crate) fn waiting(&self, started: u64) -> bool {
        self.edges
            .iter()
            .any(|e| e.app.is_some() && !e.done && started <= e.by + self.clock.life)
    }

    pub(crate) fn until(&self, finished: u64) -> u64 {
        finished + self.period + self.clock.margin
    }

    pub(crate) fn check<'a, K: Copy + 'a>(
        &mut self,
        reading: &Reading<'_>,
        open: impl Iterator<Item = (K, &'a Track, &'a Attribution)> + Clone,
        adopted: &mut Vec<(K, App)>,
    ) {
        let clock = self.clock;
        let from = reading
            .started
            .saturating_sub(clock.lag + self.period + clock.margin);
        let to = self.until(reading.finished);
        let streams = open
            .map(|(key, track, attribution)| (Some(key), track, attribution))
            .chain(self.closed.iter().map(|(t, a)| (None, t, a)));
        #[expect(
            clippy::indexing_slicing,
            reason = "竞争检查需借用全部通知，循环只改 done 标志，不改变长度"
        )]
        for i in 0..self.edges.len() {
            let edge = &self.edges[i];
            let Some(app) = edge.app.as_ref().filter(|_| {
                !edge.done
                    && reading.started <= edge.by + clock.life
                    && reading.active.contains(&edge.session)
            }) else {
                continue;
            };
            let mut running = streams
                .clone()
                .filter(|(_, t, a)| t.running_in(from, to) && a.may_belong_to(Some(app)));
            let (Some((Some(key), track, attribution)), None) = (running.next(), running.next())
            else {
                continue;
            };
            let Some((at, duration)) = track.launch.filter(|&(at, duration)| {
                clock.matches(edge.by, at, duration)
                    && at.max(edge.by) + clock.after <= reading.started
            }) else {
                continue;
            };
            let rival = self.edges.iter().any(|e| {
                e.app.as_ref() != Some(app)
                    && clock.matches(e.by, at, duration)
                    && attribution.may_belong_to(e.app.as_ref())
            });
            if !rival {
                adopted.push((key, app.clone()));
                self.edges[i].done = true;
            }
        }
    }

    // 过期通知仍可能与有效通知竞争，须多保留一个有效期。
    pub(crate) fn forget<'a>(&mut self, horizon: u64, open: impl Iterator<Item = &'a mut Track>) {
        let life = self.clock.life;
        self.edges.retain(|e| e.by + 2 * life > horizon);
        let before = horizon.saturating_sub(life);
        for track in open {
            track.forget(before);
        }
        self.closed.retain_mut(|(t, _)| {
            t.forget(before);
            !t.running.is_empty()
        });
    }
}
