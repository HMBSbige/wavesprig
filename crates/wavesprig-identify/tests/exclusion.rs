#![cfg(test)]

//! 排除规则：典型场景与随机世界中的安全性（从不排掉真实来源、从不确认错误的应用）。

mod common;

use std::collections::BTreeSet;

use common::*;
use proptest::prelude::*;
use wavesprig_core::App;
use wavesprig_identify::{Candidates, ConfirmedBy, Identifier, SessionId, SessionState, Status};

use SessionState::{Active, Expired, Inactive};

fn play(id: &mut Identifier<u32>, key: u32, from: u64, to: u64, peak: f32) {
    for t in (from..to).step_by(10) {
        id.block(key, ms(t), ms(10), t * 48, Some(peak));
    }
}

fn candidates(id: &Identifier<u32>, key: u32) -> Candidates {
    id.attribution(key).unwrap().candidates().clone()
}

fn among(apps: &[App], unidentified: bool) -> Candidates {
    Candidates::Among {
        apps: apps.iter().cloned().collect(),
        unidentified,
    }
}

#[test]
fn sounding_stream_keeps_only_apps_active_in_any_of_three_snapshots() {
    let (a, b, c, d) = (app("a.exe"), app("b.exe"), app("c.exe"), app("d.exe"));
    let mut id = Identifier::new(FREQUENCY);
    id.stream_opened(1, ms(0));
    play(&mut id, 1, 900, 1000, 0.5);
    id.snapshot(&snapshot(
        1000,
        1002,
        vec![
            session(1, Some(a.clone()), Active),
            session(2, Some(b.clone()), Inactive),
            session(3, Some(c), Expired),
            session(4, Some(d.clone()), Inactive),
            session(5, Some(d.clone()), Active),
            session(6, Some(App::SystemSounds), Inactive),
        ],
    ));
    id.snapshot(&snapshot(
        1300,
        1301,
        vec![
            session(1, Some(a.clone()), Active),
            session(2, Some(b.clone()), Active),
        ],
    ));
    play(&mut id, 1, 1000, 1600, 0.5);
    assert_eq!(candidates(&id, 1), Candidates::Any);

    let only_a = || {
        vec![
            session(1, Some(a.clone()), Active),
            session(5, Some(app("D.EXE")), Inactive),
        ]
    };
    id.snapshot(&snapshot(1600, 1601, only_a()));
    play(&mut id, 1, 1600, 1690, 0.5);
    assert_eq!(candidates(&id, 1), Candidates::Any);
    play(&mut id, 1, 1690, 1710, 0.5);
    assert_eq!(candidates(&id, 1), among(&[a.clone(), b.clone(), d], false));
    id.snapshot(&snapshot(1900, 1901, only_a()));
    play(&mut id, 1, 1710, 2010, 0.5);
    assert_eq!(candidates(&id, 1), among(&[a.clone(), b], false));
    id.snapshot(&snapshot(2200, 2201, only_a()));
    play(&mut id, 1, 2010, 2310, 0.5);
    assert_eq!(candidates(&id, 1), among(std::slice::from_ref(&a), false));
    assert_eq!(
        id.attribution(1).unwrap().status(),
        Status::Confirmed {
            app: &a,
            by: ConfirmedBy::Exclusion
        }
    );
}

#[test]
fn short_stops_and_repeated_readings_do_not_exclude() {
    let (a, b) = (app("a.exe"), app("b.exe"));
    for readings in [
        &[
            (1000, Inactive),
            (1300, Inactive),
            (1600, Active),
            (1900, Inactive),
            (2200, Inactive),
            (2500, Active),
        ][..],
        &[
            (1000, Inactive),
            (1040, Inactive),
            (1300, Inactive),
            (1600, Active),
        ],
    ] {
        let mut id = Identifier::new(FREQUENCY);
        id.stream_opened(1, ms(0));
        for &(at, state) in readings {
            id.snapshot(&snapshot(
                at,
                at + 1,
                vec![
                    session(1, Some(a.clone()), state),
                    session(2, Some(b.clone()), Active),
                ],
            ));
        }
        play(&mut id, 1, 800, 2700, 0.5);
        assert_eq!(candidates(&id, 1), among(&[a.clone(), b.clone()], false));
    }
}

