use std::{
    env,
    hash::{BuildHasher, RandomState},
    io::{BufRead, BufReader},
    ops::Range,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    process::{Child, Command, Stdio},
    ptr::NonNull,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use wavesprig_core::{ChannelMask, EndpointId, StreamFormat};
use wavesprig_transport::{
    BlockInfo, CommitError, HUB_SIZE, HubReader, HubWriter, LayoutError, METADATA_SIZE, Read,
    Samples, SharedMemory, Start, StreamWriter, WritableMemory,
};
use windows::{
    Win32::{
        Foundation::{E_INVALIDARG, ERROR_ACCESS_DENIED, HANDLE, INVALID_HANDLE_VALUE},
        System::{
            Memory::{
                CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MEM_COMMIT, MapViewOfFile,
                PAGE_READONLY, PAGE_READWRITE, SEC_RESERVE,
            },
            Threading::{GetCurrentProcess, GetProcessWorkingSetSize},
        },
    },
    core::{Error, HSTRING},
};

use crate::{
    HubName, SharedHub, SharedHubView, ShmError,
    hub::{Namespace, open_section, query},
    is_process_alive, open_reader,
    process::current_process,
    qpc_frequency, qpc_now,
    security::{Dacl, FULL_ACCESS, Identity, READ_ACCESS, SYSTEM_SID, canonical_sid, inspect},
};

const CHILD: &str = "WAVESPRIG_SHM_CHILD";
const READ_CONTROL: u32 = 0x2_0000;

fn random_endpoint() -> EndpointId {
    let state = RandomState::new();
    EndpointId::from_u128(u128::from(state.hash_one(1)) << 64 | u128::from(state.hash_one(2)))
}

/// 测试只用 `Local\` 与当前用户 DACL，不需要提权。
fn local_hub(endpoint: EndpointId) -> Arc<SharedHub> {
    let me = Identity::current().unwrap();
    let dacl = Dacl {
        full: vec![me.user.clone()],
        read: Vec::new(),
    };
    Arc::new(SharedHub::create_in(endpoint, Namespace::Local, &dacl, &me).unwrap())
}

fn stereo() -> StreamFormat {
    StreamFormat::new(48_000, 2, ChannelMask::STEREO).unwrap()
}

fn sample(frame: u64, channel: usize) -> f32 {
    f32::from_bits((frame as u32 * 2 + channel as u32) & 0x3fff_ffff)
}

fn push(stream: &mut StreamWriter, start: u64, frames: u32) {
    let data: Vec<f32> = (start..start + u64::from(frames))
        .flat_map(|f| [sample(f, 0), sample(f, 1)])
        .collect();
    let info = BlockInfo {
        frames,
        qpc: qpc_now(),
        engine_time: None,
        discontinuity: false,
    };
    // SAFETY: `data` 恰有 frames 帧立体声。
    unsafe { stream.push(Samples::Interleaved(data.as_ptr()), info) }.unwrap();
}

fn drain(reader: &HubReader) -> u64 {
    let info = reader.streams().next().unwrap();
    let mut stream = reader.attach(&info, Start::Earliest).unwrap();
    let mut out = vec![0.0; stream.max_block_samples()];
    let mut frames = 0;
    loop {
        match stream.read(&mut out) {
            Read::Block(header) => {
                for (i, s) in out[..header.frames as usize * 2].iter().enumerate() {
                    let expected = sample(header.frame_position + i as u64 / 2, i % 2);
                    assert_eq!(s.to_bits(), expected.to_bits());
                }
                frames += u64::from(header.frames);
            }
            Read::Ended => return frames,
            other => panic!("{other:?}"),
        }
    }
}

fn writer(hub: &Arc<SharedHub>) -> HubWriter {
    HubWriter::new(hub.clone(), current_process().unwrap(), qpc_frequency()).unwrap()
}

fn committed(base: NonNull<u8>) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut offset = 0;
    loop {
        let info = query(base.as_ptr().wrapping_add(offset)).unwrap();
        if info.AllocationBase != base.as_ptr().cast() {
            return ranges;
        }
        if info.State == MEM_COMMIT {
            ranges.push((offset, offset + info.RegionSize));
        }
        offset += info.RegionSize;
    }
}

