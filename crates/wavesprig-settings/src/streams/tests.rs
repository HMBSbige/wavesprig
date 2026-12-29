use std::process::Command;
use std::{env, fs, thread};

use wavesprig_core::AppName;

use super::*;

const EP: EndpointId = EndpointId::from_u128(0x64634a52_d17a_46b5_8915_4c2ee5695a3f);
const OTHER_EP: EndpointId = EndpointId::from_u128(0x1111_2222_3333_4444_5555_6666_7777_8888);
const HOST: ProcessIdentity = ProcessIdentity {
    pid: 100,
    created: 7,
};
const CHILD: &str = "WAVESPRIG_STREAMS_WRITER";

fn key(slot: usize, opened: u64) -> StreamKey {
    StreamKey {
        slot,
        generation: 1,
        owner: HOST,
        opened: Qpc::from_ticks(opened),
    }
}

fn app(name: &str) -> App {
    App::Process(AppName::new(name).unwrap())
}

const UNOBSERVED: Present<'_> = Present {
    host: HOST,
    streams: &[],
    observed: Qpc::from_ticks(0),
};

#[test]
fn updates_and_cleans_stale_entries_of_the_same_endpoint() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("streams.json");
    let old_host = StreamKey {
        owner: ProcessIdentity {
            pid: 99,
            created: 1,
        },
        ..key(0, 10)
    };
    let (ended, live, fresh) = (key(1, 20), key(2, 30), key(3, 5_000));
    let saved = Confirmations {
        streams: [
            (EP, ended, "ended.exe"),
            (EP, live, "live.exe"),
            (EP, fresh, "fresh.exe"),
            (OTHER_EP, ended, "x.exe"),
            (EP, old_host, "old.exe"),
        ]
        .map(|(endpoint, stream, name)| Confirmation {
            endpoint,
            stream,
            app: app(name),
        })
        .into(),
        ..Default::default()
    };
    saved.save_to(&path).unwrap();
    let present = Present {
        host: HOST,
        streams: &[live],
        observed: Qpc::from_ticks(1_000),
    };
    Confirmations::update(&path, EP, &present, live, Some(app("c.exe"))).unwrap();
    let loaded = Confirmations::load(&path).unwrap();
    assert_eq!(loaded.streams.len(), 3);
    assert_eq!(
        loaded.streams.last(),
        Some(&Confirmation {
            endpoint: EP,
            stream: live,
            app: app("c.exe")
        })
    );
    Confirmations::update(&path, EP, &present, live, None).unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&fs::read(&path).unwrap()).unwrap(),
        serde_json::json!({
            "version": 1,
            "streams": [
                { "endpoint": EP.to_string(), "stream": fresh.to_string(), "app": "fresh.exe" },
                { "endpoint": OTHER_EP.to_string(), "stream": ended.to_string(), "app": "x.exe" },
            ],
        })
    );
}

#[test]
fn cleanup_only_removes_confirmations_from_strictly_older_hosts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("streams.json");
    let live = key(0, 10);
    let present = Present {
        host: HOST,
        streams: &[live],
        observed: Qpc::from_ticks(1_000),
    };
    // 不同启动的 QPC 不可排序，旧宿主的计数也可能大于当前观测值。
    for (pid, created, opened, keep) in [
        (99, 1, 5_000, false),
        (101, 1, 10, false),
        (HOST.pid, 1, 1_000, false),
        (99, HOST.created, 10, true),
        (101, HOST.created, 1_000, true),
        (99, 8, 10, true),
        (101, 8, 5_000, true),
        (HOST.pid, 8, 1_000, true),
    ] {
        let other = StreamKey {
            owner: ProcessIdentity { pid, created },
            ..key(1, opened)
        };
        let saved = Confirmation {
            endpoint: EP,
            stream: other,
            app: app("other.exe"),
        };
        Confirmations {
            streams: vec![saved.clone()],
            ..Default::default()
        }
        .save_to(&path)
        .unwrap();

        Confirmations::update(&path, EP, &present, live, None).unwrap();
        let expected = if keep { vec![saved] } else { vec![] };
        assert_eq!(
            Confirmations::load(&path).unwrap().streams,
            expected,
            "{other:?}"
        );
    }
}

#[test]
fn same_host_cleanup_preserves_listed_and_not_yet_observed_streams() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("streams.json");
    let live = key(0, 10);
    for (opened, listed, keep) in [
        (999, false, false),
        (999, true, true),
        (1_000, false, true),
        (1_001, false, true),
    ] {
        let saved = Confirmation {
            endpoint: EP,
            stream: key(1, opened),
            app: app("other.exe"),
        };
        Confirmations {
            streams: vec![saved.clone()],
            ..Default::default()
        }
        .save_to(&path)
        .unwrap();

        let streams = [live, saved.stream];
        let present = Present {
            host: HOST,
            streams: if listed { &streams } else { &streams[..1] },
            observed: Qpc::from_ticks(1_000),
        };
        Confirmations::update(&path, EP, &present, live, None).unwrap();
        let expected = if keep { vec![saved] } else { vec![] };
        assert_eq!(
            Confirmations::load(&path).unwrap().streams,
            expected,
            "opened={opened}, listed={listed}"
        );
    }
}