#[test]
fn active_exclusion_needs_continuous_sound_around_every_snapshot() {
    #[derive(Clone, Copy, Debug)]
    enum Interruption {
        SilentFlag,
        BelowThreshold,
        Missed,
        ReportedGap,
    }

    let sessions = || {
        vec![
            session(1, Some(app("a.exe")), Active),
            session(2, Some(app("b.exe")), Inactive),
        ]
    };
    for (opened, start, end, interrupt) in [
        (0, 950, 1800, None),
        (0, 800, 1695, None),
        (920, 920, 1800, None),
        (0, 800, 1800, Some((1050, Interruption::SilentFlag))),
        (0, 800, 1800, Some((950, Interruption::BelowThreshold))),
        (0, 800, 1800, Some((1040, Interruption::Missed))),
        (0, 800, 1800, Some((1340, Interruption::ReportedGap))),
    ] {
        let mut id = Identifier::new(FREQUENCY);
        id.stream_opened(1, ms(opened));
        for at in [1000, 1300, 1600] {
            id.snapshot(&snapshot(at, at + 1, sessions()));
        }
        for at in (start..end).step_by(10) {
            let peak = match interrupt.filter(|&(t, _)| t == at) {
                Some((_, Interruption::SilentFlag)) => None,
                Some((_, Interruption::BelowThreshold)) => Some(1e-6),
                Some((_, Interruption::Missed)) => continue,
                Some((_, Interruption::ReportedGap)) => {
                    // 回调时间仍可能连续，明确报告的丢块不能当作抖动。
                    id.gap(1);
                    Some(0.5)
                }
                None => Some(0.5),
            };
            id.block(1, ms(at), ms(10), at * 48, peak);
        }
        id.advance(ms(1500));
        assert_eq!(
            candidates(&id, 1),
            Candidates::Any,
            "{start}..{end}, {interrupt:?}"
        );
    }
}

#[test]
fn late_snapshots_still_count_when_sound_covers_them() {
    let mut id = Identifier::new(FREQUENCY);
    id.stream_opened(1, ms(0));
    play(&mut id, 1, 800, 1900, 0.5);
    for at in [1000, 1300, 1600] {
        id.snapshot(&snapshot(
            at,
            at + 1,
            vec![
                session(1, Some(app("a.exe")), Active),
                session(2, None, Inactive),
            ],
        ));
    }
    assert_eq!(candidates(&id, 1), among(&[app("a.exe")], false));
}

#[test]
fn open_stream_keeps_only_unexpired_sessions() {
    let (a, b) = (app("a.exe"), app("b.exe"));
    let sessions = vec![
        session(1, Some(a.clone()), Inactive),
        session(2, Some(b), Expired),
        session(3, None, Inactive),
    ];
    let mut id = Identifier::new(FREQUENCY);
    id.stream_opened(1, ms(0));
    id.stream_opened(2, ms(950));
    id.snapshot(&snapshot(1000, 1001, sessions));
    id.advance(ms(1400));
    assert_eq!(candidates(&id, 1), Candidates::Any);
    id.advance(ms(1501));
    assert_eq!(candidates(&id, 1), among(&[a], true));
    assert_eq!(id.attribution(1).unwrap().status(), Status::Unknown);
    assert_eq!(candidates(&id, 2), Candidates::Any);

    id.stream_opened(3, ms(0));
    id.advance(ms(1520));
    assert_eq!(candidates(&id, 3), candidates(&id, 1));
}