fn raw_section(endpoint: EndpointId, size: usize, reserve: bool) -> OwnedHandle {
    let name = HSTRING::from(Namespace::Local.object_name(endpoint));
    let protection = if reserve {
        PAGE_READWRITE | SEC_RESERVE
    } else {
        PAGE_READWRITE
    };
    // SAFETY: 参数有效；默认安全描述符。
    let handle = unsafe {
        CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            None,
            protection,
            0,
            size as u32,
            &name,
        )
    }
    .unwrap();
    // SAFETY: 句柄刚创建，归调用方所有。
    unsafe { OwnedHandle::from_raw_handle(handle.0) }
}

struct ChildProcess(Child);

impl ChildProcess {
    fn spawn(mode: &str, endpoint: EndpointId) -> Self {
        let child = Command::new(env::current_exe().unwrap())
            .args(["--exact", "tests::child_entry", "--ignored", "--nocapture"])
            .args(["--test-threads", "1"])
            .env(CHILD, format!("{mode} {endpoint}"))
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        Self(child)
    }

    /// 测试框架的进度文字可能与子进程输出同处一行。
    fn wait_for(&mut self, marker: &str) -> String {
        let stdout = self.0.stdout.as_mut().unwrap();
        let mut seen = Vec::new();
        for line in BufReader::new(stdout).lines() {
            let line = line.unwrap();
            if let Some(at) = line.find(marker) {
                return line[at..].to_owned();
            }
            seen.push(line);
        }
        panic!("子进程没有输出 {marker}：{seen:#?}")
    }
}

impl Drop for ChildProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[ignore = "子进程入口，由其他测试启动"]
fn child_entry() {
    let Ok(task) = env::var(CHILD) else {
        return;
    };
    let (mode, endpoint) = task.split_once(' ').unwrap();
    let opened = open_reader(endpoint.parse().unwrap()).unwrap();
    if mode == "probe" {
        let Some(reader) = opened else {
            println!("PROBE none");
            return;
        };
        let streams: Vec<_> = reader.streams().collect();
        let mut out = vec![0.0; 1 << 20];
        let attached = streams
            .iter()
            .filter_map(|info| reader.attach(info, Start::Earliest))
            .map(|mut stream| stream.read(&mut out))
            .count();
        println!("PROBE open {attached}/{}", streams.len());
        return;
    }
    let reader = opened.unwrap();
    match mode {
        "read" => println!("FRAMES {}", drain(&reader)),
        "hold" => {
            let info = reader.streams().next().unwrap();
            let mut stream = reader.attach(&info, Start::Latest).unwrap();
            let mut out = vec![0.0; stream.max_block_samples()];
            println!("ATTACHED");
            // 父进程会强杀本进程；万一父进程先退出，一分钟后自行结束。
            let deadline = Instant::now() + Duration::from_secs(60);
            while Instant::now() < deadline {
                stream.read(&mut out);
                thread::sleep(Duration::from_millis(1));
            }
        }
        _ => unreachable!("{mode}"),
    }
}

#[test]
fn independent_process_reads_stream() {
    let endpoint = random_endpoint();
    assert!(open_reader(endpoint).unwrap().is_none());
    let hub = local_hub(endpoint);
    let writer = writer(&hub);
    let mut stream = writer
        .open_stream(stereo(), qpc_now(), is_process_alive)
        .unwrap();
    assert!(hub.created);
    let reader = open_reader(endpoint).unwrap().unwrap();
    assert_eq!(reader.host(), Some(current_process().unwrap()));
    for i in 0..20 {
        push(&mut stream, i * 480, 480);
    }
    drop(stream);
    assert_eq!(drain(&reader), 9600);
    let mut child = ChildProcess::spawn("read", endpoint);
    assert_eq!(child.wait_for("FRAMES"), "FRAMES 9600");
    assert!(child.0.wait().unwrap().success());
}

