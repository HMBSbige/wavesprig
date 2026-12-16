//! 电平匹配：合成的语音、音乐、游戏包络，加增益、延迟、压缩、漏采、噪声与一会话多流。
mod common;

use common::*;
use wavesprig_core::App;
use wavesprig_identify::{Identifier, Session, SessionId, SessionState, Status};

const PERIOD_MS: u64 = 10;

fn db(lin: f32) -> f32 {
    20.0 * lin.max(1e-9).log10()
}

fn lin(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

#[derive(Clone, Copy, Debug)]
enum Content {
    Speech,
    Music,
    Game,
    Tone,
    Beep,
    Silence,
}

/// 每个 10 ms 周期的峰值（线性）。
fn envelope(content: Content, periods: usize, rng: &mut Prng) -> Vec<f32> {
    let mut env = vec![0f32; periods];
    match content {
        Content::Speech => {
            let mut p = rng.below(0, 50) as usize;
            while p < periods {
                let phrase_end = p + rng.below(100, 400) as usize;
                while p < phrase_end.min(periods) {
                    let len = rng.below(12, 30) as usize;
                    let level = rng.range(-26.0, -10.0) as f32;
                    for k in 0..len.min(periods - p) {
                        let shape = if k < 2 {
                            -6.0 * (2 - k) as f32
                        } else {
                            -18.0 * k as f32 / len as f32
                        };
                        env[p + k] = lin(level + shape);
                    }
                    p += len;
                }
                p += rng.below(20, 120) as usize;
            }
        }
        Content::Music => {
            let beat = rng.below(40, 67) as usize;
            let phase = rng.below(0, beat as u64) as usize;
            let base = rng.range(-16.0, -8.0) as f32;
            let mut drift = 0f32;
            for (p, v) in env.iter_mut().enumerate() {
                drift = (drift + rng.range(-0.1, 0.1) as f32).clamp(-4.0, 4.0);
                let k = (p + phase) % beat;
                let half = (p + phase + beat / 2) % beat;
                let accent = 7.0 * (-(k as f32) / 6.0).exp() + 3.0 * (-(half as f32) / 3.0).exp();
                *v = lin(base + drift - 5.0 + accent);
            }
        }
        Content::Game => {
            let ambient = rng.range(-42.0, -30.0) as f32;
            let mut p = 0;
            loop {
                p += (-(rng.unit().max(1e-9)).ln() * 70.0) as usize;
                if p >= periods {
                    break;
                }
                let level = lin(rng.range(-20.0, -4.0) as f32);
                let tau = rng.range(5.0, 50.0) as f32;
                for (k, e) in env[p..].iter_mut().take((tau * 6.0) as usize).enumerate() {
                    *e += level * (-(k as f32) / tau).exp();
                }
            }
            for v in &mut env {
                *v = lin(ambient + rng.range(-2.0, 2.0) as f32).max(*v);
            }
        }
        Content::Tone => env.fill(lin(-18.0)),
        Content::Beep => {
            let phase = rng.below(0, 100) as usize;
            for (p, v) in env.iter_mut().enumerate() {
                *v = if (p + phase) % 100 < 50 {
                    lin(-12.0)
                } else {
                    0.0
                };
            }
        }
        Content::Silence => {}
    }
    for v in &mut env {
        if *v > 0.0 {
            *v *= lin(rng.normal() as f32);
        }
    }
    env
}

#[derive(Clone, Copy, Debug)]
enum Meter {
    Normal,
    Muted,
    Missing,
}

struct AppSim {
    app: App,
    session: SessionId,
    streams: Vec<Vec<f32>>,
    meter: Meter,
}

#[derive(Debug)]
struct Scenario {
    apps: &'static [&'static [Content]],
    first_meter: Meter,
    same_envelope: bool,
    seconds: u64,
}

use Content::*;

const fn scenario(apps: &'static [&'static [Content]]) -> Scenario {
    Scenario {
        apps,
        first_meter: Meter::Normal,
        same_envelope: false,
        seconds: 40,
    }
}

const SPEAKERS: Scenario = scenario(&[&[Speech], &[Speech], &[Speech]]);
const AMBIGUOUS: &[Scenario] = &[
    Scenario {
        same_envelope: true,
        ..SPEAKERS
    },
    scenario(&[&[Tone], &[Music]]),
    scenario(&[&[Silence], &[Music]]),
    Scenario {
        first_meter: Meter::Muted,
        ..scenario(&[&[Speech], &[Game]])
    },
    Scenario {
        first_meter: Meter::Missing,
        ..scenario(&[&[Speech], &[Music]])
    },
];