#[test]
fn unidentified_sessions_are_excludable_but_never_named() {
    let mut id = Identifier::new(FREQUENCY);
    id.stream_opened(1, ms(0));
    let readings = |unidentified, sounds| {
        vec![
            session(1, None, unidentified),
            session(2, Some(App::SystemSounds), sounds),
        ]
    };
    for at in [1000, 1300, 1600] {
        id.snapshot(&snapshot(at, at + 1, readings(Active, Inactive)));
    }
    play(&mut id, 1, 800, 1800, 0.5);
    let attribution = id.attribution(1).unwrap();
    assert_eq!(attribution.candidates(), &among(&[], true));
    assert!(!attribution.candidates().is_contradicted());
    assert_eq!(attribution.status(), Status::Unknown);

    for at in [1900, 2200, 2500] {
        id.snapshot(&snapshot(at, at + 1, readings(Inactive, Active)));
    }
    play(&mut id, 1, 1800, 2700, 0.5);
    assert!(id.attribution(1).unwrap().candidates().is_contradicted());
}

#[test]
fn contradiction_is_permanent_but_user_can_confirm() {
    let a = app("a.exe");
    let mut id = Identifier::new(FREQUENCY);
    id.stream_opened(1, ms(0));
    for at in [1000, 1300, 1600] {
        id.snapshot(&snapshot(
            at,
            at + 1,
            vec![session(1, Some(a.clone()), Inactive)],
        ));
    }
    play(&mut id, 1, 800, 1800, 0.5);
    id.advance(ms(1800));
    assert!(id.attribution(1).unwrap().candidates().is_contradicted());
    for at in [1900, 2200, 2500] {
        id.snapshot(&snapshot(
            at,
            at + 1,
            vec![session(1, Some(a.clone()), Active)],
        ));
    }
    play(&mut id, 1, 1800, 2700, 0.5);
    id.advance(ms(3000));
    let attribution = id.attribution(1).unwrap();
    assert!(attribution.candidates().is_contradicted());
    assert_eq!(attribution.status(), Status::Unknown);

    id.confirm(1, Some(App::SystemSounds));
    assert_eq!(
        id.attribution(1).unwrap().status(),
        Status::Confirmed {
            app: &App::SystemSounds,
            by: ConfirmedBy::User
        }
    );
    id.confirm(1, Some(a.clone()));
    assert_eq!(id.attribution(1).unwrap().user_confirmed(), Some(&a));
    id.confirm(1, None);
    assert_eq!(id.attribution(1).unwrap().status(), Status::Unknown);
    id.stream_closed(1);
    assert!(id.attribution(1).is_none());
    id.confirm(1, Some(a));
    assert!(id.attribution(1).is_none());
}

#[test]
fn short_sounds_get_no_evidence() {
    let other = || vec![session(1, Some(app("game.exe")), Active)];
    let mut id = Identifier::new(FREQUENCY);
    id.snapshot(&snapshot(1000, 1001, other()));
    id.stream_opened(1, ms(1100));
    play(&mut id, 1, 1100, 1250, 0.8);
    id.advance(ms(1255));
    assert_eq!(candidates(&id, 1), Candidates::Any);
    id.stream_closed(1);
    id.stream_opened(2, ms(1240));
    play(&mut id, 2, 1250, 1500, 0.8);
    id.advance(ms(1260));
    id.snapshot(&snapshot(1300, 1302, other()));
    for t in (1300..3000).step_by(20) {
        id.advance(ms(t));
        assert_eq!(candidates(&id, 2), Candidates::Any, "at {t}");
    }
}

#[test]
fn sessions_of_new_apps_may_be_listed_slightly_late() {
    let (game, player) = (app("game.exe"), app("player.exe"));
    let game_only = || vec![session(1, Some(game.clone()), Active)];
    let both = || {
        vec![
            session(1, Some(game.clone()), Active),
            session(2, Some(player.clone()), Active),
        ]
    };
    let mut id = Identifier::new(FREQUENCY);
    id.stream_opened(1, ms(1000));
    play(&mut id, 1, 1000, 1050, 0.5);
    id.snapshot(&snapshot(1050, 1051, game_only()));
    play(&mut id, 1, 1050, 1600, 0.5);
    id.advance(ms(1600));
    assert_eq!(candidates(&id, 1), Candidates::Any);
    id.snapshot(&snapshot(1600, 1601, both()));
    play(&mut id, 1, 1600, 1900, 0.5);
    id.snapshot(&snapshot(1900, 1901, both()));
    play(&mut id, 1, 1900, 2200, 0.5);
    id.snapshot(&snapshot(2200, 2201, both()));
    play(&mut id, 1, 2200, 2310, 0.5);
    id.advance(ms(2310));
    assert_eq!(candidates(&id, 1), among(&[game, player], false));
}