#[test]
fn killed_reader_does_not_affect_writer() {
    let endpoint = random_endpoint();
    let hub = local_hub(endpoint);
    let writer = writer(&hub);
    let mut stream = writer
        .open_stream(stereo(), qpc_now(), is_process_alive)
        .unwrap();
    let reader = open_reader(endpoint).unwrap().unwrap();
    let info = reader.streams().next().unwrap();
    let mut local = reader.attach(&info, Start::Latest).unwrap();

    let mut child = ChildProcess::spawn("hold", endpoint);
    child.wait_for("ATTACHED");
    let pid = child.0.id();
    assert!(is_process_alive(pid, None));
    child.0.kill().unwrap();
    child.0.wait().unwrap();
    // 进程对象仍被 `child` 的句柄引用，但已退出。
    assert!(!is_process_alive(pid, None));

    for i in 0..10 {
        push(&mut stream, i * 480, 480);
    }
    let mut out = vec![0.0; local.max_block_samples()];
    for i in 0..10 {
        match local.read(&mut out) {
            Read::Block(header) => assert_eq!(header.frame_position, i * 480),
            other => panic!("{other:?}"),
        }
    }
    drop(child);
    assert!(!is_process_alive(pid, None));
}

#[test]
fn reader_view_cannot_write() {
    let endpoint = random_endpoint();
    let hub = local_hub(endpoint);
    writer(&hub);
    let view = SharedHubView::open(&HubName::new(endpoint))
        .unwrap()
        .unwrap();
    let info = query(view.base().as_ptr()).unwrap();
    assert_eq!(info.Protect, PAGE_READONLY);

    let handle = open_section(Namespace::Local, endpoint, FILE_MAP_READ.0).unwrap();
    // SAFETY: 句柄有效；预期失败。
    let writable =
        unsafe { MapViewOfFile(HANDLE(handle.as_raw_handle()), FILE_MAP_WRITE, 0, 0, 0) };
    assert!(writable.Value.is_null());
    assert_eq!(
        Error::from_thread().code(),
        ERROR_ACCESS_DENIED.to_hresult()
    );
}

#[test]
fn dacl_grants_exactly_the_policy() {
    let me = Identity::current().unwrap();
    let user = me.user.clone();
    let endpoint = random_endpoint();
    let _hub = local_hub(endpoint);
    assert_eq!(
        dacl_of(endpoint).unwrap(),
        (true, vec![(user.clone(), FULL_ACCESS)])
    );

    // 会话 0 的策略形态：宿主完全控制，登记的读者（此处为当前用户）只读。
    let endpoint = random_endpoint();
    let dacl = Dacl {
        full: vec![SYSTEM_SID.to_owned()],
        read: vec![user.clone()],
    };
    let _hub = SharedHub::create_in(endpoint, Namespace::Local, &dacl, &me).unwrap();
    assert_eq!(
        dacl_of(endpoint).unwrap(),
        (
            true,
            vec![(SYSTEM_SID.to_owned(), FULL_ACCESS), (user, READ_ACCESS)]
        )
    );
    let write = open_section(Namespace::Local, endpoint, FILE_MAP_WRITE.0);
    assert_eq!(
        write.err().map(|e| e.code()),
        Some(ERROR_ACCESS_DENIED.to_hresult())
    );
    assert!(open_section(Namespace::Local, endpoint, FILE_MAP_READ.0).is_ok());
}

fn dacl_of(endpoint: EndpointId) -> windows::core::Result<(bool, Vec<(String, u32)>)> {
    let handle = open_section(Namespace::Local, endpoint, READ_CONTROL)?;
    inspect::dacl_of(HANDLE(handle.as_raw_handle()))
}

#[test]
fn existing_segment_is_reused() {
    let endpoint = random_endpoint();
    let first = local_hub(endpoint);
    let writer = writer(&first);
    let mut stream = writer
        .open_stream(stereo(), qpc_now(), is_process_alive)
        .unwrap();
    push(&mut stream, 0, 100);

    // 非会话 0 中公开入口忽略读者列表，落在 Local\ 并复用同一段。
    let second = Arc::new(SharedHub::create(endpoint, ["S-1-5-32-545"]).unwrap());
    assert!(!second.created);
    let reader = HubReader::new(second).unwrap();
    assert_eq!(reader.streams().next().unwrap().key, stream.key());
}

#[test]
fn mismatched_size_is_rejected() {
    let me = Identity::current().unwrap();
    let dacl = Dacl {
        full: vec![me.user.clone()],
        read: Vec::new(),
    };
    for (size, reserve) in [
        (4096, false),
        (HUB_SIZE - 4096, true),
        (HUB_SIZE + 65536, true),
    ] {
        let endpoint = random_endpoint();
        let _section = raw_section(endpoint, size, reserve);
        let result = SharedHub::create_in(endpoint, Namespace::Local, &dacl, &me);
        assert!(
            matches!(result, Err(ShmError::SizeMismatch(s)) if s == size),
            "{size}: {:?}",
            result.err()
        );
        let result = SharedHubView::open(&HubName::new(endpoint));
        assert!(
            matches!(result, Err(ShmError::SizeMismatch(s)) if s == size),
            "{size}: {:?}",
            result.err()
        );
        assert!(open_reader(endpoint).is_err());
    }
}

