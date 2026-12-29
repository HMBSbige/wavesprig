#![cfg(test)]

//! 在 Local 命名空间用独立端点驱动真实的共享段、会话线程与引擎。

use std::hash::{BuildHasher, RandomState};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use wavesprig_core::{ChannelMask, EndpointId, OutputLayout, StreamFormat};
use wavesprig_session::{
    AudioBlock, CaptureScope, CaptureState, EndpointChoice, HubState, Phase, Session,
    SessionConfig, SessionError, SessionStatus, SettingsSource, StopReason, StreamState,
};
use wavesprig_settings::{LimiterSettings, RouteSettings, Settings, VolumeFollow};
use wavesprig_shm::{is_process_alive, open_writer, qpc_frequency, qpc_now};
use wavesprig_transport::{BlockInfo, Samples};
use wavesprig_win::Endpoints;

const RATE: u32 = 48_000;
const LEFT: f32 = 0.25;
const RIGHT: f32 = -0.5;

fn random_endpoint() -> EndpointId {
    let state = RandomState::new();
    EndpointId::from_u128(u128::from(state.hash_one(1)) << 64 | u128::from(state.hash_one(2)))
}

fn plain_route() -> RouteSettings {
    RouteSettings {
        limiter: LimiterSettings {
            enabled: false,
            ..LimiterSettings::default()
        },
        ..RouteSettings::default()
    }
}

fn feed(endpoint: EndpointId, stop: &AtomicBool, paused: &AtomicBool) {
    let (_hub, writer) = open_writer(endpoint, None).unwrap();
    let format = StreamFormat::new(RATE, 2, ChannelMask::STEREO).unwrap();
    let mut stream = writer
        .open_stream(format, qpc_now(), is_process_alive)
        .unwrap();
    let block: Vec<f32> = [LEFT, RIGHT].repeat(480);
    let start = Instant::now();
    let mut position = 0;
    while !stop.load(Ordering::Relaxed) {
        let due = (start.elapsed().as_secs_f64() * f64::from(RATE)) as u64;
        if paused.load(Ordering::Relaxed) {
            position = due;
        }
        while position + 480 <= due {
            let info = BlockInfo {
                frames: 480,
                qpc: qpc_now(),
                engine_time: None,
                discontinuity: false,
            };
            // SAFETY: `block` 恰有 480 帧立体声。
            unsafe { stream.push(Samples::Interleaved(block.as_ptr()), info) }.unwrap();
            position += 480;
        }
        thread::sleep(Duration::from_millis(2));
    }
}

struct Host {
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Host {
    fn start(endpoint: EndpointId) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(false));
        let thread = thread::spawn({
            let (stop, paused) = (Arc::clone(&stop), Arc::clone(&paused));
            move || feed(endpoint, &stop, &paused)
        });
        Self {
            stop,
            paused,
            thread: Some(thread),
        }
    }

    fn pause(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[derive(Debug)]
struct Seen {
    time: u64,
    frame: i64,
    frames: usize,
    layout: OutputLayout,
    means: Vec<f32>,
    delivered: u64,
}

fn summarize(block: &AudioBlock<'_>) -> Seen {
    Seen {
        time: block.time.ticks(),
        frame: block.frame,
        frames: block.frames,
        layout: block.layout,
        means: (0..block.channels())
            .map(|c| block.channel(c).iter().sum::<f32>() / block.frames as f32)
            .collect(),
        delivered: qpc_now().ticks(),
    }
}

fn config(endpoint: EndpointId) -> SessionConfig {
    SessionConfig {
        endpoint: EndpointChoice::Fixed(endpoint),
        sample_rate: RATE,
        settings: SettingsSource::Fixed(plain_route()),
        scope: CaptureScope::default(),
    }
}

fn start(config: SessionConfig) -> (Session, Receiver<Seen>) {
    let (tx, rx) = mpsc::channel();
    let session = Session::start(config, move |block: &AudioBlock<'_>| {
        let _ = tx.send(summarize(block));
        Ok(())
    })
    .unwrap();
    (session, rx)
}

