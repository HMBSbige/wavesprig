#![cfg(test)]

//! 端到端：simhost 子进程经真实 DLL 写共享内存，本测试进程作为读者。

use std::{
    collections::{HashMap, hash_map::Entry},
    env,
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use wavesprig_core::{EndpointId, StreamKey};
use wavesprig_shm::{is_process_alive, open_reader};
use wavesprig_simhost::{
    library::find_built_dll,
    report::Report,
    signal::{decode_marker, marker_bits},
};
use wavesprig_transport::{FailureCode, HubReader, Read, Start, StreamInfo, StreamReader};
use windows::core::GUID;

const CHILD_ENDPOINT: &str = "WAVESPRIG_E2E_READER_ENDPOINT";
const CHILD_READY: &str = "WAVESPRIG_E2E_READER_READY";

fn endpoint() -> EndpointId {
    EndpointId::from_u128(GUID::new().unwrap().to_u128())
}

fn dll() -> PathBuf {
    find_built_dll(&env::current_exe().unwrap()).expect("找不到构建出的 wavesprig_apo.dll")
}

struct Process(Child);

impl Process {
    fn wait_report(mut self) -> Report {
        let mut stdout = Vec::new();
        std::io::Read::read_to_end(self.0.stdout.as_mut().unwrap(), &mut stdout).unwrap();
        let status = self.0.wait().unwrap();
        let report: Report = serde_json::from_slice(&stdout)
            .unwrap_or_else(|e| panic!("{e}：{}", String::from_utf8_lossy(&stdout)));
        assert!(status.success() && report.passed(), "{report:#?}");
        report
    }

    fn running(&mut self) -> bool {
        self.0.try_wait().unwrap().is_none()
    }

    fn kill(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.kill();
    }
}

fn simhost(endpoint: EndpointId, args: &[&str]) -> Process {
    let child = Command::new(env!("CARGO_BIN_EXE_wavesprig-simhost"))
        .arg("--dll")
        .arg(dll())
        .args(["--endpoint", &endpoint.to_string(), "--json"])
        .args(args)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    Process(child)
}

struct Collector {
    endpoint: EndpointId,
    hub: Option<HubReader>,
    streams: HashMap<StreamKey, Tracked>,
    buffer: Vec<f32>,
}

struct Tracked {
    info: StreamInfo,
    reader: StreamReader,
    /// 由标记解出的 simhost 流号。
    index: Option<u32>,
    first: Option<u64>,
    next: u64,
    frames: u64,
    lost: u64,
    overruns: u32,
    ended: bool,
    replaced: bool,
}

impl Collector {
    fn new(endpoint: EndpointId) -> Self {
        Self {
            endpoint,
            hub: None,
            streams: HashMap::new(),
            buffer: Vec::new(),
        }
    }

    fn poll(&mut self) {
        if self.hub.is_none() {
            self.hub = open_reader(self.endpoint).unwrap();
        }
        let Some(hub) = &self.hub else {
            return;
        };
        for info in hub.streams() {
            if let Entry::Vacant(entry) = self.streams.entry(info.key)
                && let Some(reader) = hub.attach(&info, Start::Earliest)
            {
                self.buffer
                    .resize(self.buffer.len().max(reader.max_block_samples()), 0.0);
                entry.insert(Tracked {
                    info,
                    reader,
                    index: None,
                    first: None,
                    next: 0,
                    frames: 0,
                    lost: 0,
                    overruns: 0,
                    ended: false,
                    replaced: false,
                });
            }
        }
        for tracked in self.streams.values_mut() {
            tracked.drain(&mut self.buffer);
        }
    }

    fn of(&self, pid: u32) -> Vec<&Tracked> {
        let mut streams: Vec<_> = self
            .streams
            .values()
            .filter(|t| t.info.key.owner.pid == pid)
            .collect();
        streams.sort_by_key(|t| t.index);
        streams
    }

    fn complete(&self, report: &Report, count: usize) -> Vec<&Tracked> {
        let streams = self.of(report.host_pid);
        assert_eq!(streams.len(), count);
        for (index, tracked) in streams.iter().enumerate() {
            assert_eq!(tracked.index, Some(index as u32));
            assert_eq!(
                (tracked.first, tracked.lost, tracked.frames),
                (Some(0), 0, report.streams[index].frames)
            );
            assert!(tracked.ended);
        }
        streams
    }
}

impl Tracked {
    fn drain(&mut self, buffer: &mut [f32]) {
        if self.ended || self.replaced {
            return;
        }
        let channels = self.info.format.channels();
        loop {
            match self.reader.read(buffer) {
                Read::Block(header) => {
                    let samples = &buffer[..header.frames as usize * channels];
                    let (index, _, _) = decode_marker(samples[0].to_bits()).expect("不是标记");
                    assert_eq!(*self.index.get_or_insert(index), index, "串流");
                    for (i, sample) in samples.iter().enumerate() {
                        let frame = header.frame_position + (i / channels) as u64;
                        let expected = marker_bits(index, frame, (i % channels) as u32);
                        assert_eq!(
                            sample.to_bits(),
                            expected,
                            "流 {index} 帧 {frame} 声道 {}",
                            i % channels
                        );
                    }
                    let first = *self.first.get_or_insert(header.frame_position);
                    if self.frames + self.lost == 0 {
                        self.next = first;
                    }
                    assert_eq!(
                        header.frame_position, self.next,
                        "流 {index} 出现未报告的缺口"
                    );
                    assert!(header.engine_time.is_some() && !header.silent);
                    self.next += u64::from(header.frames);
                    self.frames += u64::from(header.frames);
                }
                Read::Overrun { lost_frames } => {
                    self.lost += lost_frames;
                    self.next += lost_frames;
                    self.overruns += 1;
                }
                Read::Pending => return,
                Read::Ended => {
                    self.ended = true;
                    return;
                }
                Read::Replaced => {
                    self.replaced = true;
                    return;
                }
                other => panic!("读取失败：{other:?}"),
            }
        }
    }
}

fn poll_until(
    collector: &mut Collector,
    timeout: Duration,
    mut done: impl FnMut(&Collector) -> bool,
) {
    let start = Instant::now();
    while !done(collector) {
        assert!(start.elapsed() < timeout, "等待超时");
        collector.poll();
        thread::sleep(Duration::from_millis(5));
    }
}

fn collect_until_exit(collector: &mut Collector, host: &mut Process) {
    poll_until(collector, Duration::from_secs(60), |_| !host.running());
    collector.poll();
}

#[test]
fn multi_stream_pcm_arrives_bit_exact() {
    let endpoint = endpoint();
    let mut host = simhost(
        endpoint,
        &[
            "--streams",
            "3",
            "--channels",
            "8",
            "--mask",
            "0x63f",
            "--duration",
            "3s",
            "--stagger",
            "300ms",
            "--preroll",
            "1500ms",
            "--jitter",
            "1ms",
            "--ppm",
            "120",
        ],
    );
    let mut collector = Collector::new(endpoint);
    collect_until_exit(&mut collector, &mut host);
    let report = host.wait_report();
    for tracked in collector.complete(&report, 3) {
        assert_eq!(tracked.info.format.mask().bits(), 0x63f);
    }
}

#[test]
fn sixty_five_streams_fill_the_hub_and_all_pass_through() {
    let endpoint = endpoint();
    let mut host = simhost(
        endpoint,
        &[
            "--streams",
            "65",
            "--channels",
            "1",
            "--duration",
            "2s",
            "--preroll",
            "1500ms",
        ],
    );
    let mut collector = Collector::new(endpoint);
    collect_until_exit(&mut collector, &mut host);
    let report = host.wait_report();
    assert_eq!(report.streams.len(), 65);
    collector.complete(&report, 64);
    let diagnostics = collector.hub.as_ref().unwrap().diagnostics();
    assert_eq!(
        (diagnostics.streams_opened, diagnostics.streams_rejected),
        (64, 1)
    );
    assert_eq!(
        diagnostics.last_failure.map(|f| f.code),
        Some(FailureCode::SlotsExhausted)
    );
}

#[test]
fn paused_reader_sees_exact_gap_and_host_is_unaffected() {
    let endpoint = endpoint();
    let mut host = simhost(
        endpoint,
        &[
            "--streams",
            "2",
            "--duration",
            "4s",
            "--preroll",
            "1s",
            "--in-place",
        ],
    );
    let mut collector = Collector::new(endpoint);
    poll_until(&mut collector, Duration::from_secs(20), |c| {
        c.streams.len() == 2 && c.streams.values().all(|t| t.frames >= 48_000)
    });
    // 读者停顿远超采样环（2 声道 48 kHz 约 0.68 秒）。
    thread::sleep(Duration::from_millis(1500));
    collect_until_exit(&mut collector, &mut host);
    let report = host.wait_report();
    let streams = collector.of(report.host_pid);
    assert_eq!(streams.len(), 2);
    assert_eq!(report.streams.len(), 2);
    for (tracked, expected) in streams.iter().zip(&report.streams) {
        assert!(
            tracked.overruns >= 1 && tracked.lost >= 48_000,
            "缺口 {}",
            tracked.lost
        );
        assert_eq!(
            tracked.frames + tracked.lost,
            expected.frames,
            "读到的帧与缺口之和应等于写入的帧"
        );
        assert!(tracked.ended);
    }
}

#[test]
fn killed_reader_does_not_affect_host() {
    let endpoint = endpoint();
    let mut host = simhost(
        endpoint,
        &["--streams", "2", "--duration", "4s", "--preroll", "1s"],
    );
    let mut reader = Process(
        Command::new(env::current_exe().unwrap())
            .args(["--exact", "reader_child", "--ignored", "--nocapture"])
            .env(CHILD_ENDPOINT, endpoint.to_string())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut collector = Collector::new(endpoint);
    let lines = BufReader::new(reader.0.stdout.take().unwrap());
    let ready = thread::spawn(move || {
        lines
            .lines()
            .any(|line| line.is_ok_and(|l| l == CHILD_READY))
    });
    poll_until(&mut collector, Duration::from_secs(20), |_| {
        ready.is_finished()
    });
    assert!(ready.join().unwrap(), "读者子进程未开始读取");
    reader.kill();
    collect_until_exit(&mut collector, &mut host);
    let report = host.wait_report();
    collector.complete(&report, 2);
}

#[test]
#[ignore = "由 killed_reader_does_not_affect_host 作为子进程启动"]
fn reader_child() {
    let Ok(endpoint) = env::var(CHILD_ENDPOINT) else {
        return;
    };
    let mut collector = Collector::new(endpoint.parse().unwrap());
    poll_until(&mut collector, Duration::from_secs(30), |c| {
        c.streams.values().any(|t| t.frames > 0)
    });
    println!("{CHILD_READY}");
    std::io::stdout().flush().unwrap();
    poll_until(&mut collector, Duration::from_secs(60), |_| false);
}

#[test]
fn restarted_host_is_rediscovered() {
    let endpoint = endpoint();
    let mut first = simhost(
        endpoint,
        &["--streams", "62", "--channels", "1", "--duration", "60s"],
    );
    let first_pid = first.0.id();
    let mut collector = Collector::new(endpoint);
    poll_until(&mut collector, Duration::from_secs(20), |c| {
        let streams = c.of(first_pid);
        streams.len() == 62 && streams.iter().all(|t| t.frames >= 24_000)
    });
    first.kill();
    collector.poll();
    let dead: Vec<_> = collector.of(first_pid).iter().map(|t| t.info).collect();
    assert!(
        dead.iter()
            .all(|s| !s.ended && !is_process_alive(s.key.owner.pid, Some(s.key.owner.created)))
    );

    // 2 个空槽之外，再回收 2 个所有者已不存在的槽。
    let mut second = simhost(
        endpoint,
        &["--streams", "4", "--duration", "2s", "--preroll", "500ms"],
    );
    collect_until_exit(&mut collector, &mut second);
    let report = second.wait_report();
    assert_eq!(
        collector.hub.as_ref().unwrap().host().unwrap().pid,
        report.host_pid
    );
    let streams = collector.complete(&report, 4);
    let reclaimed = streams
        .iter()
        .filter(|t| {
            dead.iter().any(|d| {
                d.key.slot == t.info.key.slot && t.info.key.generation == d.key.generation + 1
            })
        })
        .count();
    assert_eq!(reclaimed, 2);
    let replaced = collector
        .of(first_pid)
        .iter()
        .filter(|t| t.replaced)
        .count();
    assert_eq!(replaced, 2);
}

#[test]
fn hosted_effect_output_matches_direct_and_tap_is_input() {
    for version in ["1", "3"] {
        let endpoint = endpoint();
        let mut host = simhost(
            endpoint,
            &[
                "--fake-version",
                version,
                "--host",
                "fake",
                "--channels",
                "2",
                "--mask",
                "0x3",
                "--output-channels",
                "8",
                "--output-mask",
                "0x63f",
                "--streams",
                "2",
                "--duration",
                "2s",
                "--preroll",
                "500ms",
            ],
        );
        let mut collector = Collector::new(endpoint);
        collect_until_exit(&mut collector, &mut host);
        let report = host.wait_report();
        assert!(report.hosted);
        for tracked in collector.complete(&report, 2) {
            assert_eq!(tracked.info.format.channels(), 2);
        }
    }
}
