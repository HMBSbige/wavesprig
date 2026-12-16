//! 固定场景用毫秒；属性模型用微秒，独立核对每次启动归属和无歧义时的确认期限。

mod common;

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use common::*;
use proptest::prelude::*;
use wavesprig_core::{App, Qpc};
use wavesprig_identify::{
    Candidates, ConfirmedBy, Identifier, Session, SessionActivated, SessionId, SessionState,
    Snapshot, Status,
};

use SessionState::{Active, Inactive};

fn started_by(status: Status<'_>) -> Option<&App> {
    match status {
        Status::Confirmed {
            app,
            by: ConfirmedBy::Start,
        } => Some(app),
        _ => None,
    }
}

struct Sim {
    id: Identifier<u32>,
    t: u64,
    feeds: Vec<Feed>,
    sessions: Vec<Session>,
    listed: usize,
    scans: Vec<u64>,
}

struct Feed {
    key: u32,
    next: u64,
    position: u64,
    quiet: Vec<(u64, u64)>,
    lost: Vec<(u64, u64)>,
    gap: bool,
}

const GAME: u64 = 1;

impl Sim {
    fn new() -> Self {
        Self {
            id: Identifier::new(FREQUENCY),
            t: 0,
            feeds: Vec::new(),
            sessions: Vec::new(),
            listed: 0,
            scans: Vec::new(),
        }
    }

    fn run(&mut self, until: u64) {
        while self.t < until {
            self.t += 1;
            for f in &mut self.feeds {
                while f.next + 2 <= self.t {
                    let (at, position) = (f.next, f.position);
                    f.next += 10;
                    f.position += 480;
                    let within =
                        |spans: &[(u64, u64)]| spans.iter().any(|&(a, b)| a <= at && at < b);
                    if within(&f.lost) {
                        f.gap = true;
                        continue;
                    }
                    if std::mem::take(&mut f.gap) {
                        self.id.gap(f.key);
                    }
                    let peak = (!within(&f.quiet)).then_some(0.5);
                    self.id.block(f.key, ms(at), ms(10), position, peak);
                }
            }
            self.id.advance(ms(self.t));
            if self.id.scan_due().is_some_and(|due| due <= ms(self.t)) {
                self.scan();
            }
        }
    }

    fn create(&mut self, id: u64, name: Option<&str>) {
        self.sessions.push(session(id, name.map(app), Inactive));
    }

    fn set(&mut self, session: u64, state: SessionState) {
        self.sessions
            .iter_mut()
            .find(|s| s.id == SessionId::new(session))
            .unwrap()
            .state = state;
    }

    fn activate(&mut self, session: u64, at: u64) {
        self.run(at);
        self.set(session, Active);
        self.notify(session, at);
    }

    fn notify(&mut self, session: u64, at: u64) {
        self.run(at);
        self.id.session_activated(SessionActivated {
            id: SessionId::new(session),
            at: ms(at),
        });
    }

    fn deactivate(&mut self, session: u64, at: u64) {
        self.run(at);
        self.set(session, Inactive);
    }

    fn scan(&mut self) {
        let t = self.t;
        self.id.snapshot(&snapshot(t, t + 1, self.sessions.clone()));
        if !self.scans.is_empty() {
            for s in &self.sessions[self.listed..] {
                if s.state == Active {
                    self.id.session_activated(SessionActivated {
                        id: s.id,
                        at: ms(t),
                    });
                }
            }
        }
        self.scans.push(t);
        self.listed = self.sessions.len();
    }

    fn scan_at(&mut self, at: u64) {
        self.run(at);
        self.scan();
    }

    fn stream(&mut self, key: u32, opened: u64, first: u64, position: u64) {
        self.run(opened);
        self.id.stream_opened(key, ms(opened));
        self.feeds.push(Feed {
            key,
            next: first,
            position,
            quiet: Vec::new(),
            lost: Vec::new(),
            gap: false,
        });
    }

    fn feed(&mut self, key: u32) -> &mut Feed {
        self.feeds.iter_mut().find(|f| f.key == key).unwrap()
    }

    fn close(&mut self, key: u32, at: u64) {
        self.run(at);
        self.feeds.retain(|f| f.key != key);
        self.id.stream_closed(key);
    }

    fn status(&self, key: u32) -> Status<'_> {
        self.id.attribution(key).unwrap().status()
    }

    fn until_started(&mut self, key: u32, limit: u64) -> Option<u64> {
        (self.t + 1..=limit).find(|&t| {
            self.run(t);
            started_by(self.status(key)).is_some()
        })
    }

    fn assert_none_started(&mut self, keys: &[u32], until: u64) {
        while self.t < until {
            self.run(self.t + 1);
            for &key in keys {
                assert_eq!(
                    started_by(self.status(key)),
                    None,
                    "stream {key} at {}",
                    self.t
                );
            }
        }
    }
}

fn game_running() -> Sim {
    let mut sim = Sim::new();
    sim.create(GAME, Some("game.exe"));
    sim.set(GAME, Active);
    sim.stream(1, 5, 10, 0);
    for at in (100..=1900).step_by(200) {
        sim.scan_at(at);
    }
    sim
}

const DISCORD: u64 = 2;

fn list_discord(sim: &mut Sim) {
    sim.run(2005);
    sim.create(DISCORD, Some("discord.exe"));
    sim.scan();
}

fn discord_starts(sim: &mut Sim, with_stream: bool) {
    list_discord(sim);
    if with_stream {
        sim.stream(2, 2030, 2041, 0);
    }
    sim.activate(DISCORD, 2040);
}

#[test]
fn a_new_app_starting_alone_is_confirmed_within_50_ms() {
    let mut sim = game_running();
    discord_starts(&mut sim, true);
    let confirmed = sim.until_started(2, 2300).expect("未确认");
    assert!(confirmed <= 2041 + 50, "{confirmed}");
    assert_eq!(started_by(sim.status(2)), Some(&app("discord.exe")));
    assert_eq!(sim.scans.last(), Some(&2061));
    assert_eq!(sim.id.due(), None);
    assert_eq!(sim.id.scan_due(), None);
}