#[test]
fn reader_waits_until_metadata_is_committed() {
    let endpoint = random_endpoint();
    let _section = raw_section(endpoint, HUB_SIZE, true);
    let view = SharedHubView::open(&HubName::new(endpoint))
        .unwrap()
        .unwrap();
    assert!(!view.committed(0..1));
    assert_eq!(
        HubReader::new(Arc::new(view)).err(),
        Some(LayoutError::NotReady)
    );
    assert!(open_reader(endpoint).unwrap().is_none());
    let mut child = ChildProcess::spawn("probe", endpoint);
    assert_eq!(child.wait_for("PROBE"), "PROBE none");
    assert!(child.0.wait().unwrap().success());

    let hub = local_hub(endpoint);
    assert!(!hub.created);
    let view = SharedHubView::open(&HubName::new(endpoint))
        .unwrap()
        .unwrap();
    assert_eq!(
        HubReader::new(Arc::new(view)).err(),
        Some(LayoutError::NotReady)
    );
    assert!(open_reader(endpoint).unwrap().is_none());
    let _writer = writer(&hub);
    assert!(open_reader(endpoint).unwrap().is_some());
    let mut child = ChildProcess::spawn("probe", endpoint);
    assert_eq!(child.wait_for("PROBE"), "PROBE open 0/0");
    assert!(child.0.wait().unwrap().success());
}

struct Uncommitting(Arc<SharedHub>);

// SAFETY: 委托给 `SharedHub`。
unsafe impl SharedMemory for Uncommitting {
    fn region(&self) -> NonNull<[u8]> {
        self.0.region()
    }

    fn committed(&self, range: Range<usize>) -> bool {
        self.0.committed(range)
    }
}

// SAFETY: 违反约定：`commit` 不提交。测试中的写者只占槽、不推入，不访问采样环。
unsafe impl WritableMemory for Uncommitting {
    fn commit(&self, _: Range<usize>) -> Result<(), CommitError> {
        Ok(())
    }
}

#[test]
fn reader_survives_writer_that_skips_commit() {
    let endpoint = random_endpoint();
    let hub = local_hub(endpoint);
    let rogue = HubWriter::new(
        Arc::new(Uncommitting(hub.clone())),
        current_process().unwrap(),
        qpc_frequency(),
    )
    .unwrap();
    let _stream = rogue
        .open_stream(stereo(), qpc_now(), is_process_alive)
        .unwrap();
    assert_eq!(committed(hub.base()), [(0, METADATA_SIZE)]);
    let reader = open_reader(endpoint).unwrap().unwrap();
    let info = reader.stream(0).unwrap();
    assert!(reader.attach(&info, Start::Earliest).is_none());
    let mut child = ChildProcess::spawn("probe", endpoint);
    assert_eq!(child.wait_for("PROBE"), "PROBE open 0/1");
    assert!(child.0.wait().unwrap().success());
}

