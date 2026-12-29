use std::cell::Cell;
use std::env;
use std::io::{BufRead, BufReader};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use wavesprig_core::{ProcessIdentity, Qpc, QpcFrequency, StreamFormat};
use wavesprig_identify::{Identifier, Session, SessionId, SessionState, Snapshot, Status};

use super::*;
use crate::testing::*;
use crate::{AttributionStatus, HubState, Phase};

const ENDPOINT: EndpointId = EndpointId::from_u128(0x5c09_e000_0000_4000_8000_0000_0000_0001);
use SessionState::{Active, Inactive};

thread_local! {
    // 让观察线程在 set 取范围锁前发布新快照。
    pub(super) static BEFORE_SET: Cell<Option<Box<dyn FnOnce()>>> = const { Cell::new(None) };
}

fn ms(t: u64) -> Qpc {
    Qpc::from_ticks(t * 10_000)
}

struct Prng(u64);

impl Prng {
    fn unit(&mut self) -> f32 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 40) as f32 / (1u64 << 24) as f32
    }
}

fn speech(periods: usize, rng: &mut Prng) -> Vec<f32> {
    let mut env = vec![0.0; periods];
    let mut p = 0;
    while p < periods {
        for _ in 0..3 + (rng.unit() * 8.0) as usize {
            let len = 12 + (rng.unit() * 18.0) as usize;
            let level = -26.0 + rng.unit() * 16.0;
            for k in 0..len.min(periods.saturating_sub(p)) {
                env[p + k] = 10f32.powf((level - 18.0 * k as f32 / len as f32) / 20.0);
            }
            p += len;
        }
        p += 20 + (rng.unit() * 100.0) as usize;
    }
    env
}

fn stream_key(slot: usize) -> StreamKey {
    StreamKey {
        slot,
        generation: 1,
        owner: ProcessIdentity { pid: 1, created: 1 },
        opened: ms(0),
    }
}

fn observation(identifier: &Identifier<StreamKey>, key: StreamKey) -> Observation {
    let format = StreamFormat::new(48_000, 2, wavesprig_core::ChannelMask::STEREO).unwrap();
    Observation {
        endpoint: ENDPOINT,
        at: Qpc::default(),
        host: None,
        streams: vec![crate::watch::ObservedStream {
            key,
            format,
            open: true,
            receiving: true,
            peak: 0.0,
            audible: true,
            attribution: identifier.attribution(key).unwrap().clone(),
        }],
        apps: Vec::new(),
        errors: Vec::new(),
    }
}

fn posted_keys(scope: &Scope) -> Option<BTreeSet<StreamKey>> {
    match scope.try_take()?.1 {
        Posted::Streams {
            endpoint: Some(ENDPOINT),
            keys,
        } => Some(keys),
        other => panic!("{other:?}"),
    }
}

