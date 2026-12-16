use wavesprig_core::{ChannelMask, ProcessIdentity, Qpc, QpcFrequency};
use wavesprig_identify::{CaptureMode, Identifier};
use wavesprig_session::{ConfirmedBy, ObservedStream, StreamStatus};

use super::*;

const ENDPOINT: EndpointId = EndpointId::from_u128(0x5eed);

pub(crate) fn key(slot: usize) -> StreamKey {
    StreamKey {
        slot,
        generation: 1,
        owner: ProcessIdentity {
            pid: 4120,
            created: 1,
        },
        opened: Qpc::from_ticks(slot as u64 + 1),
    }
}

pub(crate) fn app(name: &str) -> App {
    name.parse().unwrap()
}

fn stereo() -> StreamFormat {
    StreamFormat::new(48_000, 2, ChannelMask::STEREO).unwrap()
}

pub(crate) fn attributions(slots: &[usize], confirmed: &[(usize, &str)]) -> Vec<Attribution> {
    let mut identifier = Identifier::new(QpcFrequency::new(10_000_000).unwrap());
    for &slot in slots {
        identifier.stream_opened(key(slot), key(slot).opened);
    }
    for &(slot, name) in confirmed {
        identifier.confirm(key(slot), Some(app(name)));
    }
    slots
        .iter()
        .map(|&slot| identifier.attribution(key(slot)).unwrap().clone())
        .collect()
}

pub(crate) fn observed(
    slot: usize,
    attribution: Attribution,
    receiving: bool,
    peak: f32,
) -> ObservedStream {
    ObservedStream {
        key: key(slot),
        format: stereo(),
        open: true,
        receiving,
        peak,
        audible: peak > 0.0,
        attribution,
    }
}

pub(crate) fn observation(streams: Vec<ObservedStream>) -> Observation {
    Observation {
        endpoint: ENDPOINT,
        at: Qpc::from_ticks(100),
        host: Some(ProcessIdentity {
            pid: 4120,
            created: 1,
        }),
        streams,
        apps: Vec::new(),
        errors: Vec::new(),
    }
}

fn engine(streams: &[(usize, StreamState)]) -> EngineStatus {
    EngineStatus {
        hub: HubState::Receiving,
        host: None,
        streams: streams
            .iter()
            .map(|&(slot, state)| StreamStatus {
                key: key(slot),
                format: stereo(),
                state,
                drift_ppm: 1.5,
                buffered: 0.03,
                counters: crate::Counters::default(),
            })
            .collect(),
        unselected_receiving: 0,
        totals: crate::Counters::default(),
    }
}

fn rule(mode: CaptureMode, apps: &[&str]) -> CaptureRule {
    CaptureRule {
        mode,
        apps: apps.iter().map(|n| app(n)).collect(),
        accept_guesses: false,
    }
}

fn slots(rows: &[StreamRow]) -> Vec<usize> {
    rows.iter().map(|r| r.key.slot).collect()
}

#[test]
fn rows_keep_first_seen_order_and_sink_long_idle_streams() {
    let mut rows = Rows::default();
    let all = rule(CaptureMode::All, &[]);
    let [a, b, c] = attributions(&[0, 1, 2], &[]).try_into().unwrap();
    let t0 = Instant::now();
    let first = observation(vec![observed(2, c.clone(), true, 0.1)]);
    rows.update(t0, &first, None, &Selection::All, &all);
    let both = observation(vec![
        observed(0, a.clone(), true, 0.9),
        observed(2, c.clone(), true, 0.01),
    ]);
    let shown = rows.update(t0, &both, None, &Selection::All, &all);
    assert_eq!(slots(&shown), [2, 0]);

    let paused = observation(vec![
        observed(0, a.clone(), true, 0.5),
        observed(2, c.clone(), false, 0.0),
        observed(1, b.clone(), true, 0.2),
    ]);
    let shown = rows.update(
        t0 + Duration::from_secs(3),
        &paused,
        None,
        &Selection::All,
        &all,
    );
    assert_eq!(slots(&shown), [2, 0, 1]);
    assert!(!shown[0].receiving && !shown[0].dormant);

    let shown = rows.update(
        t0 + Duration::from_secs(6),
        &paused,
        None,
        &Selection::All,
        &all,
    );
    assert_eq!(slots(&shown), [0, 1, 2]);
    assert!(shown[2].dormant);
    let resumed = observation(vec![
        observed(0, a, true, 0.5),
        observed(2, c, true, 0.3),
        observed(1, b, true, 0.2),
    ]);
    let shown = rows.update(
        t0 + Duration::from_secs(7),
        &resumed,
        None,
        &Selection::All,
        &all,
    );
    assert_eq!(slots(&shown), [2, 0, 1]);
}