fn run(scenario: &Scenario, seed: u64) -> Vec<bool> {
    let mut rng = Prng::new(seed);
    let periods = (scenario.seconds * 1000 / PERIOD_MS) as usize + 50;
    let shared = scenario
        .same_envelope
        .then(|| envelope(scenario.apps[0][0], periods, &mut rng));
    let apps: Vec<AppSim> = scenario
        .apps
        .iter()
        .enumerate()
        .map(|(i, contents)| AppSim {
            app: app(&format!("app{i}.exe")),
            session: SessionId::new(i as u64 + 1),
            streams: contents
                .iter()
                .map(|&c| match &shared {
                    Some(env) => env
                        .iter()
                        .map(|v| {
                            if *v > 0.0 {
                                v * lin(rng.normal() as f32)
                            } else {
                                0.0
                            }
                        })
                        .collect(),
                    None => envelope(c, periods, &mut rng),
                })
                .collect(),
            meter: if i == 0 {
                scenario.first_meter
            } else {
                Meter::Normal
            },
        })
        .collect();

    // 模拟效果链后的会话混音：固定延迟、增益、压缩、慢变增益与噪声。
    let delay_ms = rng.below(0, 201);
    let meters: Vec<Vec<f32>> = apps
        .iter()
        .map(|a| {
            let gain = rng.range(-20.0, 6.0) as f32;
            let ratio = rng.range(1.0, 4.0) as f32;
            let swing = rng.range(0.0, 4.0) as f32;
            (0..periods)
                .map(|p| {
                    let sum: f32 = a.streams.iter().map(|s| s[p]).sum();
                    if sum <= 0.0 || matches!(a.meter, Meter::Muted) {
                        return 0.0;
                    }
                    let x = db(sum) + gain;
                    let compressed = if x > -20.0 {
                        -20.0 + (x + 20.0) / ratio
                    } else {
                        x
                    };
                    let dynamic = swing * (p as f32 * std::f32::consts::TAU / 1500.0).sin();
                    lin(compressed + dynamic + 0.5 * rng.normal() as f32).min(1.0)
                })
                .collect()
        })
        .collect();

    let mut id = Identifier::new(FREQUENCY);
    let mut keys = Vec::new();
    for (a, sim) in apps.iter().enumerate() {
        for s in 0..sim.streams.len() {
            let key = (a * 10 + s) as u32;
            id.stream_opened(key, ms(0));
            keys.push((key, a, s, rng.below(0, PERIOD_MS)));
        }
    }
    let sessions: Vec<_> = apps
        .iter()
        .map(|a| Session {
            id: a.session,
            app: Some(a.app.clone()),
            state: SessionState::Active,
        })
        .collect();
    let mut next_sample = vec![0u64; apps.len()];
    let end = scenario.seconds * 1000;
    for t in 0..end {
        for &(key, a, s, phase) in &keys {
            if t % PERIOD_MS == phase {
                let peak = apps[a].streams[s][(t / PERIOD_MS) as usize];
                id.block(key, ms(t), ms(PERIOD_MS), t * 48, Some(peak));
            }
        }
        for (a, sim) in apps.iter().enumerate() {
            if t < next_sample[a] {
                continue;
            }
            next_sample[a] = t + rng.below(17, 24);
            if !id.needs_levels().contains(&sim.session)
                || matches!(sim.meter, Meter::Missing)
                || rng.chance(0.03)
            {
                continue;
            }
            // 采样读到的是最近一个设备周期的峰值，相邻两次之间的周期会漏掉。
            let period = t.saturating_sub(delay_ms) / PERIOD_MS;
            id.session_level(sim.session, ms(t), meters[a][period as usize]);
        }
        if t % 500 == 250 {
            id.snapshot(&snapshot(t, t + 1, sessions.clone()));
        }
        if t % 20 == 0 {
            id.advance(ms(t));
            for &(key, a, ..) in &keys {
                if let Status::Guessed(guess) = id.attribution(key).unwrap().status() {
                    assert_eq!(guess, &apps[a].app, "{scenario:?}, seed {seed}, {t} ms");
                }
            }
        }
    }
    keys.iter()
        .map(|&(key, a, ..)| {
            let guess = id.attribution(key).unwrap().guess();
            assert!(
                guess.is_none_or(|app| app == &apps[a].app),
                "{scenario:?}, seed {seed}"
            );
            guess.is_some()
        })
        .collect()
}

#[test]
fn matching_never_guesses_wrong() {
    let mixed = scenario(&[&[Speech], &[Music], &[Game]]);
    let cases = [
        scenario(&[&[Music], &[Music]]),
        scenario(&[&[Game], &[Game]]),
        scenario(&[&[Beep], &[Beep], &[Beep]]),
        scenario(&[&[Music, Game], &[Speech], &[Game]]),
        scenario(&[&[Game, Music], &[Game], &[Game]]),
        Scenario {
            first_meter: Meter::Muted,
            ..scenario(&[&[Game], &[Game], &[Music]])
        },
        Scenario {
            seconds: 6,
            ..mixed
        },
        mixed,
    ];
    for scenario in cases.iter().chain(AMBIGUOUS) {
        for seed in 0..12 {
            run(scenario, seed * 7919 + 17);
        }
    }
}

#[test]
fn distinct_envelopes_are_usually_identified() {
    let correct = (0..12)
        .flat_map(|seed| run(&SPEAKERS, seed * 7919 + 17))
        .filter(|&v| v)
        .count();
    assert!(correct * 10 >= 12 * 3 * 9, "{correct}/36");
}

#[test]
fn ambiguous_streams_stay_unknown() {
    for scenario in AMBIGUOUS {
        for seed in 0..6 {
            assert!(!run(scenario, seed)[0], "{scenario:?}, seed {seed}");
        }
    }
}
