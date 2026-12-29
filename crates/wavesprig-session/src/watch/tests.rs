use std::thread;
use std::time::{Duration, Instant};

use wavesprig_identify::Candidates;
use wavesprig_identify::SessionState::{Active, Expired, Inactive};
use windows::Win32::Foundation::ERROR_ACCESS_DENIED;

use super::*;
use crate::testing::*;

fn observed(observer: &Observer, key: StreamKey) -> Option<ObservedStream> {
    observer.snapshot().stream(key).cloned()
}

#[test]
fn observation_lists_streams_levels_and_apps() {
    let world = World::new();
    let endpoint = world.device.id();
    world.set(&[
        (1, Some("a.exe"), Active),
        (2, Some("b.exe"), Inactive),
        (3, Some("c.exe"), Expired),
        (4, None, Active),
        (5, Some("b.exe"), Active),
    ]);
    let observer = world.registry().acquire(endpoint);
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
    let world = World::new();
    let observer = world.registry().acquire(world.device.id());
    let observation = wait_until("首份快照", SECOND, || {
        let observation = observer.snapshot();
        (observation.at != Qpc::default()).then_some(observation)
    });
    assert!(observation.host.is_none() && observation.streams.is_empty());
    assert!(observation.apps.is_empty() && observation.errors.is_empty());
}

fn confirmed(observer: &Observer, key: StreamKey, wanted: Option<&str>) {
    let wanted = wanted.map(app);
    wait_until("手动确认", 2 * SECOND, || {
        let stream = observed(observer, key)?;
        (stream.attribution.user_confirmed() == wanted.as_ref()).then_some(())
    });
}

#[test]
fn confirmations_outlive_receivers_but_not_the_stream() {
    let world = World::new();
    let endpoint = world.device.id();
    let host = Host::start(endpoint);
    let key = host.play(0);
    let gui = world.registry().acquire(endpoint);
    wait_until("观察到流", 3 * SECOND, || observed(&gui, key));
    gui.confirm(key, Some(app("a.exe"))).unwrap();
    drop(gui);

    let obs = world.registry().acquire(endpoint);
    let first = wait_until("重新连接", 3 * SECOND, || observed(&obs, key));
    assert_eq!(first.attribution.user_confirmed(), Some(&app("a.exe")));
    let gui = world.registry().acquire(endpoint);
    confirmed(&gui, key, Some("a.exe"));
    obs.confirm(key, None).unwrap();
    confirmed(&gui, key, None);
    gui.confirm(key, Some(app("b.exe"))).unwrap();
    confirmed(&obs, key, Some("b.exe"));

    host.close(0);
    wait_until("关闭清除确认", 2 * SECOND, || {
        (observed(&gui, key).is_some_and(|s| !s.open)
            && StreamConfirmations::current(endpoint, key)
                .unwrap()
                .is_none())
        .then_some(())
    });
    let reopened = host.play(0);
    assert_ne!(reopened, key);
    confirmed(&obs, reopened, None);
}

#[test]
fn switching_between_live_hosts_preserves_the_original_stream() {
    let world = World::new();
    let endpoint = world.device.id();
    let host = Host::start(endpoint);
    let key = host.play(0);
    let gui = world.registry().acquire(endpoint);
    let obs = world.registry().acquire(endpoint);
    confirmed(&gui, key, None);
    gui.confirm(key, Some(app("a.exe"))).unwrap();
    confirmed(&obs, key, Some("a.exe"));
    let result = obs.confirm_with(key, None, |_, _, _| Err(ERROR_ACCESS_DENIED.into()));
    assert!(matches!(result, Err(ConfirmError::Share(_))));
    confirmed(&obs, key, None);

    let pending = host.play(1);
    confirmed(&obs, pending, None);
    let result = obs.confirm_with(pending, Some(app("b.exe")), |_, _, _| {
        confirmed(&obs, pending, Some("b.exe"));
        let (_host, other) = ChildHost::start(endpoint, 30);
        for observer in [&gui, &obs] {
            confirmed(observer, other, None);
        }

        // 只重新登记原宿主，不关闭也不重新打开原流。
        let _registration = wavesprig_shm::open_writer(endpoint, None).unwrap();
        for (observer, stream, expected) in [
            (&gui, key, Some("a.exe")),
            (&obs, key, None),
            (&obs, pending, Some("b.exe")),
        ] {
            let restored = wait_until("重新附着原流", 2 * SECOND, || {
                observed(observer, stream).filter(|s| s.open)
            });
            assert_eq!(
                restored.attribution.user_confirmed(),
                expected.map(app).as_ref()
            );
        }
        Err(ERROR_ACCESS_DENIED.into())
    });
    assert!(matches!(result, Err(ConfirmError::Share(_))));
}

