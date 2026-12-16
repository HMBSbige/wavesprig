//! 在 Local 命名空间用独立端点驱动真实的共享段、会话线程与引擎。

use std::env;
use std::hash::{BuildHasher, RandomState};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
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

const CHILD: &str = "WAVESPRIG_SESSION_HOST";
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

fn feed(endpoint: EndpointId, stop: &AtomicBool, paused: &AtomicBool, until: Instant) {
    let (_hub, writer) = open_writer(endpoint, std::iter::empty::<&str>()).unwrap();
    let format = StreamFormat::new(RATE, 2, ChannelMask::STEREO).unwrap();
    let mut stream = writer
        .open_stream(format, qpc_now(), is_process_alive)
        .unwrap();
    let block: Vec<f32> = [LEFT, RIGHT].repeat(480);
    let start = Instant::now();
    let mut position = 0;
    while !stop.load(Ordering::Relaxed) && Instant::now() < until {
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
            move || {
                let until = Instant::now() + Duration::from_secs(60);
                feed(endpoint, &stop, &paused, until)
            }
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

// 子进程退出前不能关闭 stdout 的读端。
struct ChildHost {
    child: Child,
    _stdout: BufReader<ChildStdout>,
}

impl ChildHost {
    fn start(endpoint: EndpointId, seconds: u32) -> Self {
        let mut child = Command::new(env::current_exe().unwrap())
            .args(["--exact", "child_host", "--ignored", "--nocapture"])
            .args(["--test-threads", "1"])
            .env(CHILD, format!("{endpoint} {seconds}"))
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let ready = (&mut stdout)
            .lines()
            .map_while(Result::ok)
            .any(|line| line.contains("HOST READY"));
        assert!(ready, "子进程宿主没有启动");
        Self {
            child,
            _stdout: stdout,
        }
    }

    fn wait(mut self) {
        assert!(self.child.wait().unwrap().success());
    }
}

impl Drop for ChildHost {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
#[ignore = "子进程宿主入口，由其他测试启动"]
fn child_host() {
    let Ok(task) = env::var(CHILD) else {
        return;
    };
    let (endpoint, seconds) = task.split_once(' ').unwrap();
    let endpoint: EndpointId = endpoint.parse().unwrap();
    let seconds: u64 = seconds.parse().unwrap();
    println!("HOST READY");
    let never = AtomicBool::new(false);
    feed(
        endpoint,
        &never,
        &never,
        Instant::now() + Duration::from_secs(seconds),
    );
}

#[derive(Clone, Debug)]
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

    let frequency = qpc_frequency().hz();
    for [a, b] in blocks.array_windows() {
        assert_eq!((a.frames, a.layout), (480, OutputLayout::Stereo));
        assert_eq!(b.frame, a.frame + 480);
        let step = b.time - a.time;
        let expected = 480 * frequency / u64::from(RATE);
        assert!(
            step.abs_diff(expected) <= 1,
            "时间戳步长 {step}，期望 {expected}"
        );
    }
    // 时间戳是经过分流点的时刻，不是交付时刻。
    for block in &blocks {
        let lag_ms = (block.delivered - block.time) as f64 * 1000.0 / frequency as f64;
        assert!((50.0..=60.0).contains(&lag_ms), "交付滞后 {lag_ms} ms");
    }

    let status = session.status();
    assert_eq!(status.endpoint, Some(endpoint));
    assert_eq!(status.deployed, Some(false));
    let hub = status.hub.unwrap();
    assert_eq!((hub.streams_opened, hub.failures), (1, 0));
    assert!(status.capture.mmcss_error.is_none(), "{status:#?}");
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
    let stall = Arc::new(AtomicBool::new(false));
    let session = Session::start(config(endpoint), {
        let stall = Arc::clone(&stall);
        move |block: &AudioBlock<'_>| {
            if stall.swap(false, Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(1200));
            }
            let _ = tx.send(summarize(block));
            Ok(())
        }
    })
    .unwrap();
    wait_for(&session, "接收", |s| s.phase() == Phase::Receiving);
    thread::sleep(Duration::from_millis(300));
    while rx.try_recv().is_ok() {}
    stall.store(true, Ordering::Relaxed);
    wait_for(&session, "报告卡住", |s| s.capture.stalled);
    assert!(matches!(session.status().phase(), Phase::Error(_)));
    wait_for(&session, "恢复", |s| {
        !s.capture.stalled && s.phase() == Phase::Receiving
    });
    thread::sleep(Duration::from_millis(300));
    let seen: Vec<_> = rx.try_iter().collect();
    let jump = seen
        .windows(2)
        .position(|pair| pair[1].frame > pair[0].frame + pair[0].frames as i64)
        .expect("挂起后应跳过积压的帧")
        + 1;
    let frequency = qpc_frequency().hz();
    let ticks = seen[jump].time - seen[jump - 1].time;
    let frames = (seen[jump].frame - seen[jump - 1].frame) as u64;
    assert!(ticks.abs_diff(frames * frequency / u64::from(RATE)) <= 1);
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

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let dir = env::temp_dir().join(format!("wavesprig-session-{}", random_endpoint()));
        std::fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn save(path: &Path, endpoint: EndpointId, route: RouteSettings) {
    let mut settings = Settings::default();
    settings.endpoints.insert(endpoint, route);
    settings.save(path).unwrap();
}

#[test]
fn settings_file_hot_reloads_and_keeps_last_good_on_error() {
    let endpoint = random_endpoint();
    let dir = TempDir::new();
    let path = dir.0.join("settings.json");
    let quiet = RouteSettings {
        output_gain_db: -6.0,
        ..plain_route()
    };
    save(&path, endpoint, quiet);
    let _host = Host::start(endpoint);
    let (session, rx) = start(SessionConfig {
        settings: SettingsSource::File(path.clone()),
        ..config(endpoint)
    });
    wait_for(&session, "接收", |s| s.phase() == Phase::Receiving);
    assert_eq!(session.status().route, quiet);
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

    session.set_route(plain_route());
    wait_for(&session, "固定设置", |s| {
        s.route == plain_route() && s.settings_error.is_none()
    });
    thread::sleep(Duration::from_millis(100));
    let blocks = collect(&rx, Duration::from_millis(300));
    assert!(blocks.iter().all(|b| b.layout == OutputLayout::Stereo));
    assert_level(&blocks, [LEFT, RIGHT]);
}

#[test]
fn host_exit_and_restart_are_followed() {
    let endpoint = random_endpoint();
    let (session, rx) = start(config(endpoint));
    let first = ChildHost::start(endpoint, 2);
    wait_for(&session, "接收第一个宿主", |s| {
        s.phase() == Phase::Receiving
    });
    let host = session.status().engine.unwrap().host.unwrap();
    assert_ne!(host.pid, std::process::id());
    first.wait();
    wait_for(&session, "宿主退出", |s| {
        s.engine
            .as_ref()
            .is_some_and(|e| matches!(e.hub, HubState::WaitingForHub { .. }) && e.host.is_none())
    });
    let _second = ChildHost::start(endpoint, 30);
    wait_for(&session, "接收第二个宿主", |s| {
        s.phase() == Phase::Receiving && s.engine.as_ref().unwrap().host.unwrap() != host
    });
    thread::sleep(Duration::from_millis(300));
    assert_level(&collect(&rx, Duration::from_millis(300)), [LEFT, RIGHT]);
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
