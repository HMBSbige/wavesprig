use std::sync::mpsc::{self, Receiver};

use serde_json::{Value, json};
use tempfile::TempDir;

use super::*;
use crate::testing::FakeHttp;

struct Fixture {
    temp: TempDir,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir(temp.path().join("app")).unwrap();
        let fixture = Self { temp };
        fs::write(fixture.exe(), "old").unwrap();
        fixture
    }

    /// 用户可能给程序改过名。
    fn exe(&self) -> PathBuf {
        self.temp.path().join(r"app\renamed 程序.exe")
    }

    fn start(&self, http: FakeHttp) -> (Updater, Receiver<Event>) {
        let (tx, rx) = mpsc::channel();
        let config = Config {
            http: http.into_port(),
            exe: self.exe(),
        };
        let updater = Updater::new(config, &UpdatePreferences::default(), move |event| {
            let _ = tx.send(event);
        });
        (updater, rx)
    }

    /// 已发现新版本，开始安装。
    fn install(&self, http: FakeHttp, release: Release) -> (Updater, Receiver<Event>) {
        let (mut updater, events) = self.start(http);
        updater.view.state = UpdateState::Available(release);
        updater.install();
        assert!(updater.view.state.installing());
        (updater, events)
    }

    /// 扫描程序可能在旁边短暂留下文件，所以只核对更新自己的文件。
    fn assert_files(&self, exe: &str, replaced: Option<&str>) {
        let exe_path = self.exe();
        assert_eq!(fs::read_to_string(&exe_path).unwrap(), exe);
        assert_eq!(
            fs::read_to_string(replaced_path(&exe_path)).ok().as_deref(),
            replaced
        );
        let staged = fs::read_dir(exe_path.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .find(|name| name.starts_with(".tmp"));
        assert_eq!(staged, None);
    }
}

fn next(updater: &mut Updater, events: &Receiver<Event>) {
    updater.handle(events.recv_timeout(Duration::from_secs(30)).unwrap());
}

fn finish(updater: &mut Updater, events: &Receiver<Event>) -> UpdateState {
    while matches!(
        updater.view.state,
        UpdateState::Downloading { .. } | UpdateState::Installing(_)
    ) {
        next(updater, events);
    }
    updater.view.state.clone()
}

fn package(name: &str) -> Vec<u8> {
    const PACKAGE: &str = "package.zip";
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join(name), "new").unwrap();
    fs::write(temp.path().join("LICENSE"), "GPL").unwrap();
    let status = Command::new(system_folder().unwrap().join("tar.exe"))
        .args(["-a", "-cf", PACKAGE, name, "LICENSE"])
        .current_dir(&temp)
        .status()
        .unwrap();
    assert!(status.success());
    fs::read(temp.path().join(PACKAGE)).unwrap()
}

fn release(package: &[u8]) -> Release {
    Release {
        version: Version([u32::MAX, 0, 0]),
        size: package.len() as u64,
        sha256: Sha256::digest(package).into(),
    }
}

fn latest_json(version: &str) -> Value {
    json!({
        "tag_name": format!("v{version}"),
        "assets": [
            { "name": "checksums.txt", "digest": null, "size": 1 },
            {
                "name": format!("WaveSprig-{version}-win-x64.zip"),
                "digest": format!("sha256:{}", "aBAb".repeat(16)),
                "size": 9_000_000,
            },
        ],
    })
}

#[test]
fn versions_are_three_numbers_compared_numerically() {
    let parse = Version::parse;
    assert_eq!(parse("0.42.4294967295"), Some(Version([0, 42, u32::MAX])));
    assert!(parse("0.10.0").unwrap() > parse("0.9.12").unwrap());
    assert!(parse("1.0.0").unwrap() > parse("0.99.99").unwrap());
    for invalid in [
        "",
        "1.2",
        "1.2.3.4",
        "1..3",
        "1.2.x",
        "1.2.3-rc1",
        "+1.2.3",
        "1.02.3",
        "1.2.4294967296",
        "1.2.3 ",
        "１.2.3",
    ] {
        assert_eq!(parse(invalid), None, "{invalid}");
    }
}

