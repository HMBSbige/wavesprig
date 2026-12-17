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
fn corrupt_file_is_rebuilt_but_unsupported_versions_are_kept() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("streams.json");
    Confirmations::update(&path, EP, &UNOBSERVED, key(0, 1), Some(app("a.exe"))).unwrap();
    let mut watcher = ConfirmationsWatcher::new(&path);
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
        for result in [
            Confirmations::load(&path).map(drop),
            Confirmations::update(&path, EP, &UNOBSERVED, key(1, 1), None),
        ] {
            assert!(
                matches!(result, Err(SettingsError::UnsupportedVersion { .. })),
                "{json}"
            );
        }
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