fn wait_for(session: &Session, what: &str, mut done: impl FnMut(&SessionStatus) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let status = session.status();
        if done(&status) {
            return;
        }
        assert!(Instant::now() < deadline, "等待{what}超时：{status:#?}");
        thread::sleep(Duration::from_millis(20));
    }
}

/// 丢弃已收到的块，再收集 `duration` 内的块。
fn collect(rx: &Receiver<Seen>, duration: Duration) -> Vec<Seen> {
    while rx.try_recv().is_ok() {}
    let deadline = Instant::now() + duration;
    let mut seen = Vec::new();
    while let Some(left) = deadline.checked_duration_since(Instant::now())
        && let Ok(block) = rx.recv_timeout(left)
    {
        seen.push(block);
    }
    seen
}

fn assert_level(blocks: &[Seen], expected: [f32; 2]) {
    assert!(!blocks.is_empty());
    for block in blocks {
        for (mean, want) in block.means.iter().zip(expected) {
            assert!(
                (mean - want).abs() < 2e-3,
                "电平 {mean}，期望 {want}：{block:?}"
            );
        }
    }
}

fn assert_timeline(blocks: &[Seen]) {
    assert!(blocks.len() >= 2);
    let frequency = qpc_frequency().hz();
    let block_frames = i64::from(RATE / 100);
    let block_ticks = block_frames as f64 * (frequency as f64 / f64::from(RATE));
    // Engine::next_block 仅在积压超过半秒时按整块跳帧。
    // 阈值处向下取整是合法跳帧的下界，沿用 QPC 换算以涵盖浮点舍入。
    let min_skipped = (0.5 * frequency as f64 / block_ticks) as i64 * block_frames;
    for [a, b] in blocks.array_windows() {
        let frames = b.frame - a.frame;
        let skipped = frames - a.frames as i64;
        assert!(
            skipped == 0 || (skipped >= min_skipped && skipped % block_frames == 0),
            "非预期跳帧 {skipped}（合法跳帧至少 {min_skipped}）：{a:?} -> {b:?}"
        );
        let expected = frames as u64 * frequency / u64::from(RATE);
        assert!((b.time - a.time).abs_diff(expected) <= 1);
    }
}

#[test]
fn receives_host_data_with_continuous_timestamps() {
    let endpoint = random_endpoint();
    let host = Host::start(endpoint);
    let (session, rx) = start(config(endpoint));
    wait_for(&session, "接收", |s| s.phase() == Phase::Receiving);
    thread::sleep(Duration::from_millis(300));
    let blocks = collect(&rx, Duration::from_secs(1));
    assert!((95..=105).contains(&blocks.len()), "{} 块", blocks.len());
    assert_level(&blocks, [LEFT, RIGHT]);
    assert_timeline(&blocks);
    for [a, b] in blocks.array_windows() {
        assert_eq!(b.frame, a.frame + a.frames as i64);
    }

    let frequency = qpc_frequency().hz();
    // 时间戳是经过分流点的时刻，不是交付时刻。
    for block in &blocks {
        assert_eq!((block.frames, block.layout), (480, OutputLayout::Stereo));
        let lag_ms = (block.delivered - block.time) as f64 * 1000.0 / frequency as f64;
        assert!((50.0..=60.0).contains(&lag_ms), "交付滞后 {lag_ms} ms");
    }

    let status = session.status();
    assert_eq!(status.endpoint, Some(endpoint));
    assert_eq!(status.deployed, Some(false));
    let hub = status.hub.unwrap();
    assert_eq!((hub.streams_opened, hub.failures), (1, 0));
    drop(host);
    wait_for(&session, "流结束", |s| s.phase() == Phase::Waiting);
}