#[test]
fn levels_are_needed_only_while_undecided_and_sounding() {
    let (a, b) = (app("a.exe"), app("b.exe"));
    let mut id = Identifier::new(FREQUENCY);
    id.stream_opened(1, ms(0));
    id.stream_opened(2, ms(0));
    id.snapshot(&snapshot(
        1000,
        1001,
        vec![
            session(1, Some(a.clone()), Inactive),
            session(2, Some(b.clone()), Inactive),
            session(3, Some(b), Inactive),
            session(4, Some(app("c.exe")), Expired),
            session(5, None, Expired),
        ],
    ));
    play(&mut id, 1, 1400, 1600, 0.5);
    id.advance(ms(1600));
    let ids = BTreeSet::from([1, 2, 3].map(SessionId::new));
    assert_eq!(id.needs_levels(), ids);
    id.advance(ms(2700));
    assert!(id.needs_levels().is_empty());
    play(&mut id, 1, 2700, 2800, 0.5);
    id.advance(ms(2800));
    assert_eq!(id.needs_levels(), ids);
    id.confirm(1, Some(a));
    id.advance(ms(2810));
    assert!(id.needs_levels().is_empty());
}

#[derive(Clone, Copy, Debug)]
enum Kind {
    Pause,
    Audible,
    Silent,
}

#[derive(Clone, Debug)]
struct StreamSpec {
    offset: u64,
    slot_delay: u64,
    // 时长（毫秒）与播放状态。短暂停止可能不中断块。
    segments: Vec<(u64, Kind)>,
    teardown: u64,
    silent_tail: u64,
    latency: u64,
    discovery: u64,
}

#[derive(Clone, Copy, Debug)]
enum Start {
    At(u64),
    // 沿用上一会话的应用，时间相对其最后一次释放。
    Relay(i64),
}

#[derive(Clone, Debug)]
struct SessionSpec {
    label: u8,
    start: Start,
    appear_lag: u64,
    linger: u64,
    listed_after_expiry: u64,
    streams: Vec<StreamSpec>,
}

#[derive(Clone, Debug)]
struct World {
    sessions: Vec<SessionSpec>,
    snapshot_gaps: Vec<u64>,
    seed: u64,
}

fn world() -> impl Strategy<Value = World> {
    let kind =
        || prop_oneof![3 => Just(Kind::Audible), 1 => Just(Kind::Silent), 2 => Just(Kind::Pause)];
    let segment = prop_oneof![
        4 => (20u64..1500, kind()),
        2 => (20u64..120, kind()),
        1 => (1u64..20, Just(Kind::Pause)),
    ];
    let stream = (
        prop_oneof![Just(0u64), 0u64..300, 0u64..3000],
        0u64..50,
        prop::collection::vec(segment, 1..12),
        0u64..300,
        0u64..4,
        0u64..40,
        prop_oneof![3 => Just(0u64), 1 => 0u64..2500],
    )
        .prop_map(
            |(offset, slot_delay, segments, teardown, silent_tail, latency, discovery)| {
                StreamSpec {
                    offset,
                    slot_delay,
                    segments,
                    teardown,
                    silent_tail,
                    latency,
                    discovery,
                }
            },
        );
    let start = prop_oneof![
        3 => (0u64..4000).prop_map(Start::At),
        1 => (-300i64..300).prop_map(Start::Relay),
    ];
    let session = (
        0u8..5,
        start,
        0u64..=60,
        0u64..300,
        0u64..2000,
        prop::collection::vec(stream, 0..3),
    )
        .prop_map(
            |(label, start, appear_lag, linger, listed_after_expiry, streams)| SessionSpec {
                label,
                start,
                appear_lag,
                linger,
                listed_after_expiry,
                streams,
            },
        );
    let gap = prop_oneof![2 => 40u64..800, 1 => 40u64..60, 1 => 800u64..3000];
    let gaps = prop_oneof![
        2 => prop::collection::vec(gap, 1..80),
        1 => prop::collection::vec(40u64..60, 1..250),
    ];
    (prop::collection::vec(session, 1..6), gaps, any::<u64>()).prop_map(
        |(sessions, snapshot_gaps, seed)| World {
            sessions,
            snapshot_gaps,
            seed,
        },
    )
}