#[test]
fn cleanup_spares_newer_hosts_and_streams_not_yet_seen() {
    let world = World::new();
    let endpoint = world.device.id();
    let host = Host::start(endpoint);
    let key = host.play(0);
    let other_host = |created| StreamKey {
        owner: ProcessIdentity {
            created,
            ..key.owner
        },
        ..key
    };
    let old_host = other_host(key.owner.created - 1);
    let new_host = other_host(key.owner.created + 1);
    let gone = StreamKey {
        opened: Qpc::default(),
        ..key
    };
    let incoming = StreamKey {
        opened: Qpc::from_ticks(u64::MAX),
        ..key
    };
    for stream in [old_host, new_host, gone, incoming, key] {
        StreamConfirmations::set(endpoint, stream, Some(&App::SystemSounds)).unwrap();
    }
    let observer = world.registry().acquire(endpoint);
    wait_until("已应用确认", 2 * SECOND, || {
        observed(&observer, key)
            .filter(|s| s.attribution.user_confirmed() == Some(&App::SystemSounds))
    });
    for stream in [old_host, gone] {
        assert_eq!(
            StreamConfirmations::current(endpoint, stream).unwrap(),
            None
        );
    }
    for stream in [new_host, incoming, key] {
        assert_eq!(
            StreamConfirmations::current(endpoint, stream).unwrap(),
            Some(App::SystemSounds)
        );
    }
}

#[test]
fn sharing_failure_keeps_local_changes_until_the_same_stream_is_updated() {
    let world = World::new();
    let endpoint = world.device.id();
    let host = Host::start(endpoint);
    let key = host.play(0);
    let other = host.play(1);
    let gui = world.registry().acquire(endpoint);
    let obs = world.registry().acquire(endpoint);
    wait_until("观察到流", 3 * SECOND, || observed(&obs, key));
    for wanted in [Some("c.exe"), None] {
        obs.confirm(key, Some(app("b.exe"))).unwrap();
        confirmed(&gui, key, Some("b.exe"));
        let result = gui.confirm_with(key, wanted.map(app), |_, _, _| {
            confirmed(&gui, key, wanted);
            Err(ERROR_ACCESS_DENIED.into())
        });
        assert!(matches!(result, Err(ConfirmError::Share(_))));
        obs.confirm(other, wanted.map(app)).unwrap();
        confirmed(&gui, other, wanted);
        confirmed(&gui, key, wanted);
        confirmed(&obs, key, Some("b.exe"));
        obs.confirm(key, Some(app("a.exe"))).unwrap();
        confirmed(&gui, key, Some("a.exe"));
    }
}

#[test]
fn unreadable_confirmation_does_not_roll_back_consecutive_local_changes() {
    let world = World::new();
    let endpoint = world.device.id();
    let host = Host::start(endpoint);
    let key = host.play(0);
    let other = host.play(1);
    let gui = world.registry().acquire(endpoint);
    let share = |key, name| {
        StreamConfirmations::set(endpoint, key, Some(&app(name))).unwrap();
    };
    share(key, "a.exe");
    confirmed(&gui, key, Some("a.exe"));
    world.device.corrupt_confirmation(key).unwrap();
    for name in ["b.exe", "c.exe"] {
        let result = gui.confirm_with(key, Some(app(name)), |_, _, _| {
            Err(ERROR_ACCESS_DENIED.into())
        });
        assert!(matches!(result, Err(ConfirmError::Share(_))));
        confirmed(&gui, key, Some(name));
    }
    share(other, "other.exe");
    confirmed(&gui, other, Some("other.exe"));
    wait_until("只报告确认读取失败", 2 * SECOND, || {
        matches!(gui.snapshot().errors[..], [IdentifyError::Confirmations(_)]).then_some(())
    });
    share(key, "a.exe");
    let recovered = wait_until("恢复读取", 2 * SECOND, || {
        let snapshot = gui.snapshot();
        snapshot.errors.is_empty().then_some(snapshot)
    });
    assert_eq!(
        recovered.stream(key).unwrap().attribution.user_confirmed(),
        Some(&app("c.exe"))
    );
    share(key, "d.exe");
    confirmed(&gui, key, Some("d.exe"));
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
    let world = World::new();
    let endpoint = world.device.id();
    world.set(&[(1, Some("game.exe"), Active)]);
    let host = Host::start(endpoint);
    let game = host.play(0);
    let observer = world.registry().acquire(endpoint);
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
    let world = World::new();
    let endpoint = world.device.id();
    world.set(&[
        (1, Some("game.exe"), Active),
        (2, Some("voice.exe"), Inactive),
        (3, Some("player.exe"), Inactive),
    ]);
    let host = Host::start(endpoint);
    let game = host.play(0);
    let paused = host.open(2);
    let observer = world.registry().acquire(endpoint);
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
    let world = World::new();
    let endpoint = world.device.id();
    world.set(&[
        (1, Some("game.exe"), Active),
        (2, Some("voice.exe"), Active),
    ]);
    let host = Host::start(endpoint);
    host.play(0);
    host.play(1);
    let observer = world.registry().acquire(endpoint);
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
    let world = World::new();
    let observer = world.registry().acquire(world.device.id());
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
    let world = World::without_notifications();
    let endpoint = world.device.id();
    world.set(&[
        (1, Some("game.exe"), Active),
        (2, Some("discord.exe"), Inactive),
    ]);
    let host = Host::start(endpoint);
    host.play(0);
    let observer = world.registry().acquire(endpoint);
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
    let world = World::new();
    let observer = world.registry().acquire(world.device.id());
    wait_until("首次枚举", SECOND, || (world.scans() > 0).then_some(()));
    drop(observer);
    assert_eq!(world.released(), 1);
    world.wake_all();
    world.create(3, "late.exe");
    world.change(3, Active);
    assert_eq!(world.released(), 1);
}