#[test]
fn ended_streams_disappear_at_once_and_levels_fall_gradually() {
    let mut rows = Rows::default();
    let all = rule(CaptureMode::All, &[]);
    let [a, b] = attributions(&[0, 1], &[]).try_into().unwrap();
    let now = Instant::now();
    let loud = observation(vec![
        observed(0, a.clone(), true, 0.8),
        observed(1, b.clone(), true, 0.5),
    ]);
    rows.update(now, &loud, None, &Selection::All, &all);
    // 观察快照会短暂保留已结束的流，界面应立即移除。
    let mut ended = observed(1, b, false, 0.0);
    ended.open = false;
    let quiet = observation(vec![observed(0, a, true, 0.0), ended]);
    let shown = rows.update(now, &quiet, None, &Selection::All, &all);
    assert_eq!(slots(&shown), [0]);
    assert!((shown[0].level - 0.8 * LEVEL_FALL).abs() < 1e-6);
    for _ in 0..40 {
        rows.update(now, &quiet, None, &Selection::All, &all);
    }
    assert_eq!(
        rows.update(now, &quiet, None, &Selection::All, &all)[0].level,
        0.0
    );
}

#[test]
fn capture_state_follows_the_selection_and_the_rule() {
    let mut rows = Rows::default();
    let [discord, unknown, other, silent] =
        attributions(&[0, 1, 2, 3], &[(0, "Discord.exe"), (2, "chrome.exe")])
            .try_into()
            .unwrap();
    let streams = observation(vec![
        observed(0, discord, true, 0.5),
        observed(1, unknown, true, 0.5),
        observed(2, other, true, 0.5),
        // 只收到过静音块：与顶部的计数一致，不算来源未定。
        observed(3, silent, true, 0.0),
    ]);
    let include = rule(CaptureMode::Include, &["discord.exe"]);
    let selection = Selection::Streams([key(0)].into());
    let engine = engine(&[(0, StreamState::Receiving)]);
    let shown = rows.update(
        Instant::now(),
        &streams,
        Some(&engine),
        &selection,
        &include,
    );
    let capture: Vec<_> = shown.iter().map(|r| r.capture).collect();
    assert_eq!(
        capture,
        [
            StreamCapture::Recorded,
            StreamCapture::Undecided,
            StreamCapture::OutOfScope,
            StreamCapture::Silent,
        ]
    );
    assert_eq!(
        shown[0].source,
        Source::Confirmed {
            app: app("Discord.exe"),
            by: ConfirmedBy::User
        }
    );
    assert_eq!(shown[1].source, Source::Unknown);
    assert!(shown[0].stats.as_ref().is_some_and(|s| s.drift_ppm == 1.5));
    assert!(shown[1].stats.is_none());

    // 逐流选择不按应用判定：未勾选即不在范围。
    let per_stream = rule(CaptureMode::PerStream, &[]);
    let shown = rows.update(Instant::now(), &streams, None, &selection, &per_stream);
    assert_eq!(shown[1].capture, StreamCapture::OutOfScope);
}

#[test]
fn recorded_streams_the_observer_has_not_seen_are_listed() {
    let mut rows = Rows::default();
    let engine = engine(&[(5, StreamState::Receiving), (6, StreamState::Draining)]);
    let empty = observation(Vec::new());
    let shown = rows.update(
        Instant::now(),
        &empty,
        Some(&engine),
        &Selection::All,
        &rule(CaptureMode::All, &[]),
    );
    assert_eq!(slots(&shown), [5]);
    assert_eq!(shown[0].source, Source::Unknown);
    assert_eq!(shown[0].capture, StreamCapture::Recorded);
    assert!(shown[0].receiving);
}