#[test]
fn watcher_sees_replaced_confirmations_with_unchanged_size_and_timestamp() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("streams.json");
    let replace = |name| {
        Confirmations::update(&path, EP, &UNOBSERVED, key(0, 1), Some(app(name))).unwrap();
        let file = File::options().write(true).open(&path).unwrap();
        file.set_modified(std::time::UNIX_EPOCH).unwrap();
        file.metadata().unwrap().len()
    };
    let len = replace("a.exe");
    let (mut watcher, _) = crate::Watcher::<Confirmations>::load(&path);
    assert_eq!(replace("b.exe"), len);
    assert_eq!(
        watcher.poll().unwrap().unwrap().streams[0].app,
        app("b.exe")
    );
    assert!(watcher.poll().is_none());
}

#[test]
fn corrupt_file_is_rebuilt_but_unsupported_versions_are_kept() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("streams.json");
    Confirmations::update(&path, EP, &UNOBSERVED, key(0, 1), Some(app("a.exe"))).unwrap();
    let (mut watcher, loaded) = crate::Watcher::<Confirmations>::load(&path);
    assert_eq!(loaded.unwrap().streams.len(), 1);
    assert!(watcher.poll().is_none());
    fs::write(&path, br#"{ "streams": [ { "endpoint": "#).unwrap();
    assert!(matches!(
        watcher.poll(),
        Some(Err(SettingsError::Corrupt { .. }))
    ));
    Confirmations::update(&path, EP, &UNOBSERVED, key(1, 1), Some(app("b.exe"))).unwrap();
    let healed = watcher.poll().unwrap().unwrap();
    assert_eq!(
        healed.streams,
        [Confirmation {
            endpoint: EP,
            stream: key(1, 1),
            app: app("b.exe")
        }]
    );

    for json in [
        "null",
        "[1, []]",
        r#"{"streams":[]}"#,
        r#"{"version":"1"}"#,
        r#"{"version":0}"#,
        r#"{"version":2,"streams":{}}"#,
        r#"{"version":-1}"#,
    ] {
        fs::write(&path, json).unwrap();
        assert!(
            matches!(
                Confirmations::load(&path),
                Err(SettingsError::UnsupportedVersion { .. })
            ),
            "{json}"
        );
        assert!(
            matches!(
                Confirmations::update(&path, EP, &UNOBSERVED, key(1, 1), None),
                Err(ConfirmationError::Unavailable(
                    SettingsError::UnsupportedVersion { .. }
                ))
            ),
            "{json}"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), json);
    }
}

fn write_range(path: &Path, range: std::ops::Range<usize>) {
    for slot in range {
        Confirmations::update(path, EP, &UNOBSERVED, key(slot, 1), Some(app("a.exe"))).unwrap();
    }
}

#[test]
#[ignore = "子进程写者入口，由其他测试启动"]
fn child_writer() {
    write_range(Path::new(&env::var_os(CHILD).unwrap()), 200..260);
}

#[test]
fn concurrent_writers_in_threads_and_processes_keep_every_entry() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("streams.json");
    let mut child = Command::new(env::current_exe().unwrap())
        .args(["--exact", "streams::tests::child_writer", "--ignored"])
        .env(CHILD, &path)
        .spawn()
        .unwrap();
    thread::scope(|scope| {
        for t in 0..4 {
            let path = &path;
            scope.spawn(move || write_range(path, t * 50..t * 50 + 50));
        }
    });
    assert!(child.wait().unwrap().success());
    let loaded = Confirmations::load(&path).unwrap();
    let mut slots: Vec<_> = loaded.streams.iter().map(|c| c.stream.slot).collect();
    slots.sort_unstable();
    assert!(slots.iter().copied().eq(0..260), "{slots:?}");
    let mut names: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, ["streams.json", "streams.json.lock"]);
}

#[test]
fn stalled_writer_does_not_block_confirmation_or_overwrite_its_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("streams.json");
    let update = |name| Confirmations::update(&path, EP, &UNOBSERVED, key(1, 1), Some(app(name)));
    update("old.exe").unwrap();
    let held = lock(&path).unwrap();
    thread::scope(|scope| {
        let (tx, rx) = std::sync::mpsc::channel();
        scope.spawn(move || {
            let _ = tx.send(update("new.exe"));
        });
        let result = rx.recv_timeout(Duration::from_secs(2));
        drop(held);
        assert!(
            matches!(
                &result,
                Ok(Err(ConfirmationError::NotSaved {
                    source: SettingsError::Lock { .. },
                    previous: Some(previous),
                })) if *previous == app("old.exe")
            ),
            "{result:?}"
        );
    });
    let loaded = Confirmations::load(&path).unwrap();
    assert_eq!(loaded.streams[0].app, app("old.exe"));
}