struct Timeline {
    key: u32,
    truth: Option<App>,
    slot_open: u64,
    slot_close: u64,
    discovered: u64,
    plays: Vec<(u64, u64, Kind)>,
    /// 短于两个周期的暂停：块可能不中断，会话却不活动。
    brief_stops: Vec<(u64, u64)>,
    blocks: Vec<(u64, f32)>,
    latency: u64,
}

struct SessionTimeline {
    id: u64,
    app: Option<App>,
    created: u64,
    appear: u64,
    expire: u64,
    gone: u64,
    streams: Vec<usize>,
}

fn build(world: &World, rng: &mut Prng) -> (Vec<Timeline>, Vec<SessionTimeline>) {
    let (mut streams, mut sessions) = (Vec::new(), Vec::new());
    let mut previous = None;
    for (sid, spec) in world.sessions.iter().enumerate() {
        let (label, created) = match (spec.start, previous) {
            (Start::Relay(delta), Some((label, released))) => {
                (label, u64::saturating_add_signed(released, delta))
            }
            (Start::At(created), _) => (spec.label, created),
            (Start::Relay(_), None) => (spec.label, 0),
        };
        let mut last_release = created;
        let mut members = Vec::new();
        for s in &spec.streams {
            let slot_open = created + s.offset + s.slot_delay;
            let mut t = slot_open;
            let (mut plays, mut brief_stops) = (Vec::new(), Vec::new());
            for &(len, kind) in &s.segments {
                if !matches!(kind, Kind::Pause) {
                    plays.push((t, t + len, kind));
                } else if len < 20 {
                    brief_stops.push((t, t + len));
                }
                t += len;
            }
            let release = t;
            last_release = last_release.max(release);
            let slot_close = release + s.teardown;
            let phase = rng.below(0, 10);
            let mut blocks = Vec::new();
            for c in (slot_open + phase..slot_close).step_by(10) {
                let peak = plays.iter().find_map(|&(start, end, kind)| {
                    let audible = matches!(kind, Kind::Audible);
                    if (start..end + 10).contains(&c) {
                        Some(if audible {
                            rng.range(0.01, 1.0) as f32
                        } else {
                            0.0
                        })
                    } else if (end + 10..end + 10 + 10 * s.silent_tail).contains(&c) {
                        Some(0.0)
                    } else {
                        None
                    }
                });
                if let Some(peak) = peak {
                    blocks.push((c, peak));
                }
            }
            members.push(streams.len());
            streams.push(Timeline {
                key: streams.len() as u32,
                truth: label_app(label),
                slot_open,
                slot_close,
                discovered: slot_open + s.discovery,
                plays,
                brief_stops,
                blocks,
                latency: s.latency,
            });
        }
        let expire = last_release + spec.linger;
        sessions.push(SessionTimeline {
            id: sid as u64,
            app: label_app(label),
            created,
            appear: created + spec.appear_lag,
            expire,
            gone: expire + spec.listed_after_expiry,
            streams: members,
        });
        previous = Some((label, last_release));
    }
    (streams, sessions)
}

impl Timeline {
    fn brief_stop_at(&self, t: u64) -> Option<usize> {
        self.brief_stops
            .iter()
            .position(|&(start, end)| (start..end).contains(&t))
    }
}

fn true_state(session: &SessionTimeline, streams: &[Timeline], t: u64) -> SessionState {
    if t >= session.expire {
        Expired
    } else if session.streams.iter().any(|&i| {
        streams[i]
            .plays
            .iter()
            .any(|&(start, end, _)| (start..end).contains(&t))
    }) {
        Active
    } else {
        Inactive
    }
}