#[test]
fn guesses_count_only_when_accepted_and_withdrawals_remove_the_stream() {
    const SECONDS: u64 = 40;
    let key = stream_key(0);
    let mut rng = Prng(0x9e37_79b9_7f4a_7c15);
    let periods = (SECONDS * 100) as usize;
    let own = speech(periods, &mut rng);
    let other = speech(periods, &mut rng);
    let mut identifier = Identifier::new(QpcFrequency::new(10_000_000).unwrap());
    identifier.stream_opened(key, ms(0));
    let scopes = [false, true].map(|accept_guesses| {
        let mut config = rule(CaptureMode::Include, &["a.exe"]);
        config.rule.accept_guesses = accept_guesses;
        let scope = Scope::new(&config);
        scope.try_take();
        scope.set(&config, 0, Some(ENDPOINT), None);
        assert_eq!(posted_keys(&scope), Some(BTreeSet::new()));
        scope
    });
    let session = |id: u64, name: &str, state| Session {
        id: SessionId::new(id),
        app: Some(app(name)),
        state,
    };
    let mut guessed_at = None;
    for t in (0..SECONDS * 1000).step_by(10) {
        let p = (t / 10) as usize;
        // 保持出声区间连续，便于推测后用排除撤回。
        identifier.block(key, ms(t), ms(10), t * 48, Some(own[p].max(1e-3)));
        if t % 20 == 0 {
            for (id, envelope) in [(1, &own), (2, &other)] {
                if identifier.needs_levels().contains(&SessionId::new(id)) {
                    identifier.session_level(SessionId::new(id), ms(t), envelope[p].max(1e-4));
                }
            }
        }
        if t % 200 == 100 {
            let a = if guessed_at.is_some_and(|g| t > g + 1000) {
                Inactive
            } else {
                Active
            };
            identifier.snapshot(&Snapshot {
                started: ms(t),
                finished: ms(t + 1),
                sessions: vec![session(1, "a.exe", a), session(2, "b.exe", Active)],
            });
        }
        if t % 20 != 0 {
            continue;
        }
        identifier.advance(ms(t));
        let status = identifier.attribution(key).unwrap().status();
        if guessed_at.is_none() && status == Status::Guessed(&app("a.exe")) {
            guessed_at = Some(t);
            let observation = observation(&identifier, key);
            for scope in &scopes {
                scope.observe(&observation);
            }
            assert_eq!(posted_keys(&scopes[0]), None, "不采用推测时不录入");
            assert_eq!(posted_keys(&scopes[1]), Some([key].into()));
            assert_eq!(scopes[0].status().undecided, 1);
            assert_eq!(scopes[1].status().undecided, 0);
        }
        if guessed_at.is_some() && !matches!(status, Status::Guessed(_)) {
            assert_eq!(
                status,
                Status::Confirmed {
                    app: &app("b.exe"),
                    by: wavesprig_identify::ConfirmedBy::Exclusion
                }
            );
            let observation = observation(&identifier, key);
            for scope in &scopes {
                scope.observe(&observation);
            }
            assert_eq!(posted_keys(&scopes[0]), None);
            assert_eq!(posted_keys(&scopes[1]), Some(BTreeSet::new()));
            return;
        }
    }
    panic!("未完成推测与撤回，推测时刻：{guessed_at:?}");
}

#[test]
fn selections_apply_only_to_their_endpoint() {
    let other = EndpointId::from_u128(7);
    let keys: BTreeSet<_> = [stream_key(3)].into();
    let only = Posted::Streams {
        endpoint: Some(ENDPOINT),
        keys: keys.clone(),
    };
    assert_eq!(
        only.selection(Some(ENDPOINT)),
        Selection::Streams(keys.clone())
    );
    assert_eq!(
        only.selection(Some(other)),
        Selection::Streams(BTreeSet::new())
    );
    assert_eq!(only.selection(None), Selection::Streams(BTreeSet::new()));
    let any = Posted::Streams {
        endpoint: None,
        keys: keys.clone(),
    };
    assert_eq!(any.selection(Some(other)), Selection::Streams(keys));
}

#[test]
fn only_streams_that_have_sounded_are_undecided() {
    let key = stream_key(0);
    let mut identifier = Identifier::new(QpcFrequency::new(10_000_000).unwrap());
    identifier.stream_opened(key, ms(0));
    let config = rule(CaptureMode::Include, &["a.exe"]);
    let scope = Scope::new(&config);
    scope.set(&config, 0, Some(ENDPOINT), None);
    let mut observation = observation(&identifier, key);
    observation.streams[0].audible = false;
    scope.observe(&observation);
    assert_eq!(scope.status().undecided, 0);
    observation.streams[0].audible = true;
    scope.observe(&observation);
    assert_eq!(scope.status().undecided, 1);
    assert_eq!(
        scope.selection(Some(ENDPOINT)),
        Selection::Streams(BTreeSet::new())
    );
}