#[test]
fn open_stream_without_data_waits_for_playback() {
    let endpoint = random_endpoint();
    let host = Host::start(endpoint);
    let (session, _rx) = start(config(endpoint));
    wait_for(&session, "接收", |s| s.phase() == Phase::Receiving);
    host.pause(true);
    wait_for(&session, "暂停后等待", |s| s.phase() == Phase::Waiting);
    let engine = session.status().engine.unwrap();
    assert_eq!(engine.hub, HubState::Idle);
    let states: Vec<_> = engine.streams.iter().map(|s| s.state).collect();
    assert_eq!(states, [StreamState::Idle]);
    host.pause(false);
    wait_for(&session, "恢复接收", |s| s.phase() == Phase::Receiving);
}

#[test]
fn recovers_after_the_capture_thread_stalls() {
    let endpoint = random_endpoint();
    let _host = Host::start(endpoint);
    let (tx, rx) = mpsc::channel();
    let (release, paused) = mpsc::channel();
    let (entered, ready) = mpsc::channel();
    let mut pauses = [OutputLayout::Stereo, OutputLayout::Surround51]
        .into_iter()
        .peekable();
    let session = Session::start(config(endpoint), move |block| {
        if pauses.next_if_eq(&block.layout).is_some() {
            let _ = entered.send(());
            let _ = paused.recv();
        }
        let _ = tx.send(summarize(block));
        Ok(())
    })
    .unwrap();
    // 先于 session 析构，断言失败时也能解除阻塞再等待采集线程退出。
    let resume = move || release.send(()).unwrap();
    // 即便首块尚未交回，采集线程也已启动，必须能检测到卡住。
    ready.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(session.status().capture.state, CaptureState::Running);
    resume();
    wait_for(&session, "接收", |s| s.phase() == Phase::Receiving);
    // 在新布局的首块阻塞，再切回原布局。旧快照值相同，但未采纳最后一次请求。
    session.set_settings(SettingsSource::Fixed(RouteSettings {
        output_layout: OutputLayout::Surround51,
        ..plain_route()
    }));
    ready.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(
        session.status().route.output_layout,
        OutputLayout::Surround51
    );
    session.set_settings(SettingsSource::Fixed(plain_route()));
    wait_for(&session, "控制线程已恢复原布局", |s| {
        s.route == plain_route()
    });
    let status = session.status();
    assert!(status.pending || status.capture.stalled);
    wait_for(&session, "报告卡住", |s| s.capture.stalled);
    assert_eq!(
        session.status().phase(),
        Phase::Error(SessionError::Stalled)
    );
    resume();
    wait_for(&session, "恢复", |s| {
        !s.pending && s.phase() == Phase::Receiving
    });
    thread::sleep(Duration::from_millis(300));
    let seen: Vec<_> = rx.try_iter().collect();
    assert_timeline(&seen);
    let jump = seen
        .array_windows()
        .position(|[a, b]| b.frame > a.frame + a.frames as i64)
        .expect("挂起后应跳过积压的帧")
        + 1;
    let frequency = qpc_frequency().hz();
    let ticks = seen[jump].time - seen[jump - 1].time;
    let gap = ticks * 1000 / frequency;
    assert!(gap >= 500, "跳过 {gap} ms");
    assert_level(&seen[jump + 20..], [LEFT, RIGHT]);
}

#[test]
fn missing_hub_reports_not_enabled_and_outputs_silence() {
    let endpoint = random_endpoint();
    let (session, rx) = start(config(endpoint));
    wait_for(&session, "未启用", |s| s.phase() == Phase::NotEnabled);
    let blocks = collect(&rx, Duration::from_millis(300));
    assert_level(&blocks, [0.0, 0.0]);
    let engine = session.status().engine.unwrap();
    assert!(matches!(engine.hub, HubState::WaitingForHub { .. }));
}

fn save(path: &Path, endpoint: EndpointId, route: RouteSettings) {
    let mut settings = Settings::default();
    settings.endpoints.insert(endpoint, route);
    settings.save(path).unwrap();
}