#[test]
fn an_active_app_opening_another_stream_at_that_moment_makes_it_ambiguous() {
    let mut sim = game_running();
    sim.stream(3, 2035, 2045, 0);
    discord_starts(&mut sim, true);
    for at in (2200..4400).step_by(200) {
        sim.scan_at(at);
    }
    sim.assert_none_started(&[2, 3], 4500);
}

#[test]
fn new_apps_starting_together_get_no_evidence() {
    let mut sim = game_running();
    sim.run(2005);
    sim.create(DISCORD, Some("discord.exe"));
    sim.create(3, Some("chrome.exe"));
    sim.scan();
    sim.stream(2, 2030, 2041, 0);
    sim.stream(3, 2032, 2052, 0);
    sim.activate(DISCORD, 2040);
    sim.activate(3, 2049);
    for at in (2200..4400).step_by(200) {
        sim.scan_at(at);
    }
    sim.assert_none_started(&[2, 3], 4500);
}

#[test]
fn a_competing_activation_blocks_even_when_unidentified() {
    for other in [Some("player.exe"), None] {
        let mut sim = game_running();
        sim.create(4, other);
        discord_starts(&mut sim, true);
        sim.activate(4, 2043);
        for at in (2200..4400).step_by(200) {
            sim.scan_at(at);
        }
        sim.assert_none_started(&[2], 4500);
    }
}

#[test]
fn delayed_lost_or_repeated_notifications_never_mislead() {
    for at in [2240, 2600] {
        let mut sim = game_running();
        list_discord(&mut sim);
        sim.stream(2, 2030, 2041, 0);
        sim.set(DISCORD, Active);
        sim.stream(3, at - 5, at + 1, 0);
        sim.notify(DISCORD, at);
        sim.assert_none_started(&[2, 3], at + 400);
    }

    let mut sim = game_running();
    list_discord(&mut sim);
    sim.stream(2, 2030, 2041, 0);
    sim.set(DISCORD, Active);
    sim.scan_at(2100);
    sim.notify(DISCORD, 2140);
    sim.assert_none_started(&[2], 2500);

    let mut sim = game_running();
    discord_starts(&mut sim, true);
    sim.notify(DISCORD, 2041);
    assert!(sim.until_started(2, 2300).is_some());
}

#[test]
fn streams_seen_midway_hide_their_start() {
    let mut sim = game_running();
    list_discord(&mut sim);
    sim.stream(3, 2035, 2041, 0);
    sim.stream(2, 2030, 2061, 960);
    sim.activate(DISCORD, 2040);
    sim.assert_none_started(&[2, 3], 2600);
}

// 恢复播放期间的带数据块全部丢失，下一块只有静音标志。
#[test]
fn lost_blocks_count_as_running() {
    let mut sim = existing_apps();
    sim.stream(2, 1950, 1960, 0);
    sim.feed(2).quiet.extend([(1960, 4000), (4030, u64::MAX)]);
    sim.feed(2).lost.push((3980, 4030));
    sim.stream(3, 3995, 4001, 0);
    sim.activate(VOICE, 4000);
    sim.assert_none_started(&[2, 3], 4300);
}

#[test]
fn a_new_session_already_active_when_listed_still_counts() {
    for at in [2060, 2100] {
        let mut sim = game_running();
        sim.stream(2, 2030, 2041, 0);
        sim.create(DISCORD, Some("discord.exe"));
        sim.set(DISCORD, Active);
        sim.scan_at(at);
        if at == 2060 {
            assert!(sim.until_started(2, 2111).is_some());
        } else {
            sim.assert_none_started(&[2], 2500);
        }
    }
}

#[test]
fn exclusion_still_applies_and_the_user_wins() {
    let mut sim = game_running();
    discord_starts(&mut sim, true);
    sim.until_started(2, 2300).expect("未确认");
    sim.set(DISCORD, Inactive);
    for at in [2400, 2700, 3000] {
        sim.scan_at(at);
    }
    sim.run(3200);
    let attribution = sim.id.attribution(2).unwrap();
    assert!(attribution.candidates().is_contradicted());
    assert_eq!(attribution.status(), Status::Unknown);
    sim.id.confirm(2, Some(app("discord.exe")));
    assert_eq!(
        sim.status(2),
        Status::Confirmed {
            app: &app("discord.exe"),
            by: ConfirmedBy::User
        }
    );
}

const VOICE: u64 = 2;
const DING: u64 = 3;
const PLAYER: u64 = 4;

// 中途附着，流 1 已归属 game，流 9 暂停但仍打开。
fn existing_apps() -> Sim {
    let mut sim = Sim::new();
    sim.create(GAME, Some("game.exe"));
    sim.set(GAME, Active);
    sim.create(VOICE, Some("voice.exe"));
    sim.sessions
        .push(session(DING, Some(App::SystemSounds), Inactive));
    sim.create(PLAYER, Some("MusicPlayer2.exe"));
    sim.stream(1, 0, 3, 4800);
    sim.stream(9, 0, 4, 9600);
    sim.feed(9).quiet.push((0, u64::MAX));
    for at in (100..=1900).step_by(200) {
        sim.scan_at(at);
    }
    sim
}

fn plays(sim: &mut Sim, session: u64, key: u32, at: u64) {
    sim.stream(key, at - 10, at + 1, 0);
    sim.activate(session, at);
}

#[test]
fn an_existing_app_playing_again_is_confirmed() {
    let mut sim = existing_apps();
    plays(&mut sim, VOICE, 2, 2040);
    let confirmed = sim.until_started(2, 2300).expect("未确认");
    assert!(confirmed <= 2041 + 50, "{confirmed}");
    assert_eq!(started_by(sim.status(2)), Some(&app("voice.exe")));

    sim.deactivate(VOICE, 2600);
    sim.close(2, 2603);
    plays(&mut sim, VOICE, 4, 4140);
    sim.until_started(4, 4400).expect("未确认");
    assert_eq!(started_by(sim.status(4)), Some(&app("voice.exe")));

    plays(&mut sim, DING, 5, 5040);
    sim.until_started(5, 5300).expect("未确认");
    assert_eq!(started_by(sim.status(5)), Some(&App::SystemSounds));
}

