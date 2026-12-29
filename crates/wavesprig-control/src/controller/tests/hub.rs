use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use wavesprig_core::{ChannelMask, EndpointId, StreamFormat};
use wavesprig_shm::{is_process_alive, open_writer, qpc_now};
use wavesprig_transport::{BlockInfo, Samples};

use super::{fake_endpoint, start_controller, wait_for};
use crate::testing::read_wav;
use crate::{Command, LinkState, RecordingError, RecordingState};

const RATE: u32 = 48_000;
const BLOCK: usize = 480;

/// 第 `n` 帧的测试信号：左声道是精确可逆的锯齿（由采样值即可还原帧位置），右声道取反。
fn sample(n: u64, channel: usize) -> f32 {
    let saw = (n % 4096) as f32 / 8192.0;
    if channel == 0 { saw } else { -saw }
}

fn fake_host(endpoint: EndpointId, stop: Arc<AtomicBool>) -> thread::JoinHandle<u64> {
    let (hub, writer) = open_writer(endpoint, None).unwrap();
    let format = StreamFormat::new(RATE, 2, ChannelMask::STEREO).unwrap();
    let mut stream = writer
        .open_stream(format, qpc_now(), is_process_alive)
        .unwrap();
    thread::spawn(move || {
        let _keep = (hub, writer);
        let start = Instant::now();
        let mut frames = 0u64;
        let mut buffer = vec![0.0f32; BLOCK * 2];
        while !stop.load(Ordering::Acquire) && start.elapsed() < Duration::from_secs(30) {
            let due = Duration::from_secs_f64(frames as f64 / f64::from(RATE));
            if let Some(wait) = due.checked_sub(start.elapsed()) {
                thread::sleep(wait);
            }
            for (i, frame) in buffer.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                let n = frames + i as u64;
                frame[0] = sample(n, 0);
                frame[1] = sample(n, 1);
            }
            let info = BlockInfo {
                frames: BLOCK as u32,
                qpc: qpc_now(),
                engine_time: None,
                discontinuity: false,
            };
            // SAFETY: 缓冲区含 BLOCK 帧立体声采样，调用期间不被修改。
            unsafe { stream.push(Samples::Interleaved(buffer.as_ptr()), info) }.unwrap();
            frames += BLOCK as u64;
        }
        frames
    })
}

#[test]
fn monitor_levels_and_both_recordings_from_a_fake_host() {
    let temp = tempfile::tempdir().unwrap();
    let endpoint = fake_endpoint(9);
    let stop = Arc::new(AtomicBool::new(false));
    let host = fake_host(endpoint, Arc::clone(&stop));

    let (mut controller, updates) = start_controller(&temp);
    let send = controller.sender();
    send(0, Command::StartMonitor(endpoint));
    let snapshot = wait_for(&updates, |snapshot| {
        let live = &snapshot.live;
        live.link == LinkState::Receiving
            && live.streams.len() == 1
            && live.levels.iter().any(|l| l.peak > 0.2)
    });
    let live = &snapshot.live;
    assert_eq!(live.streams.first().map(|s| s.format.channels()), Some(2));
    assert_eq!(live.levels.len(), 2);

    send(
        0,
        Command::StartRecording {
            endpoint,
            mix: true,
            raw: true,
        },
    );
    wait_for(&updates, |s| {
        s.live
            .recording
            .as_ref()
            .is_some_and(|r| r.duration >= Duration::from_millis(700) && r.bytes > 100_000)
    });
    send(0, Command::StopRecording);
    let snapshot = wait_for(&updates, |s| {
        matches!(
            s.state.recording.as_ref().map(|r| &r.state),
            Some(RecordingState::Stopped { .. })
        )
    });
    let Some(RecordingState::Stopped {
        files,
        error,
        progress,
    }) = snapshot.state.recording.as_ref().map(|r| &r.state)
    else {
        unreachable!()
    };
    assert_eq!(*error, None);
    assert_eq!(files.len(), 2);
    assert!(progress.duration > Duration::from_millis(500));
    assert!(snapshot.live.recording.is_none());

    let raw = files
        .iter()
        .find(|f| f.to_string_lossy().contains("stream-"))
        .unwrap();
    let (channels, _, samples) = read_wav(raw);
    assert_eq!(channels, 2);
    assert!(samples.len() > RATE as usize, "{}", samples.len());
    // 原始录音逐位等于写者的信号：由首帧还原流内位置后逐帧比较。
    let first = (samples[0] * 8192.0) as u64;
    for (i, frame) in samples.as_chunks::<2>().0.iter().enumerate() {
        let n = first + i as u64;
        assert_eq!(*frame, [sample(n, 0), sample(n, 1)], "帧 {i}");
    }

    let mix = files.iter().find(|f| f.ends_with("mix.wav")).unwrap();
    let (channels, _, samples) = read_wav(mix);
    assert_eq!(channels, 2);
    let peak = samples.iter().fold(0.0f32, |m, x| m.max(x.abs()));
    assert!(peak > 0.3 && peak <= 0.9, "{peak}");

    // 让最后一次录音尝试失败；即使界面已停止接收通知，退出时也必须拿到错误。
    send(0, Command::SetRecordingsDir(raw.clone()));
    send(
        0,
        Command::StartRecording {
            endpoint,
            mix: true,
            raw: false,
        },
    );
    controller.shutdown().unwrap();
    let last = updates.into_iter().last().unwrap();
    let recording = last.state.recording.as_ref().unwrap();
    stop.store(true, Ordering::Release);
    assert!(host.join().unwrap() > 0);
    assert!(matches!(recording.error(), Some(RecordingError::Failed(_))));
}
