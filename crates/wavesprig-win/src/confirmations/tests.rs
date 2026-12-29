use std::env;
use std::io::{self, Read, Write};
use std::os::windows::io::{AsHandle, AsRawHandle};
use std::process::{Child, Command, Stdio};

use wavesprig_core::{App, ProcessIdentity, Qpc, StreamKey};
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::WaitForSingleObject;

use crate::{StreamConfirmations, TestEndpoint};

const CHILD: &str = "WAVESPRIG_CONFIRMATIONS_TEST";
const CURRENT: StreamKey = StreamKey {
    slot: 0,
    generation: 2,
    owner: ProcessIdentity { pid: 3, created: 4 },
    opened: Qpc::from_ticks(5),
};
const OLD: StreamKey = StreamKey {
    generation: 1,
    ..CURRENT
};

fn stream_pairs() -> impl Iterator<Item = [StreamKey; 2]> {
    // 共享段重建后，同一宿主可能复用槽和代号，只有打开时刻不同。
    (1..=8).map(|slot| {
        [5, 6].map(|ticks| StreamKey {
            slot,
            opened: Qpc::from_ticks(ticks),
            ..CURRENT
        })
    })
}

fn wait(target: &impl AsHandle) {
    // SAFETY: 等待期间借用有效的事件或进程句柄。
    let result = unsafe { WaitForSingleObject(HANDLE(target.as_handle().as_raw_handle()), 15_000) };
    assert_eq!(result, WAIT_OBJECT_0);
}

struct Writer(Child);

impl Drop for Writer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[ignore = "子进程入口，由跨进程测试启动"]
fn child_writer() {
    let Ok(id) = env::var(CHILD) else { return };
    let endpoint = id.parse().unwrap();
    // 父进程重新登记通知后再写下一次，防止两次变更被合并。
    for app in [Some(&App::SystemSounds), None] {
        StreamConfirmations::set(endpoint, OLD, app).unwrap();
        io::stdin().read_exact(&mut [0]).unwrap();
    }
    for [_, rebuilt] in stream_pairs() {
        StreamConfirmations::set(endpoint, rebuilt, Some(&App::SystemSounds)).unwrap();
    }
}

#[test]
fn processes_share_changes_and_preserve_independent_streams_after_reopen() {
    let test = TestEndpoint::random().unwrap();
    let endpoint = test.id();
    let app = "播放器.exe".parse().unwrap();
    StreamConfirmations::set(endpoint, OLD, Some(&app)).unwrap();
    StreamConfirmations::set(endpoint, CURRENT, Some(&app)).unwrap();
    let watcher = StreamConfirmations::watch(endpoint).unwrap();
    let mut writer = Writer(
        Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "confirmations::tests::child_writer",
                "--ignored",
                "--nocapture",
            ])
            .stdin(Stdio::piped())
            .env(CHILD, endpoint.to_string())
            .spawn()
            .unwrap(),
    );

    for expected in [Some(App::SystemSounds), None] {
        wait(&watcher);
        watcher.rearm().unwrap();
        assert_eq!(watcher.get(OLD).unwrap(), expected);
        assert_eq!(watcher.get(CURRENT).unwrap().as_ref(), Some(&app));
        writer.0.stdin.as_mut().unwrap().write_all(&[1]).unwrap();
    }
    for [key, _] in stream_pairs() {
        StreamConfirmations::set(endpoint, key, Some(&app)).unwrap();
    }
    wait(&writer.0);
    assert!(writer.0.wait().unwrap().success());
    drop(watcher);

    let reopened = StreamConfirmations::watch(endpoint).unwrap();
    assert_eq!(reopened.get(OLD).unwrap(), None);
    assert_eq!(reopened.get(CURRENT).unwrap().as_ref(), Some(&app));
    for [key, rebuilt] in stream_pairs() {
        assert_eq!(reopened.get(key).unwrap().as_ref(), Some(&app));
        assert_eq!(reopened.get(rebuilt).unwrap(), Some(App::SystemSounds));
    }
}