#[test]
fn a_stream_swapped_within_tens_of_ms_is_confirmed() {
    let mut sim = existing_apps();
    plays(&mut sim, VOICE, 2, 2040);
    sim.until_started(2, 2300).expect("未确认");
    sim.deactivate(VOICE, 2600);
    sim.close(2, 2602);
    plays(&mut sim, VOICE, 4, 2640);
    let confirmed = sim.until_started(4, 2900).expect("未确认");
    assert!(confirmed <= 2641 + 50, "{confirmed}");
}

#[test]
fn a_stream_kept_open_after_stop_blocks_only_until_its_tail_passes() {
    let mut sim = existing_apps();
    plays(&mut sim, VOICE, 2, 2040);
    sim.until_started(2, 2300).expect("未确认");
    sim.deactivate(VOICE, 2600);
    sim.feed(2).quiet.push((2620, u64::MAX));
    plays(&mut sim, VOICE, 4, 2640);
    sim.run(2700);
    assert_eq!(started_by(sim.status(4)), None);
    sim.scan_at(2800);
    let confirmed = sim.until_started(4, 2900).expect("未确认");
    assert!(confirmed <= 2801 + 20, "{confirmed}");
}

#[test]
fn streams_of_unknown_origin_block_until_they_are_known() {
    let mut sim = Sim::new();
    sim.create(GAME, Some("game.exe"));
    sim.set(GAME, Active);
    sim.create(VOICE, Some("voice.exe"));
    sim.stream(1, 0, 3, 4800);
    sim.scan_at(100);
    plays(&mut sim, VOICE, 2, 1040);
    for at in [1200, 1400] {
        sim.scan_at(at);
    }
    sim.assert_none_started(&[1, 2], 1500);
    sim.id.confirm(1, Some(app("game.exe")));
    sim.scan_at(1600);
    sim.until_started(2, 1650).expect("未确认");
    assert_eq!(started_by(sim.status(2)), Some(&app("voice.exe")));
}

#[test]
fn resuming_a_paused_stream_proves_nothing() {
    let mut sim = existing_apps();
    plays(&mut sim, VOICE, 2, 2040);
    sim.until_started(2, 2300).expect("未确认");
    sim.deactivate(VOICE, 2600);
    sim.feed(2).quiet.push((2620, 4000));
    sim.stream(3, 3995, 4001, 0);
    sim.activate(VOICE, 4000);
    sim.assert_none_started(&[3], 4500);
}

// 公认的反例：discord 绕过分流点，game 同时打开的流被判给 discord。
#[test]
fn known_counterexample_a_start_outside_the_tap_point() {
    let mut sim = game_running();
    sim.stream(3, 2035, 2041, 0);
    discord_starts(&mut sim, false);
    sim.run(2400);
    assert_eq!(started_by(sim.status(3)), Some(&app("discord.exe")));
}

// 公认的反例：voice 恢复后只送静音标志，game 同时打开的流被判给 voice。
#[test]
fn known_counterexample_a_resumed_stream_with_only_silent_data() {
    let mut sim = existing_apps();
    sim.stream(2, 1950, 1960, 0);
    sim.feed(2).quiet.push((1960, u64::MAX));
    sim.stream(3, 3995, 4001, 0);
    sim.activate(VOICE, 4000);
    sim.run(4300);
    assert_eq!(started_by(sim.status(3)), Some(&app("voice.exe")));
}

#[test]
fn each_edge_asks_for_one_timely_scan() {
    let mut sim = existing_apps();
    sim.activate(DING, 2000);
    sim.run(2100);
    assert_eq!(sim.id.scan_due(), None);
    sim.stream(2, 2230, 2241, 0);
    sim.stream(3, 2240, 2245, 0);
    sim.notify(VOICE, 2240);
    sim.set(VOICE, Active);
    sim.run(2247);
    assert_eq!(sim.id.scan_due(), Some(ms(2265)));
    let before = sim.scans.len();
    sim.run(2400);
    assert_eq!(sim.scans[before..], [2265]);
    assert_eq!(sim.id.scan_due(), None);
    sim.close(3, 2500);
    sim.scan_at(2600);
    sim.until_started(2, 2700).expect("未确认");
    assert_eq!(sim.scans[before..], [2265, 2600]);
}

const MS: u64 = 1000;
const BLOCK: u64 = 10 * MS;
const TAIL: u64 = 20 * MS;
const IDLE: u64 = 390 * MS;
const RING: u64 = 500 * MS;
const L: u64 = 30 * MS;
const M: u64 = 10 * MS;
const G: u64 = 20 * MS;
const LIFE: u64 = 2000 * MS;
const STEP: u64 = 20 * MS;