#[test]
fn settings_file_hot_reloads_and_keeps_last_good_on_error() {
    let endpoint = random_endpoint();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    let quiet = RouteSettings {
        output_gain_db: -6.0,
        volume_follow: VolumeFollow::Mute,
        ..plain_route()
    };
    save(&path, endpoint, quiet);
    let _host = Host::start(endpoint);
    let (session, rx) = start(SessionConfig {
        settings: SettingsSource::File(path.clone()),
        ..config(endpoint)
    });
    wait_for(&session, "接收", |s| {
        s.phase() == Phase::Receiving && !s.pending
    });
    assert_eq!(session.status().route, quiet);
    assert!(session.status().volume.error.is_some());
    thread::sleep(Duration::from_millis(300));
    let half = 10f32.powf(-6.0 / 20.0);
    assert_level(
        &collect(&rx, Duration::from_millis(300)),
        [LEFT * half, RIGHT * half],
    );

    let surround = RouteSettings {
        output_layout: OutputLayout::Surround51,
        ..plain_route()
    };
    save(&path, endpoint, surround);
    wait_for(&session, "热加载", |s| s.route == surround);
    assert!(session.status().volume.error.is_none());
    thread::sleep(Duration::from_millis(100));
    let blocks = collect(&rx, Duration::from_millis(300));
    assert!(blocks.iter().all(|b| b.layout == OutputLayout::Surround51));
    assert_level(&blocks, [LEFT, RIGHT]);
    for block in &blocks {
        assert!(block.means[2..].iter().all(|m| m.abs() < 1e-6));
    }

    std::fs::write(&path, b"{ broken").unwrap();
    wait_for(&session, "报告设置错误", |s| {
        s.settings_error.is_some()
    });
    assert_eq!(session.status().route, surround);

    session.set_settings(SettingsSource::File(path.clone()));
    wait_for(&session, "确认原文件监听", |s| !s.pending);
    assert_eq!(session.status().route, surround);
    assert!(session.status().settings_error.is_some());

    session.set_settings(SettingsSource::Fixed(plain_route()));
    wait_for(&session, "确认固定设置", |s| !s.pending);
    assert_eq!(session.status().route, plain_route());
    assert!(session.status().settings_error.is_none());

    save(&path, endpoint, quiet);
    thread::sleep(Duration::from_millis(100));
    let blocks = collect(&rx, Duration::from_millis(600));
    assert!(blocks.iter().all(|b| b.layout == OutputLayout::Stereo));
    assert_level(&blocks, [LEFT, RIGHT]);
    assert_eq!(session.status().route, plain_route());

    // 重新跟随时读取最新文件，但不能重建引擎、重置帧号或时间戳。
    session.set_settings(SettingsSource::File(path));
    wait_for(&session, "确认重新跟随文件", |s| !s.pending);
    assert_eq!(session.status().route, quiet);
    assert!(session.status().settings_error.is_none());
    assert!(session.status().volume.error.is_some());
    let mut switched = blocks;
    switched.extend(rx.try_iter());
    for _ in 0..20 {
        switched.push(rx.recv_timeout(Duration::from_secs(2)).unwrap());
    }
    assert_timeline(&switched);
    assert_level(
        &collect(&rx, Duration::from_millis(300)),
        [LEFT * half, RIGHT * half],
    );
}

#[test]
fn first_settings_file_read_falls_back_to_defaults_and_recovers() {
    let endpoint = random_endpoint();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    for settings in [
        SettingsSource::File(path.clone()),
        SettingsSource::Fixed(plain_route()),
    ] {
        std::fs::write(&path, b"{ broken").unwrap();
        let (session, _rx) = start(SessionConfig {
            settings,
            ..config(endpoint)
        });
        wait_for(&session, "初始设置", |s| !s.pending);
        session.set_settings(SettingsSource::File(path.clone()));
        wait_for(&session, "确认首次文件读取", |s| !s.pending);
        assert_eq!(session.status().route, RouteSettings::default());
        assert!(session.status().settings_error.is_some());

        save(&path, endpoint, plain_route());
        wait_for(&session, "文件恢复后清错", |s| {
            s.route == plain_route() && s.settings_error.is_none() && !s.pending
        });
    }
}