#[test]
fn mismatched_version_is_rejected() {
    let endpoint = random_endpoint();
    let hub = local_hub(endpoint);
    drop(writer(&hub));
    let header = hub.base().cast::<std::sync::atomic::AtomicU32>();
    // SAFETY: 已提交的可写头部中版本字在偏移 8，按 u32 对齐，且无并发写者。
    unsafe { header.add(2).as_ref() }.fetch_xor(1, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(
        HubWriter::new(hub.clone(), current_process().unwrap(), qpc_frequency()).err(),
        Some(LayoutError::Incompatible)
    );
    assert!(matches!(
        open_reader(endpoint),
        Err(ShmError::Layout(LayoutError::Incompatible))
    ));
}

#[test]
fn samples_are_committed_on_demand() {
    let endpoint = random_endpoint();
    let hub = local_hub(endpoint);
    let writer = writer(&hub);
    let view = SharedHubView::open(&HubName::new(endpoint))
        .unwrap()
        .unwrap();
    assert_eq!(committed(hub.base()), [(0, METADATA_SIZE)]);
    assert_eq!(committed(view.base()), [(0, METADATA_SIZE)]);

    let mut stereo = writer
        .open_stream(stereo(), qpc_now(), is_process_alive)
        .unwrap();
    let format = StreamFormat::new(48_000, 8, ChannelMask::SURROUND_7_1).unwrap();
    let surround = writer
        .open_stream(format, qpc_now(), is_process_alive)
        .unwrap();
    let [_, stereo_ring] = stereo.memory_ranges();
    let [_, surround_ring] = surround.memory_ranges();
    assert_eq!(
        (stereo_ring.len(), surround_ring.len()),
        (256 << 10, 1 << 20)
    );
    // 槽 0 的采样环紧接元数据区，合并为一个区域。
    let expected = [
        (0, stereo_ring.end),
        (surround_ring.start, surround_ring.end),
    ];
    assert_eq!(committed(hub.base()), expected);
    assert_eq!(committed(view.base()), expected);

    let reader = HubReader::new(Arc::new(view)).unwrap();
    push(&mut stereo, 0, 480);
    drop(stereo);
    let info = reader.stream(0).unwrap();
    let mut sub = reader.attach(&info, Start::Earliest).unwrap();
    let mut out = vec![0.0; sub.max_block_samples()];
    assert!(matches!(sub.read(&mut out), Read::Block(h) if h.frames == 480));
    assert_eq!(out[959].to_bits(), sample(479, 1).to_bits());
}

#[test]
fn reader_sids_must_be_canonical() {
    assert_eq!(canonical_sid("S-1-5-18").as_deref(), Some(SYSTEM_SID));
    assert_eq!(
        canonical_sid("s-1-5-32-545").as_deref(),
        Some("S-1-5-32-545")
    );
    for bad in [
        "WD",
        "BA",
        "",
        "S-1-",
        "S-1-5-x",
        "S-1-5-18\0invalid",
        "S-1-5-18)(A;;GA;;;WD",
    ] {
        assert_eq!(canonical_sid(bad), None, "{bad}");
    }
}

fn working_set() -> (usize, usize) {
    let (mut min, mut max) = (0, 0);
    // SAFETY: 当前进程伪句柄与输出指针有效。
    unsafe { GetProcessWorkingSetSize(GetCurrentProcess(), &raw mut min, &raw mut max) }.unwrap();
    (min, max)
}

/// 本 crate 中只有这个测试锁定内存，工作集的前后对比不受并行测试干扰。
#[test]
fn locks_grow_working_set_and_roll_back() {
    let hub = local_hub(random_endpoint());
    let writer = writer(&hub);
    let before = working_set();
    let format = StreamFormat::new(48_000, 8, ChannelMask::SURROUND_7_1).unwrap();
    let streams: Vec<_> = (0..4)
        .map(|_| {
            writer
                .open_stream(format, qpc_now(), is_process_alive)
                .unwrap()
        })
        .collect();
    let mut locks = vec![hub.lock(writer.header_range()).unwrap()];
    thread::scope(|scope| {
        let pending: Vec<_> = streams
            .iter()
            .map(|stream| {
                let bytes: usize = stream.memory_ranges().iter().map(Range::len).sum();
                assert!(bytes > 1 << 20);
                scope.spawn(|| stream.memory_ranges().map(|r| hub.lock(r).unwrap()))
            })
            .collect();
        locks.extend(pending.into_iter().flat_map(|t| t.join().unwrap()));
    });
    let grown = working_set();
    assert!(grown.0 >= before.0 + (4 << 20), "{before:?} -> {grown:?}");
    drop(locks);
    assert_eq!(working_set(), before);

    let invalid = hub.lock(HUB_SIZE..HUB_SIZE + 1).err().unwrap();
    assert_eq!(invalid.code(), E_INVALIDARG);
    assert!(hub.lock(HUB_SIZE - 4096..HUB_SIZE).is_err());
    assert_eq!(working_set(), before);
}

#[test]
fn process_identity_and_liveness() {
    let me = current_process().unwrap();
    assert_eq!(me.pid, std::process::id());
    assert!(is_process_alive(me.pid, Some(me.created)));
    assert!(is_process_alive(me.pid, None));
    assert!(!is_process_alive(me.pid, Some(me.created + 1)));
    assert!(!is_process_alive(0xffff_fffc, None));
}