#[test]
fn release_info_requires_the_package_and_its_digest() {
    let parse = |json: &Value| parse_release(json.to_string().as_bytes());
    let valid = latest_json("1.2.3");
    let release = parse(&valid).unwrap();
    assert_eq!(
        release,
        Release {
            version: Version([1, 2, 3]),
            size: 9_000_000,
            sha256: [0xab; 32],
        }
    );
    assert_eq!(
        release.url(),
        "https://github.com/HMBSbige/wavesprig/releases/download/v1.2.3/WaveSprig-1.2.3-win-x64.zip"
    );
    assert_eq!(
        release.page(),
        "https://github.com/HMBSbige/wavesprig/releases/tag/v1.2.3"
    );
    for (pointer, value) in [
        ("/tag_name", json!("1.2.3")),
        ("/tag_name", json!("v1.2")),
        ("/tag_name", json!("v1.2.4")),
        ("/assets", json!([])),
        ("/assets/1/digest", json!(null)),
        (
            "/assets/1/digest",
            json!(format!("sha512:{}", "ab".repeat(32))),
        ),
    ] {
        let mut invalid = valid.clone();
        *invalid.pointer_mut(pointer).unwrap() = value;
        assert!(parse(&invalid).is_err(), "{invalid}");
    }
    for hex in [
        "a".repeat(63),
        "a".repeat(65),
        "+F".repeat(32),
        "g".repeat(64),
        "aéa".repeat(16),
    ] {
        let mut invalid = valid.clone();
        invalid["assets"][1]["digest"] = json!(format!("sha256:{hex}"));
        assert!(parse(&invalid).is_err(), "{hex:?}");
    }
}

#[test]
fn invalid_release_digest_cannot_start_a_download() {
    let fixture = Fixture::new();
    let mut json = latest_json("4294967295.0.0");
    json["assets"][1]["digest"] = json!("sha256:ab12");
    let (mut updater, events) = fixture.start(FakeHttp::Body(json.to_string().into_bytes()));
    updater.check(true);
    next(&mut updater, &events);
    assert!(matches!(
        updater.view.state,
        UpdateState::CheckFailed { known: None, .. }
    ));
    let failed = updater.view.state.clone();
    updater.install();
    assert_eq!(updater.view.state, failed);
    drop(updater);
    fixture.assert_files("old", None);
}

#[test]
fn automatic_checks_are_a_day_apart_and_survive_clock_changes() {
    let now = SystemTime::now();
    let hours = Duration::from_hours;
    assert!(check_due(None, now));
    assert!(!check_due(Some(now), now));
    assert!(!check_due(Some(now - hours(23)), now));
    assert!(check_due(Some(now - hours(24)), now));
    assert!(check_due(Some(now + hours(1)), now));
}

#[test]
fn found_release_is_checked_again_only_after_restart() {
    let body = latest_json("4294967295.0.0").to_string().into_bytes();
    let (mut updater, events) = Fixture::new().start(FakeHttp::Body(body));
    assert!(updater.poll());
    next(&mut updater, &events);
    assert!(matches!(
        &updater.view.state,
        UpdateState::Available(r) if r.version.0[0] == u32::MAX
    ));
    assert_eq!(updater.preferences().checked_at, None);
    assert!(!updater.poll());
}

#[test]
fn current_release_is_up_to_date() {
    let body = latest_json(env!("CARGO_PKG_VERSION")).to_string();
    let (mut updater, events) = Fixture::new().start(FakeHttp::Body(body.into_bytes()));
    updater.check(true);
    next(&mut updater, &events);
    assert_eq!(updater.view.state, UpdateState::UpToDate);
}

#[test]
fn only_manual_check_failures_are_shown() {
    let fixture = Fixture::new();
    let (mut updater, events) = fixture.start(FakeHttp::Offline);
    assert!(updater.poll());
    next(&mut updater, &events);
    assert_eq!(updater.view.state, UpdateState::Unknown);
    assert!(updater.preferences().checked_at.is_some());
    assert!(!updater.poll());

    let failed = |known| UpdateState::CheckFailed {
        error: PortError::other("offline"),
        known,
    };
    updater.check(false);
    updater.check(true);
    next(&mut updater, &events);
    assert_eq!(updater.view.state, failed(None));

    let release = release(b"");
    updater.view.state = UpdateState::Available(release.clone());
    updater.check(false);
    next(&mut updater, &events);
    assert_eq!(updater.view.state, UpdateState::Available(release.clone()));
    updater.check(true);
    next(&mut updater, &events);
    assert_eq!(updater.view.state, failed(Some(release)));
}