#[test]
fn changing_the_scope_never_applies_an_older_observation() {
    let endpoint = random_endpoint();
    let world = Arc::new(World::default());
    let observer = world.registry(None).acquire(endpoint);
    let host = Host::start(endpoint);
    let key = host.open(0);
    wait_until("观察到流", 3 * SECOND, || {
        observer.snapshot().stream(key).cloned()
    });
    let include_a = rule(CaptureMode::Include, &["a.exe"]);
    let scope = Scope::new(&include_a);
    observer.subscribe(Arc::downgrade(&scope) as std::sync::Weak<dyn Subscriber>);
    observer.confirm(key, Some(app("a.exe"))).unwrap();
    wait_until("确认生效", SECOND, || {
        let observation = observer.snapshot();
        (observation.stream(key)?.attribution.user_confirmed() == Some(&app("a.exe"))).then_some(())
    });
    scope.set(&include_a, 0, Some(endpoint), Some(&observer));
    let nothing = Selection::Streams(BTreeSet::new());
    assert_eq!(
        scope.selection(Some(endpoint)),
        Selection::Streams([key].into())
    );

    BEFORE_SET.set(Some(Box::new({
        let (observer, scope, nothing) = (observer.clone(), Arc::clone(&scope), nothing.clone());
        move || {
            observer.confirm(key, Some(app("b.exe"))).unwrap();
            wait_until("按旧规则处理新快照", SECOND, || {
                (scope.selection(Some(endpoint)) == nothing).then_some(())
            });
        }
    })));
    scope.set(
        &rule(CaptureMode::Exclude, &["b.exe"]),
        1,
        Some(endpoint),
        Some(&observer),
    );
    assert_eq!(scope.selection(Some(endpoint)), nothing);
}

#[test]
fn include_mode_never_outputs_undecided_streams() {
    let endpoint = random_endpoint();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("streams.json");
    let world = Arc::new(World::default());
    let registry = world.registry(Some(path.clone()));
    world.set(&[(1, Some("a.exe"), Inactive), (2, Some("b.exe"), Active)]);
    let host = Host::start(endpoint);
    let s0 = host.open(0);
    let s1 = host.play(1);
    let recorder = Recorder::start(&registry, endpoint, CaptureScope::default());
    recorder.wait_for_channel(1, 5 * SECOND);
    assert_eq!(world.connects(), 0, "“全部”不启动观察者");
    assert_eq!(recorder.session.selection(), Selection::All);

    let switched = Instant::now();
    let include = rule(CaptureMode::Include, &["a.exe"]);
    recorder.session.set_scope(include.clone());
    let observer = registry.acquire(endpoint);
    wait_until("流 1 判定为 b", 5 * SECOND, || {
        let observation = observer.snapshot();
        let stream = observation.stream(s1)?;
        let b = app("b.exe");
        matches!(stream.attribution.status(), AttributionStatus::Confirmed { app, .. } if *app == b)
            .then_some(())
    });
    world.set(&[(1, Some("a.exe"), Active), (2, Some("b.exe"), Active)]);
    host.level(0, 0.5);
    let status = wait_until("流 0 来源未定", 5 * SECOND, || {
        let status = recorder.status();
        (status.scope.undecided == 1
            && observer.snapshot().stream(s0).is_some_and(|s| {
                s.audible
                    && matches!(
                        decide(&include.rule, &s.attribution),
                        Some(Decision::Undecided)
                    )
            }))
        .then_some(status)
    });
    assert_eq!(status.phase(), Phase::OutOfScope);
    assert_eq!(
        recorder.session.selection(),
        Selection::Streams(BTreeSet::new())
    );
    std::thread::sleep(2 * SECOND);
    let cut_s1 = recorder.last_of_channel(1, switched).map(|t| t - switched);
    assert!(
        cut_s1.is_none_or(|d| d < Duration::from_millis(60)),
        "切换后流 1 仍在 {cut_s1:?}"
    );
    host.level(1, 0.0);
    world.set(&[(1, Some("a.exe"), Active), (2, Some("b.exe"), Inactive)]);
    let evidence = Instant::now();
    recorder.wait_for_channel(0, 5 * SECOND);
    assert!(recorder.first(0).unwrap() >= evidence);
    let status = wait_until("接收", SECOND, || {
        let status = recorder.status();
        (status.phase() == Phase::Receiving).then_some(status)
    });
    assert_eq!(status.scope.undecided, 0);
    assert_eq!(
        recorder.session.selection(),
        Selection::Streams([s0].into())
    );
    let assert_saved = |stream, app| {
        let saved = wavesprig_settings::Confirmations::load(&path).unwrap();
        assert_eq!(
            saved.streams,
            [wavesprig_settings::Confirmation {
                endpoint,
                stream,
                app
            }]
        );
    };
    let corrected = std::thread::scope(|scope| {
        let held = std::fs::File::create(path.with_added_extension("lock")).unwrap();
        held.try_lock().unwrap();
        let confirm = scope.spawn(|| {
            let corrected = Instant::now();
            observer.confirm(s0, Some(app("b.exe"))).unwrap();
            corrected
        });
        wait_until("写锁释放前本地移出流 0", SECOND / 2, || {
            (recorder.session.selection() == Selection::Streams(BTreeSet::new())).then_some(())
        });
        assert!(!confirm.is_finished(), "同步确认应等待持久化");
        drop(held);
        confirm.join().unwrap()
    });
    assert_saved(s0, app("b.exe"));
    std::thread::sleep(SECOND / 2);
    let removal = recorder
        .last_of_channel(0, corrected)
        .map_or(Duration::ZERO, |t| t - corrected);
    assert!(
        removal < Duration::from_millis(80),
        "更正后 {removal:?} 才移出"
    );
    let restored = Instant::now();
    observer.confirm(s0, None).unwrap();
    recorder.wait_for_channel_after(0, restored, 2 * SECOND);

    host.level(1, 0.5);
    observer.confirm(s1, Some(app("a.exe"))).unwrap();
    let at = Instant::now();
    recorder.wait_for_channel_after(1, at, 2 * SECOND);
    assert_saved(s1, app("a.exe"));
    assert!(matches!(
        observer.confirm(stream_key(9), Some(app("a.exe"))),
        Err(crate::ConfirmError::NoStream(_))
    ));
}