#[test]
fn sink_error_and_panic_stop_the_session() {
    let endpoint = random_endpoint();
    let config = SessionConfig {
        sample_rate: 44_100,
        ..config(endpoint)
    };
    let mut count = 0;
    let session = Session::start(config.clone(), move |block| {
        assert_eq!(block.frames, 441);
        count += 1;
        if count == 3 {
            Err("磁盘已满".into())
        } else {
            Ok(())
        }
    })
    .unwrap();
    wait_for(&session, "sink 出错", |s| {
        matches!(s.capture.state, CaptureState::Stopped(_))
    });
    let status = session.status();
    assert_eq!(
        status.capture.state,
        CaptureState::Stopped(StopReason::Sink("磁盘已满".into()))
    );
    assert_eq!(
        status.phase(),
        Phase::Error(SessionError::Stopped(StopReason::Sink("磁盘已满".into())))
    );
    drop(session);

    let session = Session::start(config, |_| panic!("测试 panic")).unwrap();
    wait_for(&session, "sink panic", |s| {
        matches!(s.capture.state, CaptureState::Stopped(_))
    });
    assert_eq!(
        session.status().capture.state,
        CaptureState::Stopped(StopReason::SinkPanicked("测试 panic".into()))
    );
    drop(session);
}

#[test]
fn session_can_be_released_from_inside_the_sink() {
    let slot: Arc<Mutex<Option<Session>>> = Arc::default();
    let (tx, rx) = mpsc::channel();
    let session = Session::start(config(random_endpoint()), {
        let slot = Arc::clone(&slot);
        move |_| {
            if let Some(session) = slot.lock().unwrap().take() {
                drop(session);
                let _ = tx.send(());
            }
            Ok(())
        }
    })
    .unwrap();
    *slot.lock().unwrap() = Some(session);
    rx.recv_timeout(Duration::from_secs(5))
        .expect("sink 内释放会话不应死锁");
}

#[test]
fn stop_is_prompt_and_rejects_bad_rates() {
    let (session, _rx) = start(config(random_endpoint()));
    wait_for(&session, "运行", |s| {
        s.capture.state == CaptureState::Running
    });
    let started = Instant::now();
    drop(session);
    assert!(started.elapsed() < Duration::from_millis(500));

    let result = Session::start(
        SessionConfig {
            sample_rate: 1000,
            ..config(random_endpoint())
        },
        |_| Ok(()),
    );
    assert!(result.is_err());
}

fn following_volume(endpoint: EndpointChoice) -> Session {
    Session::start(
        SessionConfig {
            endpoint,
            sample_rate: RATE,
            settings: SettingsSource::Fixed(RouteSettings {
                volume_follow: VolumeFollow::MuteAndVolume,
                ..plain_route()
            }),
            scope: CaptureScope::default(),
        },
        |_| Ok(()),
    )
    .unwrap()
}

#[test]
fn default_endpoint_and_volume_follow_use_the_system_state() {
    let endpoints = Endpoints::new().unwrap();
    let Some(default) = endpoints.default_endpoint().unwrap() else {
        return;
    };
    let session = following_volume(EndpointChoice::Default);
    wait_for(&session, "读到默认设备音量", |s| {
        s.volume.level.is_some()
    });
    let status = session.status();
    assert_eq!(status.endpoint, Some(default));
    let level = status.volume.level.unwrap();
    let expected = if level.muted {
        0.0
    } else {
        10f32.powf((level.db - level.max_db).min(0.0) / 20.0)
    };
    assert!((status.volume.gain - expected).abs() < 1e-6);
    assert!(status.control_error.is_none());
}

#[test]
fn volume_follow_of_a_missing_endpoint_reports_and_keeps_gain() {
    let session = following_volume(EndpointChoice::Fixed(random_endpoint()));
    wait_for(&session, "报告音量订阅失败", |s| {
        s.volume.error.is_some()
    });
    assert_eq!(session.status().volume.gain, 1.0);
}