fn us(t: u64) -> Qpc {
    Qpc::from_ticks(t * 10)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Data {
    Audio,
    Zero,
    Silent,
}

impl Data {
    fn peak(self) -> Option<f32> {
        match self {
            Self::Audio => Some(0.5),
            Self::Zero => Some(0.0),
            Self::Silent => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Run {
    start: u64,
    stop: u64,
    data: Data,
}

#[derive(Clone, Debug)]
struct Stream {
    session: usize,
    opened: u64,
    runs: Vec<Run>,
    close: u64,
    tap: bool,
    first_delay: u64,
    // 写者在流开头丢掉的块数。
    lost: u64,
}

impl Stream {
    fn running(&self, t: u64) -> bool {
        self.runs.iter().any(|r| r.start <= t && t < r.stop)
    }

    fn peak(&self, at: u64) -> Option<f32> {
        let run = self.runs.iter().rev().find(|r| r.start <= at)?;
        (at < run.stop + TAIL).then(|| run.data.peak()).flatten()
    }
}

#[derive(Clone, Debug)]
struct Sess {
    app: Option<App>,
    created: u64,
    registered: bool,
    created_delay: Option<u64>,
    // 按会话状态变化编号，None 表示通知丢失。
    delays: Vec<Option<u64>>,
    duplicate: Option<usize>,
}

struct Script {
    sessions: Vec<Sess>,
    streams: Vec<Stream>,
    observer: u64,
    stall: Option<(u64, u64)>,
    stale: bool,
    seed: u64,
    end: u64,
}

impl Script {
    fn transitions(&self, session: usize) -> Vec<(u64, SessionState)> {
        let mut edges: Vec<(u64, i32)> = self
            .streams
            .iter()
            .filter(|s| s.session == session)
            .flat_map(|s| s.runs.iter().flat_map(|r| [(r.start, 1), (r.stop, -1)]))
            .collect();
        edges.sort_unstable_by_key(|&(t, d)| (t, -d));
        let (mut count, mut out) = (0, Vec::new());
        for (t, d) in edges {
            let before = count;
            count += d;
            match (before, count) {
                (0, 1) => out.push((t, Active)),
                (1, 0) => out.push((t, Inactive)),
                _ => {}
            }
        }
        out
    }

    fn active_at(&self, session: usize, t: u64) -> bool {
        self.streams
            .iter()
            .any(|s| s.session == session && s.running(t))
    }
}

struct Scan {
    started: u64,
    finished: u64,
    active: Vec<(usize, u64)>,
}

impl Scan {
    fn until(&self) -> u64 {
        self.finished + BLOCK + M
    }

    fn window(&self) -> (u64, u64) {
        (self.started.saturating_sub(L + BLOCK + M), self.until())
    }

    // 返回读到活动状态所对应的真实时刻。
    fn active(&self, session: usize) -> Option<u64> {
        self.active
            .iter()
            .find_map(|&(id, t)| (id == session).then_some(t))
    }
}

struct Rise {
    session: usize,
    by: u64,
}

#[derive(Default)]
struct Seen {
    launch: Option<u64>,
    data: Vec<u64>,
    // 附着前和丢块时的不可见区间。
    blind: Vec<(u64, u64)>,
}

impl Seen {
    fn running_in(&self, from: u64, to: u64) -> bool {
        self.data.iter().any(|&a| a <= to && a + BLOCK >= from)
            || self.blind.iter().any(|&(a, b)| a <= to && from <= b)
    }

    fn last_data(&self, before: u64) -> Option<u64> {
        self.data.iter().rev().copied().find(|&a| a < before)
    }
}

struct Outcome {
    scans: Vec<Scan>,
    rises: Vec<Rise>,
    seen: Vec<Seen>,
    history: Vec<Vec<(u64, Candidates)>>,
    started: Vec<Option<(u64, App)>>,
}

#[derive(Default)]
struct Reader {
    attached: bool,
    closed: bool,
    next: usize,
    end: Option<u64>,
    gap: bool,
}

// 与观察线程一样，除周期唤醒外，通知、提前枚举和核对到期都会唤醒。
struct Model<'a> {
    script: &'a Script,
    blocks: Vec<Vec<(u64, Option<f32>)>>,
    id: Identifier<u32>,
    trace: Outcome,
    rng: Prng,
    notes: BinaryHeap<Reverse<(u64, usize)>>,
    created: Vec<u64>,
    listed: Vec<bool>,
    last_scan: Option<u64>,
    readers: Vec<Reader>,
}

impl<'a> Model<'a> {
    fn new(script: &'a Script) -> Self {
        let mut busy: Vec<(u64, u64)> = script
            .streams
            .iter()
            .flat_map(|s| s.runs.iter().map(|r| (r.start, r.stop + IDLE)))
            .collect();
        busy.sort_unstable();
        let blocks = script
            .streams
            .iter()
            .map(|s| {
                let Some(first) = s.runs.first().filter(|_| s.tap) else {
                    return Vec::new();
                };
                let mut i = 0;
                (0..)
                    .map(|n| first.start + s.first_delay + n * BLOCK)
                    .take_while(|&at| at < s.close)
                    .filter(|&at| {
                        while busy.get(i).is_some_and(|&(_, b)| b <= at) {
                            i += 1;
                        }
                        busy[i..]
                            .iter()
                            .take_while(|&&(a, _)| a <= at)
                            .any(|&(_, b)| at < b)
                    })
                    .map(|at| (at, s.peak(at)))
                    .collect()
            })
            .collect();
        let created = script
            .sessions
            .iter()
            .filter(|s| s.created > script.observer)
            .filter_map(|s| s.created_delay.map(|d| s.created + d))
            .collect();
        Self {
            script,
            blocks,
            id: Identifier::new(FREQUENCY),
            trace: Outcome {
                history: vec![Vec::new(); script.streams.len()],
                started: vec![None; script.streams.len()],
                scans: Vec::new(),
                rises: Vec::new(),
                seen: script.streams.iter().map(|_| Seen::default()).collect(),
            },
            rng: Prng::new(script.seed),
            notes: BinaryHeap::new(),
            created,
            listed: vec![false; script.sessions.len()],
            last_scan: None,
            readers: script.streams.iter().map(|_| Reader::default()).collect(),
        }
    }

    fn rise(&mut self, session: usize, by: u64) {
        self.id.session_activated(SessionActivated {
            id: SessionId::new(session as u64),
            at: us(by),
        });
        self.trace.rises.push(Rise { session, by });
    }

    fn notify(&mut self, upto: u64) {
        while let Some(&Reverse((at, session))) = self.notes.peek()
            && at <= upto
        {
            self.notes.pop();
            self.rise(session, at);
        }
    }

    fn stale(&mut self) -> u64 {
        let x = self.rng.unit();
        if !self.script.stale || x < 0.9 {
            self.rng.below(0, MS)
        } else if x < 0.99 {
            self.rng.below(MS, 15 * MS)
        } else {
            self.rng.below(15 * MS, L)
        }
    }

    fn register(&mut self, session: usize, at: u64) {
        let sess = &self.script.sessions[session];
        if !sess.registered {
            return;
        }
        for (n, (t, state)) in self.script.transitions(session).into_iter().enumerate() {
            if t <= at || state != Active {
                continue;
            }
            let Some(delay) = sess.delays.get(n).copied().unwrap_or(Some(300)) else {
                continue;
            };
            self.notes.push(Reverse((t + delay, session)));
            if sess.duplicate == Some(n) {
                self.notes.push(Reverse((t + delay + 200 * MS, session)));
            }
        }
    }

    fn scan(&mut self, t: u64) -> u64 {
        let script = self.script;
        let ids: Vec<usize> = (0..script.sessions.len())
            .filter(|&i| script.sessions[i].created <= t)
            .collect();
        let finished = t + 300 + 100 * ids.len() as u64;
        let first = self.last_scan.is_none();
        let mut sessions = Vec::new();
        let mut readings = Vec::new();
        let mut late = Vec::new();
        for (j, &i) in ids.iter().enumerate() {
            let read = t + 100 * (j as u64 + 1);
            let truth = read.saturating_sub(self.stale());
            let active = script.active_at(i, truth);
            sessions.push(session(
                i as u64,
                script.sessions[i].app.clone(),
                if active { Active } else { Inactive },
            ));
            if active {
                readings.push((i, truth));
            }
            if !self.listed[i] {
                self.listed[i] = true;
                self.register(i, truth);
                if !first && active {
                    late.push((i, read));
                }
            }
        }
        self.id.snapshot(&Snapshot {
            started: us(t),
            finished: us(finished),
            sessions,
        });
        self.trace.scans.push(Scan {
            started: t,
            finished,
            active: readings,
        });
        self.last_scan = Some(t);
        for (i, read) in late {
            self.rise(i, read);
        }
        self.notify(finished);
        finished
    }

    fn read_hub(&mut self, p: u64) {
        let script = self.script;
        for (k, s) in script.streams.iter().enumerate() {
            let r = &mut self.readers[k];
            if r.closed || s.opened > p {
                continue;
            }
            if !r.attached {
                if p == script.observer && s.close <= p {
                    r.closed = true;
                    continue;
                }
                r.attached = true;
                self.id.stream_opened(k as u32, us(s.opened));
                if s.opened < script.observer {
                    r.next = self.blocks[k].partition_point(|b| b.0 < p);
                }
            }
            let ended = s.close <= p;
            let blocks = &self.blocks[k];
            let written = if ended {
                blocks.len()
            } else {
                blocks.partition_point(|b| b.0 + MS <= p)
            };
            let latest = written.checked_sub(1).map(|i| blocks[i].0);
            let seen = &mut self.trace.seen[k];
            while r.next < written {
                let index = r.next;
                let (at, peak) = blocks[index];
                r.next += 1;
                if index < s.lost as usize || latest.is_some_and(|l| at + RING < l) {
                    r.gap = true;
                    continue;
                }
                match r.end {
                    None if index == 0 => seen.launch = Some(at),
                    None => seen.blind.push((s.opened.min(at), at)),
                    Some(end) if r.gap => {
                        self.id.gap(k as u32);
                        seen.blind.push((end.min(at), at));
                    }
                    Some(_) => {}
                }
                r.gap = false;
                r.end = Some(at + BLOCK);
                if peak.is_some() {
                    seen.data.push(at);
                }
                self.id
                    .block(k as u32, us(at), us(BLOCK), index as u64 * 480, peak);
            }
            if ended {
                self.id.stream_closed(k as u32);
                r.closed = true;
            }
        }
    }

    fn interval(&self) -> u64 {
        let mut open = (0..self.readers.len())
            .filter(|&k| self.readers[k].attached && !self.readers[k].closed)
            .peekable();
        if open.peek().is_none() {
            2000 * MS
        } else if open.any(|k| {
            self.id
                .attribution(k as u32)
                .is_none_or(|a| !matches!(a.status(), Status::Confirmed { .. }))
        }) {
            200 * MS
        } else {
            1000 * MS
        }
    }

    fn step(&mut self, p: u64) -> u64 {
        let mut t = p;
        self.notify(p);
        let before = self.created.len();
        self.created.retain(|&at| at > p);
        if self.created.len() < before {
            t = self.scan(t);
        }
        self.read_hub(p);
        let wanted = self.id.scan_due().is_some_and(|due| due <= us(p));
        if wanted || self.last_scan.is_none_or(|l| p >= l + self.interval()) {
            t = self.scan(t);
        }
        self.id.advance(us(p));
        let mut next = p + STEP;
        let arrival = self.notes.peek().map(|Reverse(n)| n.0);
        for at in arrival.into_iter().chain(self.created.iter().copied()) {
            next = next.min(at + 50);
        }
        for due in [self.id.due(), self.id.scan_due()].into_iter().flatten() {
            next = next.min((due.ticks() / 10).max(p + MS));
        }
        next = next.max(t + 50);
        self.script
            .stall
            .filter(|&(a, b)| (a..b).contains(&next))
            .map_or(next, |(_, b)| b)
    }
}

fn observe(script: &Script) -> Outcome {
    let mut model = Model::new(script);
    let mut p = script.observer;
    while p <= script.end {
        let next = model.step(p);
        for key in 0..script.streams.len() {
            let Some(attribution) = model.id.attribution(key as u32) else {
                continue;
            };
            let history = &mut model.trace.history[key];
            let candidates = attribution.candidates();
            if history.last().is_none_or(|(_, c)| c != candidates) {
                history.push((p, candidates.clone()));
            }
            if let Some(app) = started_by(attribution.status()) {
                model.trace.started[key].get_or_insert_with(|| (p, app.clone()));
            }
        }
        p = next;
    }
    model.trace
}

impl Outcome {
    fn allows(&self, key: usize, at: u64, app: &App) -> bool {
        self.history[key]
            .iter()
            .rev()
            .find(|(t, _)| *t <= at)
            .is_none_or(|(_, c)| c.is_contradicted() || c.contains(app))
    }
}

#[derive(Clone, Debug)]
enum Opening {
    Fresh(u64),
    After(u64),
    // 上一条流停止到下一条启动的间隔、旧流保持打开的时间（毫秒）。
    Beside(u64, u64),
}

#[derive(Clone, Debug)]
struct StreamSpec {
    opening: Opening,
    first: u64,
    // 播放时长、暂停时长（毫秒）与数据类型。
    cycles: Vec<(u64, u64, Data)>,
    linger: u64,
    tap: bool,
    lost: u64,
}

#[derive(Clone, Debug)]
struct SessionSpec {
    label: u8,
    created: u64,
    registered: bool,
    streams: Vec<StreamSpec>,
}

#[derive(Clone, Debug)]
struct World {
    sessions: Vec<SessionSpec>,
    observer: u64,
    // 开始偏移、持续时长（毫秒）。
    stall: Option<(u64, u64)>,
    stale: bool,
    seed: u64,
}

fn data() -> impl Strategy<Value = Data> {
    prop_oneof![17 => Just(Data::Audio), 1 => Just(Data::Zero), 2 => Just(Data::Silent)]
}

fn world() -> impl Strategy<Value = World> {
    let cycle = prop_oneof![
        3 => (20u64..1500, 1u64..60, data()),
        1 => (20u64..1500, 60u64..2000, data()),
    ];
    let opening = prop_oneof![
        2 => (0u64..80).prop_map(Opening::Fresh),
        1 => (0u64..4000).prop_map(Opening::Fresh),
        2 => (5u64..80).prop_map(Opening::After),
        1 => (80u64..3000).prop_map(Opening::After),
        1 => (5u64..80, 0u64..6000).prop_map(|(gap, keep)| Opening::Beside(gap, keep)),
    ];
    let stream = (
        opening,
        prop_oneof![3 => 0u64..5, 1 => 0u64..2000],
        prop::collection::vec(cycle, 1..4),
        prop_oneof![15 => 0u64..5, 2 => 5u64..50, 3 => 1000u64..8000],
        prop::bool::weighted(0.85),
        prop_oneof![19 => Just(0u64), 1 => 1u64..4],
    )
        .prop_map(|(opening, first, cycles, linger, tap, lost)| StreamSpec {
            opening,
            first,
            cycles,
            linger,
            tap,
            lost,
        });
    // 新会话的创建时刻集中在一段里，以便经常同时开始。
    let created = prop_oneof![2 => 0u64..8000, 1 => 3000u64..3060];
    let session = (
        0u8..6,
        created,
        prop::bool::weighted(0.97),
        prop::collection::vec(stream, 1..4),
    )
        .prop_map(|(label, created, registered, streams)| SessionSpec {
            label,
            created,
            registered,
            streams,
        });
    let stall = prop_oneof![
        24 => Just(None),
        1 => (500u64..9000, 300u64..1500).prop_map(Some),
    ];
    (
        prop::collection::vec(session, 1..7),
        0u64..3000,
        stall,
        prop::bool::weighted(0.3),
        any::<u64>(),
    )
        .prop_map(|(sessions, observer, stall, stale, seed)| World {
            sessions,
            observer,
            stall,
            stale,
            seed,
        })
}

fn notify_delay(rng: &mut Prng) -> u64 {
    let x = rng.unit();
    if x < 0.9 {
        rng.below(150, 800)
    } else if x < 0.98 {
        rng.below(800, 17 * MS)
    } else {
        rng.below(17 * MS, 400 * MS)
    }
}

fn created_delay(rng: &mut Prng) -> Option<u64> {
    let x = rng.unit();
    (x >= 0.01).then(|| {
        if x < 0.95 {
            rng.below(200, 6 * MS)
        } else if x < 0.99 {
            rng.below(6 * MS, 50 * MS)
        } else {
            rng.below(50 * MS, 400 * MS)
        }
    })
}

fn script(world: &World) -> Script {
    let mut rng = Prng::new(world.seed);
    let (mut sessions, mut streams) = (Vec::new(), Vec::<Stream>::new());
    for (i, spec) in world.sessions.iter().enumerate() {
        let created = spec.created * MS + rng.below(0, MS);
        let delays = (0..64)
            .map(|_| (!rng.chance(0.02)).then(|| notify_delay(&mut rng)))
            .collect();
        let duplicate = rng.chance(0.05).then(|| rng.below(0, 8) as usize);
        sessions.push(Sess {
            app: label_app(spec.label),
            created,
            registered: spec.registered,
            created_delay: created_delay(&mut rng),
            delays,
            duplicate,
        });
        let mut previous: Option<usize> = None;
        for s in &spec.streams {
            let first = s.first * MS + rng.below(300, 2 * MS);
            let (opened, start) = match (&s.opening, previous) {
                (Opening::After(gap), Some(k)) => {
                    let opened = streams[k].close + gap * MS + rng.below(0, 5 * MS);
                    (opened, opened + first)
                }
                (&Opening::Beside(gap, keep), Some(k)) => {
                    let stop = streams[k].runs.last().unwrap().stop;
                    streams[k].close = streams[k].close.max(stop + keep * MS);
                    let start = stop + gap * MS + rng.below(300, 2 * MS);
                    (start - rng.below(MS, 5 * MS).min(start - stop), start)
                }
                (Opening::Fresh(after), _)
                | (Opening::After(after) | Opening::Beside(after, _), None) => {
                    let opened = created + after * MS + rng.below(0, 5 * MS);
                    (opened, opened + first)
                }
            };
            let mut t = start;
            let mut runs = Vec::new();
            for &(run, stop, data) in &s.cycles {
                runs.push(Run {
                    start: t,
                    stop: t + run * MS,
                    data,
                });
                t += (run + stop) * MS;
            }
            let close = runs.last().unwrap().stop + s.linger * MS + rng.below(100, MS);
            previous = Some(streams.len());
            streams.push(Stream {
                session: i,
                opened,
                runs,
                close,
                tap: s.tap,
                first_delay: rng.below(100, BLOCK),
                lost: s.lost,
            });
        }
    }
    let observer = world.observer * MS;
    let end = streams.iter().map(|s| s.close).max().unwrap_or(0) + 2500 * MS;
    Script {
        sessions,
        streams,
        observer,
        stall: world
            .stall
            .map(|(at, len)| (observer + at * MS, observer + (at + len) * MS)),
        stale: world.stale,
        seed: rng.next_u64(),
        end,
    }
}

fn never_misattributes(world: &World) -> Result<(), TestCaseError> {
    let script = script(world);
    let outcome = observe(&script);
    for (key, confirmed) in outcome.started.iter().enumerate() {
        let Some((p, app)) = confirmed else {
            continue;
        };
        let truth = script.sessions[script.streams[key].session].app.as_ref();
        prop_assert!(
            truth == Some(app) || known_exception(&script, &outcome, key, *p, app),
            "stream {key} of {truth:?} confirmed as {app} at {} ms",
            p / MS
        );
    }
    Ok(())
}

// 只有真实运行流都不可见或都已被错误排除时，才允许已知的误归属。
fn known_exception(script: &Script, trace: &Outcome, key: usize, p: u64, app: &App) -> bool {
    let Some(launch) = trace.seen[key].launch else {
        return false;
    };
    let of_app = |i: usize| script.sessions[i].app.as_ref() == Some(app);
    for rise in trace.rises.iter().filter(|r| {
        of_app(r.session) && r.by.saturating_sub(L) <= launch && launch <= r.by + BLOCK + M
    }) {
        for scan in trace.scans.iter().filter(|s| {
            s.started >= launch.max(rise.by) + G && s.started <= rise.by + LIFE && s.until() <= p
        }) {
            let Some(truth) = scan.active(rise.session) else {
                continue;
            };
            let (from, to) = scan.window();
            if !script.streams.iter().enumerate().any(|(k, stream)| {
                stream.session == rise.session
                    && stream.running(truth)
                    && trace.seen[k].running_in(from, to)
                    && trace.allows(k, p, app)
            }) {
                return true;
            }
        }
    }
    false
}

#[derive(Clone, Copy, Debug)]
enum Extra {
    Alone,
    // 旧流比目标流早停的毫秒数。Swap 同时释放，Beside 保持打开。
    Swap(u64),
    Beside(u64),
    // 竞争活动相对目标通知的毫秒偏移；OtherNew 另指定是否经过分流点。
    SecondStream(i64),
    OtherNew(i64, bool),
    Resume(i64),
    Unidentified(i64),
    // 通知迟到或竞争流提前的毫秒数。
    Late(u64),
    Earlier(u64),
    // 竞争流出现时，目标流丢了开头两块或从暂停恢复。
    Blind(i64),
    PausedOwn(i64),
}

impl Extra {
    fn must_confirm(self) -> bool {
        matches!(self, Self::Alone | Self::Swap(_) | Self::Beside(_))
    }
}

#[derive(Clone, Debug)]
struct Solo {
    background: usize,
    paused: usize,
    own_paused: bool,
    existing: bool,
    created: u64,
    open: u64,
    first: u64,
    extra: Extra,
    seed: u64,
}

fn solo() -> impl Strategy<Value = Solo> {
    let extra = prop_oneof![
        4 => Just(Extra::Alone),
        2 => (5u64..1000).prop_map(Extra::Swap),
        2 => (5u64..1000).prop_map(Extra::Beside),
        1 => (-25i64..=15).prop_map(Extra::SecondStream),
        1 => (-8i64..=8, any::<bool>()).prop_map(|(d, tap)| Extra::OtherNew(d, tap)),
        1 => (-8i64..=8).prop_map(Extra::Resume),
        1 => (-8i64..=8).prop_map(Extra::Unidentified),
        1 => (40u64..=900).prop_map(Extra::Late),
        1 => (40u64..=900).prop_map(Extra::Earlier),
        1 => (-25i64..=15).prop_map(Extra::Blind),
        1 => (-25i64..=15).prop_map(Extra::PausedOwn),
    ];
    (
        (1usize..4, 0usize..4, any::<bool>(), any::<bool>()),
        5000u64..7000,
        3u64..60,
        prop_oneof![1 => 0u64..5, 1 => 5u64..2000],
        extra,
        any::<u64>(),
    )
        .prop_map(
            |((background, paused, own_paused, existing), created, open, first, extra, seed)| {
                let existing = existing
                    || own_paused
                    || matches!(
                        extra,
                        Extra::Swap(_) | Extra::Beside(_) | Extra::PausedOwn(_) | Extra::Late(_)
                    );
                Solo {
                    background,
                    paused,
                    own_paused,
                    existing,
                    created,
                    open,
                    first,
                    extra,
                    seed,
                }
            },
        )
}

fn playing(session: usize, opened: u64, start: u64, stop: u64, first_delay: u64) -> Stream {
    Stream {
        session,
        opened,
        runs: vec![Run {
            start,
            stop,
            data: Data::Audio,
        }],
        close: stop,
        tap: true,
        first_delay,
        lost: 0,
    }
}

// 返回脚本、目标会话和本次启动的目标流。
fn solo_script(solo: &Solo) -> (Script, usize, usize) {
    let mut rng = Prng::new(solo.seed);
    let end = (solo.created + solo.first + 3000) * MS;
    let normal = |rng: &mut Prng| rng.below(150, 800);
    let quiet = |app| Sess {
        app,
        created: 0,
        registered: true,
        created_delay: None,
        delays: Vec::new(),
        duplicate: None,
    };
    let mut sessions = Vec::new();
    let mut streams = Vec::new();
    for b in 0..solo.background {
        sessions.push(quiet(label_app(2 + b as u8)));
        streams.push(playing(b, MS, 2 * MS, end, rng.below(100, BLOCK)));
    }
    for n in 0..solo.paused {
        let session = sessions.len();
        sessions.push(quiet(Some(app(&format!("paused{n}.exe")))));
        let stop = rng.below(100, 900) * MS;
        streams.push(Stream {
            close: end,
            ..playing(session, MS, 2 * MS, stop, rng.below(100, BLOCK))
        });
    }
    let anchor = solo.created * MS;
    let x_delay = match solo.extra {
        Extra::Late(late) => late * MS,
        _ => normal(&mut rng),
    };
    let x = sessions.len();
    sessions.push(Sess {
        app: Some(app("x.exe")),
        created: if solo.existing { 0 } else { anchor },
        created_delay: Some(rng.below(200, 6 * MS)),
        ..quiet(None)
    });
    if solo.own_paused {
        streams.push(Stream {
            close: end,
            ..playing(x, 2 * MS, 3 * MS, 200 * MS, rng.below(100, BLOCK))
        });
    }
    let opened = anchor + solo.open * MS;
    let start = opened + solo.first * MS + rng.below(300, 2 * MS);
    let first_delay = rng.below(100, BLOCK);
    match solo.extra {
        Extra::Swap(gap) | Extra::Beside(gap) => {
            let stop = start - gap * MS;
            let close = match solo.extra {
                Extra::Swap(_) => stop + rng.below(100, 5 * MS),
                _ => end,
            };
            let first = stop - rng.below(300, 1500) * MS;
            streams.push(Stream {
                close,
                ..playing(x, 3 * MS, first, stop, rng.below(100, BLOCK))
            });
        }
        _ if solo.existing && !matches!(solo.extra, Extra::PausedOwn(_)) => {
            let stop = start - rng.below(3500, 4500) * MS;
            streams.push(Stream {
                close: stop + rng.below(100, 5 * MS),
                ..playing(x, 3 * MS, 4 * MS, stop, rng.below(100, BLOCK))
            });
        }
        _ => {}
    }
    let resumed = |session, opened, start, delay| {
        let mut stream = playing(session, opened, opened + MS, anchor - 500 * MS, delay);
        stream.runs.push(Run {
            start,
            stop: end,
            data: Data::Audio,
        });
        stream.close = end;
        stream
    };
    let s = streams.len();
    streams.push(match solo.extra {
        Extra::PausedOwn(_) => resumed(x, 3 * MS, start, first_delay),
        Extra::Blind(_) => Stream {
            lost: 2,
            ..playing(x, opened, start, end, first_delay)
        },
        _ => playing(x, opened, start, end, first_delay),
    });
    let by = start + x_delay;
    let at = |delta: i64| by.saturating_add_signed(delta * MS as i64);
    let second = |first_block: u64| playing(0, first_block - 3 * MS, first_block - 100, end, 100);
    match solo.extra {
        Extra::Alone | Extra::Swap(_) | Extra::Beside(_) => {}
        Extra::SecondStream(delta) | Extra::Blind(delta) | Extra::PausedOwn(delta) => {
            streams.push(second(at(delta)));
        }
        Extra::Late(_) => streams.push(second(at(rng.below(0, 10) as i64))),
        Extra::Earlier(before) => streams.push(second((by - before * MS).max(anchor + 4 * MS))),
        Extra::OtherNew(delta, _) | Extra::Unidentified(delta) => {
            let tap = !matches!(solo.extra, Extra::OtherNew(_, false));
            let label = if matches!(solo.extra, Extra::Unidentified(_)) {
                None
            } else {
                Some(app("y.exe"))
            };
            let y_start = at(delta) - x_delay;
            let y = sessions.len();
            sessions.push(Sess {
                app: label,
                created: y_start - 10 * MS,
                created_delay: Some(rng.below(200, 6 * MS)),
                delays: vec![Some(x_delay)],
                ..quiet(None)
            });
            streams.push(Stream {
                tap,
                ..playing(y, y_start - 5 * MS, y_start, end, rng.below(100, BLOCK))
            });
        }
        Extra::Resume(delta) => {
            let z = sessions.len();
            sessions.push(quiet(Some(app("z.exe"))));
            streams.push(resumed(z, MS, at(delta) - x_delay, rng.below(100, BLOCK)));
        }
    }
    let mut script = Script {
        sessions,
        streams,
        observer: 10 * MS,
        stall: None,
        stale: false,
        seed: rng.next_u64(),
        end,
    };
    let delays = script
        .transitions(x)
        .iter()
        .map(|&(t, _)| {
            Some(if t == start {
                x_delay
            } else {
                normal(&mut rng)
            })
        })
        .collect();
    script.sessions[x].delays = delays;
    (script, x, s)
}

// 无歧义时，第一次排除了旧流尾段的枚举就应确认。存在歧义时，须先由排除法消除竞争来源。
fn alone_or_ambiguous(solo: &Solo) -> Result<(), TestCaseError> {
    let (script, x, s) = solo_script(solo);
    let x_app = app("x.exe");
    let last = script.streams.len() - 1;
    let trace = observe(&script);
    for (key, started) in trace.started.iter().enumerate() {
        let Some((p, who)) = started else {
            continue;
        };
        let truth = script.sessions[script.streams[key].session].app.as_ref();
        let allowed = truth == Some(who)
            && (key != s
                || match solo.extra {
                    Extra::OtherNew(..) => !trace.allows(s, *p, &app("y.exe")),
                    Extra::Earlier(_) => !trace.allows(last, *p, &x_app),
                    extra => extra.must_confirm(),
                });
        prop_assert!(
            allowed,
            "stream {key} confirmed as {who} at {} ms with {:?}",
            p / MS,
            solo.extra
        );
    }
    let confirmed = trace.started[s].as_ref().map(|(p, _)| *p);
    if !solo.extra.must_confirm() {
        return Ok(());
    }
    let start = script.streams[s].runs[0].start;
    let launch = trace.seen[s].launch.expect("新流的首块读得到");
    let by = trace
        .rises
        .iter()
        .filter(|r| r.session == x && r.by >= start)
        .map(|r| r.by)
        .min()
        .expect("通知不丢失");
    let tail = (0..script.streams.len())
        .filter(|&k| k != s && script.streams[k].session == x)
        .filter_map(|k| trace.seen[k].last_data(launch))
        .max()
        .map_or(0, |a| a + BLOCK);
    let scan = trace
        .scans
        .iter()
        .find(|r| {
            r.started >= launch.max(by) + G
                && r.window().0 > tail
                && r.active(x).is_some()
                && r.started <= by + LIFE
        })
        .ok_or_else(|| TestCaseError::fail("没有可用于核对的枚举"))?;
    let Some(at) = confirmed else {
        return Err(TestCaseError::fail(format!(
            "单独的启动未确认，应在 {} ms 确认",
            scan.until() / MS
        )));
    };
    prop_assert!(
        at <= scan.until() + MS,
        "confirmed at {} ms, expected by {} ms",
        at / MS,
        scan.until() / MS
    );
    let delay = (at - launch) / MS;
    if tail + L + BLOCK + M < launch.max(by) + G {
        prop_assert!(delay <= 50, "confirmed {delay} ms after the first block");
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 2048,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn start_evidence_never_misattributes(world in world()) {
        never_misattributes(&world)?;
    }

    #[test]
    fn lone_starts_are_confirmed_in_time_and_ambiguous_ones_are_not(solo in solo()) {
        alone_or_ambiguous(&solo)?;
    }
}