#[test]
fn status_is_pending_until_it_reflects_the_new_scope() {
    let endpoint = random_endpoint();
    let world = Arc::new(World::default());
    let registry = world.registry(None);
    let host = Host::start(endpoint);
    host.play(0);
    let recorder = Recorder::start(&registry, endpoint, CaptureScope::default());
    let settled = || {
        wait_until("状态反映设置", SECOND, || {
            let status = recorder.status();
            (!status.pending).then_some(status)
        })
    };
    assert_ne!(settled().phase(), Phase::Starting);
    recorder.wait_for_channel(0, 5 * SECOND);
    for _ in 0..5 {
        for (scope, phase) in [
            (rule(CaptureMode::Include, &[]), Phase::OutOfScope),
            (CaptureScope::default(), Phase::Receiving),
        ] {
            recorder.session.set_scope(scope);
            assert_eq!(settled().phase(), phase);
        }
    }
    // 端点订阅错误可以恢复。控制线程还在运行时，不能把未处理的新设置当作已生效。
    let shared = &recorder.session.shared;
    lock(&shared.control).error = Some("endpoint subscription".into());
    shared
        .settings_requested
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    assert!(recorder.status().pending);
    // 模拟并发投递时旧代次排到末尾；随后投递路由作为已处理的标记。
    recorder
        .session
        .control_tx
        .send(crate::Message::Scope(rule(CaptureMode::Include, &[]), 1))
        .unwrap();
    let route = wavesprig_settings::RouteSettings {
        output_gain_db: -3.0,
        ..Default::default()
    };
    recorder
        .session
        .set_settings(crate::SettingsSource::Fixed(route));
    wait_until("处理迟到的请求", SECOND, || {
        (recorder.status().route == route).then_some(())
    });
    assert_eq!(recorder.session.selection(), Selection::All);
    assert_eq!(settled().phase(), Phase::Receiving);

    let shared = Arc::clone(&recorder.session.shared);
    drop(recorder);
    let status = crate::status::assemble(&shared);
    assert_eq!(
        status.capture.state,
        crate::CaptureState::Stopped(crate::StopReason::Requested)
    );
    assert_eq!(status.phase(), Phase::Stopped);
}