#[test]
fn verified_package_replaces_the_running_file() {
    let fixture = Fixture::new();
    let package = package(PACKAGED_EXE);
    // 上次遗留的旧文件不妨碍更新。
    fs::write(replaced_path(&fixture.exe()), "older").unwrap();
    let release = release(&package);
    let (mut updater, events) = fixture.install(FakeHttp::Body(package), release);
    assert_eq!(finish(&mut updater, &events), UpdateState::Installed);
    fixture.assert_files("new", Some("old"));
    assert!(!updater.check(true));

    let (mut updater, _events) = fixture.start(FakeHttp::Offline);
    // 旧进程尚未退出：映像只允许读共享。
    let running = File::options()
        .read(true)
        .share_mode(1)
        .open(replaced_path(&fixture.exe()))
        .unwrap();
    updater.poll();
    fixture.assert_files("new", Some("old"));
    drop(running);
    updater.poll();
    fixture.assert_files("new", None);
}

#[test]
fn unverified_or_incomplete_package_is_discarded() {
    let valid = package(PACKAGED_EXE);
    let other = package("other.exe");
    let tampered = Release {
        sha256: release(&other).sha256,
        ..release(&valid)
    };
    for (package, release) in [(valid, tampered), (other.clone(), release(&other))] {
        let fixture = Fixture::new();
        let (mut updater, events) = fixture.install(FakeHttp::Body(package), release);
        assert!(matches!(
            finish(&mut updater, &events),
            UpdateState::InstallFailed {
                error: UpdateError::Download(_) | UpdateError::Failed(_),
                ..
            }
        ));
        fixture.assert_files("old", None);
    }
}

#[test]
fn cancelling_or_exiting_leaves_the_program_untouched() {
    let fixture = Fixture::new();
    let release = release(b"partial and more");
    let (mut updater, events) = fixture.install(FakeHttp::Stalled, release.clone());
    updater.cancel();
    assert_eq!(
        finish(&mut updater, &events),
        UpdateState::Available(release)
    );
    fixture.assert_files("old", None);

    updater.install();
    drop(updater);
    fixture.assert_files("old", None);
}

#[test]
fn installing_supersedes_a_running_check() {
    let fixture = Fixture::new();
    let (mut updater, events) = fixture.start(FakeHttp::Stalled);
    updater.view.state = UpdateState::Available(release(b""));
    updater.check(true);
    updater.install();
    next(&mut updater, &events);
    assert!(matches!(
        updater.view.state,
        UpdateState::Downloading { .. }
    ));
}

#[test]
fn missing_permissions_are_found_before_downloading() {
    let fixture = Fixture::new();
    let exe = fixture.exe();
    let dir = exe.parent().unwrap();
    let icacls = |path: &Path, args: &[&str]| {
        let output = Command::new(system_folder().unwrap().join("icacls.exe"))
            .arg(path)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success());
    };
    let assert_refused = || {
        let release = release(b"");
        let (mut updater, events) = fixture.install(FakeHttp::Offline, release.clone());
        assert_eq!(
            finish(&mut updater, &events),
            UpdateState::InstallFailed {
                release,
                error: UpdateError::NotWritable { dir: dir.into() }
            }
        );
    };
    // 不能新建文件。
    icacls(dir, &["/deny", "*S-1-1-0:(WD)"]);
    assert_refused();
    // 可以新建文件，但不能给程序改名。
    icacls(dir, &["/reset"]);
    icacls(dir, &["/deny", "*S-1-1-0:(DC)"]);
    icacls(&exe, &["/deny", "*S-1-1-0:(D)"]);
    assert_refused();
    icacls(dir, &["/reset", "/T"]);
}

#[test]
fn failed_replacement_restores_the_old_program() {
    let fixture = Fixture::new();
    let missing = TempPath::try_from_path(fixture.temp.path().join("missing.exe")).unwrap();
    assert!(matches!(
        replace(&fixture.exe(), missing),
        Err(UpdateError::Failed(_))
    ));
    fixture.assert_files("old", None);
}

#[test]
fn displaced_program_stays_reported_until_the_next_attempt_restores_it() {
    let fixture = Fixture::new();
    let backup = replaced_path(&fixture.exe());
    fs::rename(fixture.exe(), &backup).unwrap();
    let (mut updater, events) = fixture.start(FakeHttp::Offline);
    // 开始更新后不再清理旧文件。
    updater.cleanup_until = None;
    let displaced = UpdateState::InstallFailed {
        release: release(b""),
        error: UpdateError::NotRestored {
            backup,
            error: PortError::other("rename"),
        },
    };
    updater.view.state = displaced.clone();
    assert!(!updater.poll());
    assert!(!updater.check(true));
    assert_eq!(updater.view.state, displaced);

    updater.install();
    assert!(matches!(
        finish(&mut updater, &events),
        UpdateState::InstallFailed {
            error: UpdateError::Download(_),
            ..
        }
    ));
    fixture.assert_files("old", None);
}
