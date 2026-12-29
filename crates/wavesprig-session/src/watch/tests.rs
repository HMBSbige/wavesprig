use std::time::{Duration, Instant};
use std::{fs, thread};

use wavesprig_identify::Candidates;
use wavesprig_identify::SessionState::{Active, Expired, Inactive};

use super::*;
use crate::testing::*;

fn observed(observer: &Observer, key: StreamKey) -> Option<ObservedStream> {
    observer.snapshot().stream(key).cloned()
}

#[test]
fn observation_lists_streams_levels_and_apps() {
    let endpoint = random_endpoint();
    let world = Arc::new(World::default());
    world.set(&[
        (1, Some("a.exe"), Active),
        (2, Some("b.exe"), Inactive),
        (3, Some("c.exe"), Expired),
        (4, None, Active),
        (5, Some("b.exe"), Active),
    ]);
    let observer = world.registry(None).acquire(endpoint);
    let host = Host::start(endpoint);
    let (s0, s1) = (host.open(0), host.open(1));
    host.level(0, 0.5);
    let stream = wait_until("峰值", 3 * SECOND, || {
        observed(&observer, s0).filter(|s| s.peak > 0.0)
    });
    assert_eq!(stream.peak, 0.5);
    assert!(stream.open && stream.receiving && stream.audible);
    // 静音块同样算正在接收，但不算出过声。
    let silent = observed(&observer, s1).unwrap();
    assert!(silent.open && silent.receiving && silent.peak == 0.0 && !silent.audible);
    let observation = wait_until("应用列表", 3 * SECOND, || {
        let observation = observer.snapshot();
        (!observation.apps.is_empty()).then_some(observation)
    });
    // 过期与来历不明的会话不列出；同一应用的多个会话合并。
    assert_eq!(
        observation.apps,
        ["a.exe", "b.exe"].map(|name| RunningApp {
            app: app(name),
            active: true
        })
    );
    assert_eq!(observation.errors, []);

    host.close(1);
    let closed = wait_until("流结束", SECOND, || {
        observed(&observer, s1).filter(|s| !s.open)
    });
    assert!(!closed.receiving);
    let ended = Instant::now();
    wait_until("移除", 3 * SECOND, || {
        observed(&observer, s1).is_none().then_some(())
    });
    assert!(ended.elapsed() > SECOND / 2);
    host.level(0, 0.0);
    let quiet = wait_until("峰值归零", SECOND, || {
        observed(&observer, s0).filter(|s| s.peak == 0.0)
    });
    assert!(quiet.audible);
}

#[test]
fn first_step_publishes_even_when_nothing_is_observed() {
    let world = Arc::new(World::default());
    let observer = world.registry(None).acquire(random_endpoint());
    let observation = wait_until("首份快照", SECOND, || {
        let observation = observer.snapshot();
        (observation.at != Qpc::default()).then_some(observation)
    });
    assert!(observation.host.is_none() && observation.streams.is_empty());
    assert!(observation.apps.is_empty() && observation.errors.is_empty());
}