#[test]
fn exclude_and_per_stream_modes_do_not_carry_over_to_new_streams() {
    let endpoint = random_endpoint();
    let world = Arc::new(World::default());
    let registry = world.registry(None);
    world.set(&[(1, Some("a.exe"), Active), (2, Some("b.exe"), Inactive)]);
    let host = Host::start(endpoint);
    let s0 = host.play(0);
    let excluding = Recorder::start(&registry, endpoint, rule(CaptureMode::Exclude, &["b.exe"]));
    let per_stream = Recorder::start(
        &registry,
        endpoint,
        CaptureScope {
            rule: rule(CaptureMode::PerStream, &[]).rule,
            streams: [s0].into(),
        },
    );
    per_stream.wait_for_channel(0, 2 * SECOND);
    excluding.wait_for_channel(0, 5 * SECOND);

    world.set(&[(1, Some("a.exe"), Active), (3, None, Active)]);
    let s1 = host.play(1);
    std::thread::sleep(2 * SECOND);
    let status = excluding.status();
    assert_eq!(status.scope.undecided, 1, "{status:?}");
    assert_eq!(
        excluding.session.selection(),
        Selection::Streams([s0].into())
    );
    assert!(excluding.first(1).is_none());
    assert!(per_stream.first(1).is_none());

    let observer = registry.acquire(endpoint);
    observer.confirm(s1, Some(app("c.exe"))).unwrap();
    excluding.wait_for_channel(1, 2 * SECOND);

    // 等旧槽位可复用，验证同槽的新流不继承确认或勾选。
    host.close(1);
    std::thread::sleep(Duration::from_millis(2100));
    let reopened = Instant::now();
    let s1_again = host.open(1);
    assert_eq!(s1_again.slot, s1.slot);
    assert_ne!(s1_again, s1);
    host.level(1, 0.5);
    std::thread::sleep(2 * SECOND);
    let observation = observer.snapshot();
    let attribution = &observation.stream(s1_again).unwrap().attribution;
    assert_eq!(attribution.user_confirmed(), None);
    assert!(excluding.last_of_channel(1, reopened).is_none());
    assert!(per_stream.last_of_channel(1, reopened).is_none());
}

#[test]
fn sessions_share_one_observer() {
    let endpoint = random_endpoint();
    let world = Arc::new(World::default());
    let registry = world.registry(None);
    world.set(&[(1, Some("a.exe"), Active), (2, Some("b.exe"), Active)]);
    let host = Host::start(endpoint);
    host.play(0);
    let sessions: Vec<_> = (0..4)
        .map(|_| Recorder::start(&registry, endpoint, rule(CaptureMode::Include, &["a.exe"])))
        .collect();
    let observer = registry.acquire(endpoint);
    wait_until("观察到流", 2 * SECOND, || {
        (!observer.snapshot().streams.is_empty()).then_some(())
    });
    let before = world.scans();
    std::thread::sleep(2 * SECOND);
    // 有来源未定的流时约每 200 ms 枚举一次；四个会话各自枚举则约 40 次。
    let scans = world.scans() - before;
    assert!((8..=12).contains(&scans), "2 秒内枚举 {scans} 次");
    assert_eq!(world.connects(), 1);
    for session in &sessions {
        assert_eq!(session.status().scope.undecided, 1);
    }
    drop(sessions);
    assert_eq!(world.released(), 0, "仍有句柄时不停止");
    drop(observer);
    assert_eq!(world.released(), 1, "最后一个释放后线程退出");
    let again = registry.acquire(endpoint);
    wait_until("重新启动", 2 * SECOND, || {
        (world.connects() == 2).then_some(())
    });
    drop(again);
    assert_eq!(world.released(), 2);
}

#[test]
fn identification_failures_never_widen_the_scope() {
    let endpoint = random_endpoint();
    let world = Arc::new(World::default());
    let registry = world.registry(None);
    world.set(&[(1, Some("a.exe"), Active), (2, Some("b.exe"), Inactive)]);
    let host = Host::start(endpoint);
    host.play(0);
    let recorder = Recorder::start(&registry, endpoint, rule(CaptureMode::Include, &["a.exe"]));
    recorder.wait_for_channel(0, 5 * SECOND);

    world.fail(true);
    let status = wait_until("报告错误", 3 * SECOND, || {
        let status = recorder.status();
        (!status.scope.errors.is_empty()).then_some(status)
    });
    assert!(matches!(status.scope.errors[0], IdentifyError::Sessions(_)));
    let s1 = host.play(1);
    std::thread::sleep(SECOND);
    let failing = Instant::now();
    std::thread::sleep(SECOND / 2);
    assert!(recorder.last_of_channel(0, failing).is_some());
    assert!(recorder.first(1).is_none());
    assert_eq!(recorder.status().scope.undecided, 1);
    assert!(!recorder.session.selection().contains(&s1));
    world.recover();
    wait_until("恢复", 5 * SECOND, || {
        recorder.status().scope.errors.is_empty().then_some(())
    });
    assert!(world.connects() >= 2, "失效后重建扫描器");
    let connects = world.connects();
    world.fail(false);
    std::thread::sleep(SECOND);
    world.recover();
    assert_eq!(world.connects(), connects);

    world.panic();
    let status = wait_until("报告停止", 5 * SECOND, || {
        let status = recorder.status();
        status
            .scope
            .errors
            .iter()
            .any(|e| matches!(e, IdentifyError::Stopped(_)))
            .then_some(status)
    });
    assert_eq!(status.scope.undecided, 0);
    let stopped = Instant::now();
    std::thread::sleep(SECOND / 2);
    // 状态先于采集线程更新，之后的块中流 0 至多再出现一个采集周期加一块。
    let tail = recorder.last_of_channel(0, stopped).map(|t| t - stopped);
    assert!(
        tail.is_none_or(|d| d < Duration::from_millis(50)),
        "观察者停止后 {tail:?} 仍录入"
    );
    assert_eq!(
        recorder.session.selection(),
        Selection::Streams(BTreeSet::new())
    );
}