fn simulate(world: &World) -> Result<(), TestCaseError> {
    let mut rng = Prng::new(world.seed);
    let (streams, sessions) = build(world, &mut rng);
    let end = streams
        .iter()
        .map(|s| s.slot_close)
        .chain(sessions.iter().map(|s| s.gone))
        .max()
        .unwrap_or(0)
        + 1000;

    let mut snapshots = Vec::new();
    let (mut at, mut finished) = (0, 0);
    for &gap in &world.snapshot_gaps {
        at = (at + gap).max(finished);
        finished = at
            + if rng.chance(0.1) {
                rng.below(4, 60)
            } else {
                rng.below(0, 4)
            };
        let deliver = finished + rng.below(0, 30);
        if rng.chance(0.1) {
            continue; // 枚举失败：不产生快照。
        }
        let (mut list, mut active, mut misread) = (Vec::new(), Vec::new(), Vec::new());
        for s in &sessions {
            let instant = rng.below(at, finished + 1);
            let lagged = instant.saturating_sub(rng.below(0, 41)).max(s.created);
            if !(s.appear <= instant && instant < s.gone) {
                continue;
            }
            let state = true_state(s, &streams, lagged);
            if state == Active {
                active.push(&s.app);
            } else if state == Inactive {
                misread.extend(
                    s.streams
                        .iter()
                        .filter_map(|&i| Some((i, streams[i].brief_stop_at(lagged)?))),
                );
            }
            list.push(session(s.id, s.app.clone(), state));
        }
        misread.retain(|&(i, _)| !active.contains(&&streams[i].truth));
        snapshots.push((deliver, snapshot(at, finished, list), misread));
    }

    let mut id = Identifier::new(FREQUENCY);
    let mut cursor = vec![0usize; streams.len()];
    let mut next_snapshot = 0;
    let mut misreads = vec![BTreeSet::new(); streams.len()];
    for poll in (rng.below(0, 20)..end).step_by(20) {
        let snapshots_first = rng.chance(0.5);
        let mut deliver_snapshots = |id: &mut Identifier<u32>| {
            while let Some((deliver, snapshot, misread)) = snapshots.get(next_snapshot)
                && *deliver <= poll
            {
                id.snapshot(snapshot);
                for &(i, stop) in misread {
                    misreads[i].insert(stop);
                }
                next_snapshot += 1;
            }
        };
        if snapshots_first {
            deliver_snapshots(&mut id);
        }
        for s in &streams {
            if s.discovered < s.slot_close && s.discovered <= poll && poll < s.slot_close + 20 {
                id.stream_opened(s.key, ms(s.slot_open));
            }
            let c = &mut cursor[s.key as usize];
            while let Some(&(at, peak)) = s.blocks.get(*c) {
                if at + 10 + s.latency > poll {
                    break;
                }
                if at >= s.discovered {
                    id.block(s.key, ms(at), ms(10), *c as u64 * 480, Some(peak));
                }
                *c += 1;
            }
            if s.slot_close <= poll {
                id.stream_closed(s.key);
            }
        }
        if !snapshots_first {
            deliver_snapshots(&mut id);
        }
        id.advance(ms(poll));

        for s in &streams {
            let Some(attribution) = id.attribution(s.key) else {
                continue;
            };
            let kept = match (attribution.candidates(), &s.truth) {
                (Candidates::Any, _) => true,
                (Candidates::Among { apps, .. }, Some(truth)) => apps.contains(truth),
                (Candidates::Among { unidentified, .. }, None) => *unidentified,
            };
            // 三次不同的短暂停止都被采到时，排除前提不成立。
            if !kept && misreads[s.key as usize].len() >= 3 {
                continue;
            }
            prop_assert!(
                kept,
                "stream {} ({:?}) excluded at {poll}: {:?}",
                s.key,
                s.truth,
                attribution.candidates()
            );
        }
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
    fn exclusion_never_removes_the_true_source(world in world()) {
        simulate(&world)?;
    }
}