// 两个独立的注册表通过确认文件同步，模拟两个进程。
#[test]
fn confirmations_are_shared_through_the_file() {
    use std::os::windows::fs::OpenOptionsExt;

    let endpoint = random_endpoint();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("streams.json");
    let world = Arc::new(World::default());
    world.set(&[(1, Some("a.exe"), Active), (2, Some("b.exe"), Active)]);
    let host = Host::start(endpoint);
    let key = host.play(0);
    let gui = world.registry(Some(path.clone())).acquire(endpoint);
    wait_until("观察到流", 3 * SECOND, || observed(&gui, key));
    gui.confirm(key, Some(app("a.exe"))).unwrap();
    wait_until("本进程生效", Duration::from_millis(100), || {
        let stream = observed(&gui, key)?;
        (stream.attribution.user_confirmed() == Some(&app("a.exe"))).then_some(())
    });
    let obs = world.registry(Some(path.clone())).acquire(endpoint);
    let confirmed_in = |observer: &Observer, wanted: Option<&str>| {
        wait_until("确认同步", 2 * SECOND, || {
            let stream = observed(observer, key)?;
            (stream.attribution.user_confirmed() == wanted.map(app).as_ref()).then_some(())
        });
    };
    confirmed_in(&obs, Some("a.exe"));

    // A 已写入但回执尚未处理；其他进程写入 B 后，本地选择（或清除）因文件被占用而失败。
    for wanted in [Some("c.exe"), None] {
        obs.confirm(key, Some(app("b.exe"))).unwrap();
        let held = fs::File::options()
            .read(true)
            .share_mode(1)
            .open(&path)
            .unwrap();
        let present = Present {
            host: key.owner,
            streams: &[key],
            observed: key.opened,
        };
        let Err(ConfirmationError::NotSaved { previous, .. }) =
            Confirmations::update(&path, endpoint, &present, key, wanted.map(app))
        else {
            panic!("替换被占用的文件应失败")
        };
        drop(held);
        lock(&gui.0.state.inbox).extend([
            Confirm::Apply {
                key,
                app: Some(app("a.exe")),
            },
            Confirm::Finished {
                key,
                local: LocalConfirmation::UntilReadable,
            },
            Confirm::Apply {
                key,
                app: wanted.map(app),
            },
            Confirm::Finished {
                key,
                local: LocalConfirmation::Unsaved(previous),
            },
        ]);
        gui.0.state.wake();
        confirmed_in(&gui, wanted);
        confirmed_in(&obs, Some("b.exe"));
        obs.confirm(key, Some(app("a.exe"))).unwrap();
        confirmed_in(&gui, Some("a.exe"));
    }

    let unreadable = |contents: &[u8]| {
        fs::write(&path, contents).unwrap();
        for observer in [&gui, &obs] {
            confirmed_in(observer, None);
            assert!(matches!(
                observer.snapshot().errors[..],
                [IdentifyError::Confirmations(_)]
            ));
        }
    };
    unreadable(b"{ broken");
    let held = fs::File::options()
        .read(true)
        .share_mode(1)
        .open(&path)
        .unwrap();
    assert!(matches!(
        gui.confirm(key, Some(app("b.exe"))),
        Err(ConfirmError::Save(_))
    ));
    confirmed_in(&gui, Some("b.exe"));
    drop(held);
    fs::remove_file(&path).unwrap();
    confirmed_in(&gui, None);

    gui.confirm(key, Some(app("a.exe"))).unwrap();
    for observer in [&gui, &obs] {
        confirmed_in(observer, Some("a.exe"));
        wait_until("错误消除", SECOND, || {
            observer.snapshot().errors.is_empty().then_some(())
        });
    }

    let saved = fs::read(&path).unwrap();
    unreadable(br#"{ "version": 99 }"#);
    let result = gui.confirm(key, Some(app("b.exe")));
    assert!(matches!(result, Err(ConfirmError::Save(_))), "{result:?}");
    confirmed_in(&gui, Some("b.exe"));
    confirmed_in(&obs, None);
    fs::write(&path, saved).unwrap();
    confirmed_in(&gui, Some("a.exe"));
}

fn started_by(stream: &ObservedStream) -> Option<&App> {
    match stream.attribution.status() {
        Status::Confirmed {
            app,
            by: wavesprig_identify::ConfirmedBy::Start,
        } => Some(app),
        _ => None,
    }
}

#[test]
fn a_new_app_is_confirmed_by_its_start_while_another_keeps_playing() {
    let endpoint = random_endpoint();
    let world = Arc::new(World::default());
    world.set(&[(1, Some("game.exe"), Active)]);
    let host = Host::start(endpoint);
    let game = host.play(0);
    let observer = world.registry(None).acquire(endpoint);
    wait_until("排除确认 game", 5 * SECOND, || {
        observed(&observer, game)
            .filter(|s| s.attribution.candidates().sole() == Some(&app("game.exe")))
    });
    world.create(2, "discord.exe");
    let discord = host.open(1);
    world.change(2, Active);
    host.level(1, 0.5);
    let stream = wait_until("启动对照确认", 2 * SECOND, || {
        observed(&observer, discord).filter(|s| started_by(s).is_some())
    });
    assert_eq!(started_by(&stream), Some(&app("discord.exe")));
    assert_eq!(started_by(&observed(&observer, game).unwrap()), None);
}

#[test]
fn starts_are_confirmed_promptly_despite_paused_and_swapped_streams() {
    let endpoint = random_endpoint();
    let world = Arc::new(World::default());
    world.set(&[
        (1, Some("game.exe"), Active),
        (2, Some("voice.exe"), Inactive),
        (3, Some("player.exe"), Inactive),
    ]);
    let host = Host::start(endpoint);
    let game = host.play(0);
    let paused = host.open(2);
    let observer = world.registry(None).acquire(endpoint);
    wait_until("排除确认 game", 5 * SECOND, || {
        observed(&observer, game)
            .filter(|s| s.attribution.candidates().sole() == Some(&app("game.exe")))
    });
    wait_until("暂停的流可能属于 voice", 2 * SECOND, || {
        observed(&observer, paused).filter(|s| s.attribution.candidates() != &Candidates::Any)
    });
    assert!(
        observed(&observer, paused)
            .unwrap()
            .attribution
            .candidates()
            .contains(&app("voice.exe"))
    );
    for round in 0..3 {
        let voice = host.open(1);
        let activated = Instant::now();
        world.change(2, Active);
        host.level(1, 0.5);
        let stream = wait_until("启动对照确认", 2 * SECOND, || {
            observed(&observer, voice).filter(|s| started_by(s).is_some())
        });
        // 超时应短于周期枚举间隔，以区分主动唤醒。
        let elapsed = activated.elapsed();
        assert!(
            elapsed < Duration::from_millis(120),
            "round {round}: {elapsed:?}"
        );
        assert_eq!(started_by(&stream), Some(&app("voice.exe")));
        world.change(2, Inactive);
        host.close(1);
        thread::sleep(Duration::from_millis(30));
    }
}

#[test]
fn failing_edges_do_not_cause_frequent_scans() {
    let endpoint = random_endpoint();
    let world = Arc::new(World::default());
    world.set(&[
        (1, Some("game.exe"), Active),
        (2, Some("voice.exe"), Active),
    ]);
    let host = Host::start(endpoint);
    host.play(0);
    host.play(1);
    let observer = world.registry(None).acquire(endpoint);
    wait_until("首次枚举", SECOND, || (world.scans() > 0).then_some(()));
    thread::sleep(SECOND / 2);
    let (before, started) = (world.scans(), Instant::now());
    for _ in 0..20 {
        world.change(2, Active);
        thread::sleep(Duration::from_millis(50));
    }
    let periods = started.elapsed().as_millis() as u64 / 200;
    let scans = world.scans() - before;
    assert!(scans <= periods + 2, "{scans} scans in {periods} periods");
    let (before, started) = (world.scans(), Instant::now());
    let mut keys = Vec::new();
    for index in 2..8 {
        keys.push(host.open(index));
        world.change(2, Active);
        host.level(index, 0.5);
        thread::sleep(Duration::from_millis(100));
    }
    thread::sleep(SECOND / 2);
    let periods = started.elapsed().as_millis() as u64 / 200;
    let scans = world.scans() - before;
    assert!(
        scans <= periods + 6 + 2,
        "{scans} scans in {periods} periods"
    );
    for key in keys {
        assert_eq!(started_by(&observed(&observer, key).unwrap()), None);
    }
}

#[test]
fn new_sessions_wake_the_observer_to_scan() {
    let world = Arc::new(World::default());
    let observer = world.registry(None).acquire(random_endpoint());
    wait_until("首次枚举", SECOND, || (world.scans() > 0).then_some(()));
    let before = world.scans();
    let created = Instant::now();
    world.create(7, "discord.exe");
    wait_until("新会话触发枚举", SECOND, || {
        (world.scans() > before).then_some(())
    });
    assert!(created.elapsed() < SECOND / 2, "{:?}", created.elapsed());
    let apps = wait_until("应用列表", SECOND, || {
        let observation = observer.snapshot();
        (!observation.apps.is_empty()).then_some(observation.apps.clone())
    });
    assert_eq!(apps[0].app, app("discord.exe"));
}

#[test]
fn identification_falls_back_without_notifications() {
    let endpoint = random_endpoint();
    let world = Arc::new(World::without_notifications());
    world.set(&[
        (1, Some("game.exe"), Active),
        (2, Some("discord.exe"), Inactive),
    ]);
    let host = Host::start(endpoint);
    host.play(0);
    let observer = world.registry(None).acquire(endpoint);
    thread::sleep(3 * SECOND / 2);
    world.set(&[
        (1, Some("game.exe"), Inactive),
        (2, Some("discord.exe"), Active),
    ]);
    world.change(2, Active);
    let discord = host.play(1);
    let stream = wait_until("排除确认", 5 * SECOND, || {
        observed(&observer, discord).filter(|s| s.attribution.candidates().sole().is_some())
    });
    assert_eq!(
        stream.attribution.status(),
        Status::Confirmed {
            app: &app("discord.exe"),
            by: wavesprig_identify::ConfirmedBy::Exclusion
        }
    );
    assert_eq!(observer.snapshot().errors, []);
}

#[test]
fn notifications_after_the_observer_stopped_are_harmless() {
    let world = Arc::new(World::default());
    let observer = world.registry(None).acquire(random_endpoint());
    wait_until("首次枚举", SECOND, || (world.scans() > 0).then_some(()));
    drop(observer);
    assert_eq!(world.released(), 1);
    world.wake_all();
    world.create(3, "late.exe");
    world.change(3, Active);
    assert_eq!(world.released(), 1);
}