const CHILD: &str = "WAVESPRIG_SCOPE_HOST";

struct ChildHost {
    child: Child,
    _stdout: BufReader<ChildStdout>,
    key: StreamKey,
}

impl ChildHost {
    fn start(endpoint: EndpointId, seconds: u32) -> Self {
        let mut child = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "scope::tests::child_host",
                "--ignored",
                "--nocapture",
            ])
            .args(["--test-threads", "1"])
            .env(CHILD, format!("{endpoint} {seconds}"))
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let key = (&mut stdout)
            .lines()
            .map_while(Result::ok)
            .find_map(|line| line.split_once("HOST ")?.1.parse().ok())
            .expect("子进程宿主没有启动");
        Self {
            child,
            _stdout: stdout,
            key,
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
    let host = Host::start(endpoint.parse().unwrap());
    println!("HOST {}", host.play(0));
    std::thread::sleep(Duration::from_secs(seconds.parse().unwrap()));
}

#[test]
fn hub_rebuild_starts_identification_afresh() {
    let endpoint = random_endpoint();
    let dir = tempfile::tempdir().unwrap();
    let world = Arc::new(World::default());
    let registry = world.registry(Some(dir.path().join("streams.json")));
    world.set(&[(1, Some("a.exe"), Active), (2, Some("b.exe"), Active)]);
    let recorder = Recorder::start(&registry, endpoint, rule(CaptureMode::Include, &["a.exe"]));
    let observer = registry.acquire(endpoint);
    let first = ChildHost::start(endpoint, 3);
    let key = first.key;
    wait_until("观察到流", 3 * SECOND, || {
        observer.snapshot().stream(key).map(drop)
    });
    observer.confirm(key, Some(app("a.exe"))).unwrap();
    recorder.wait_for_channel(0, 2 * SECOND);
    first.wait();
    wait_until("宿主退出", 5 * SECOND, || {
        let engine = recorder.status().engine?;
        (observer.snapshot().host.is_none()
            && engine.host.is_none()
            && matches!(engine.hub, HubState::WaitingForHub { .. }))
        .then_some(())
    });
    let second_host = ChildHost::start(endpoint, 30);
    let second = second_host.key;
    assert_ne!(second, key);
    let restarted = Instant::now();
    wait_until("观察到新流", 3 * SECOND, || {
        let observation = observer.snapshot();
        let stream = observation.stream(second)?;
        let host = Some(second.owner);
        (stream.receiving && observation.host == host && recorder.status().engine?.host == host)
            .then_some(())
    });
    std::thread::sleep(SECOND);
    let observation = observer.snapshot();
    assert_eq!(
        observation
            .stream(second)
            .unwrap()
            .attribution
            .user_confirmed(),
        None
    );
    assert!(recorder.last_of_channel(0, restarted).is_none());
    assert_eq!(recorder.status().scope.undecided, 1);
    assert_eq!(
        recorder.session.selection(),
        Selection::Streams(BTreeSet::new())
    );
    observer.confirm(second, Some(app("a.exe"))).unwrap();
    recorder.wait_for_channel_after(0, restarted, 2 * SECOND);
}
