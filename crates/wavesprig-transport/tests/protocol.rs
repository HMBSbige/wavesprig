#![cfg(not(loom))]

mod common;

use std::{
    ops::Range,
    ptr::NonNull,
    sync::{Arc, Mutex},
};

use common::*;
use wavesprig_core::{ProcessIdentity, Qpc, StreamKey};
use wavesprig_transport::{
    BLOCKS_PER_STREAM, BlockInfo, CommitError, Failure, FailureCode, HUB_SIZE, HeapMemory,
    HubReader, HubWriter, LayoutError, METADATA_SIZE, OpenError, PushError, Read, STREAM_SLOTS,
    Samples, SharedMemory, Start, StreamInfo, StreamReader, StreamWriter, WritableMemory,
};

fn never_dead(_: u32, _: Option<u64>) -> bool {
    true
}

fn only(reader: &HubReader) -> StreamInfo {
    let mut streams = reader.streams();
    let only = streams.next().unwrap();
    assert!(streams.next().is_none());
    only
}

fn read_block(stream: &mut StreamReader, out: &mut [f32]) -> wavesprig_transport::BlockHeader {
    match stream.read(out) {
        Read::Block(header) => {
            check_block(&header, out, stream.format().channels());
            header
        }
        other => panic!("期望数据块，得到 {other:?}"),
    }
}

#[test]
fn round_trip_preserves_bits_and_metadata() {
    let (_, hub, reader) = hub();
    let mut stream = hub
        .open_stream(format(48_000, 2), Qpc::default(), never_dead)
        .unwrap();
    let listed = only(&reader);
    assert_eq!((listed.key, listed.ended), (stream.key(), false));
    assert_eq!(listed.key.owner, HOST);
    assert_eq!(
        (listed.format, listed.ring_frames),
        (format(48_000, 2), 32_768)
    );
    let mut out = vec![0.0; 4096];
    let mut sub = reader.attach(&listed, Start::Latest).unwrap();
    assert_eq!(sub.read(&mut out), Read::Pending);

    push(&mut stream, 480).unwrap();
    let data = pattern(480, 32, 2);
    let block = BlockInfo {
        engine_time: Some(42),
        discontinuity: true,
        ..info(480, 32)
    };
    // SAFETY: `data` 有 32 帧立体声。
    unsafe { stream.push(Samples::Interleaved(data.as_ptr()), block) }.unwrap();

    let first = read_block(&mut sub, &mut out);
    assert_eq!((first.frame_position, first.frames), (0, 480));
    assert!(!first.silent && !first.discontinuity && first.engine_time.is_none());
    let second = read_block(&mut sub, &mut out);
    assert_eq!((second.frame_position, second.frames), (480, 32));
    assert_eq!((second.engine_time, second.discontinuity), (Some(42), true));
    assert_eq!(sub.read(&mut out), Read::Pending);
}

#[test]
fn silent_blocks_take_no_ring_space() {
    let (_, hub, reader) = hub();
    let mut stream = hub
        .open_stream(format(8_000, 1), Qpc::default(), never_dead)
        .unwrap();
    let ring = only(&reader).ring_frames;
    let mut sub = reader.attach(&only(&reader), Start::Latest).unwrap();
    let mut out = vec![1.0; ring as usize];
    push(&mut stream, ring / 2).unwrap();
    for _ in 0..8 {
        push_silent(&mut stream, ring);
    }
    push(&mut stream, ring / 2).unwrap();

    assert_eq!(read_block(&mut sub, &mut out).frames, ring / 2);
    for _ in 0..8 {
        out.fill(1.0);
        let header = read_block(&mut sub, &mut out);
        assert!(header.silent);
    }
    let last = read_block(&mut sub, &mut out);
    assert_eq!(
        last.frame_position,
        u64::from(ring) * 8 + u64::from(ring / 2)
    );
}

#[test]
fn block_sizes_vary_and_wrap_the_ring() {
    let (_, hub, reader) = hub();
    let mut stream = hub
        .open_stream(format(48_000, 6), Qpc::default(), never_dead)
        .unwrap();
    let ring = only(&reader).ring_frames;
    let mut sub = reader.attach(&only(&reader), Start::Latest).unwrap();
    let mut out = vec![0.0; sub.max_block_samples()];
    let mut expected = 0;
    for frames in [1, 480, 7, ring, 3, ring - 1, 1024, 2] {
        push(&mut stream, frames).unwrap();
        let header = read_block(&mut sub, &mut out);
        assert_eq!((header.frame_position, header.frames), (expected, frames));
        expected += u64::from(frames);
    }
}

#[test]
fn rejected_blocks_advance_position_and_mark_discontinuity() {
    let (_, hub, reader) = hub();
    let mut stream = hub
        .open_stream(format(48_000, 2), Qpc::default(), never_dead)
        .unwrap();
    let ring = only(&reader).ring_frames;
    let mut sub = reader.attach(&only(&reader), Start::Latest).unwrap();
    let mut out = vec![0.0; sub.max_block_samples()];

    let big = vec![0.0f32; (ring as usize + 1) * 2];
    // SAFETY: `big` 足够容纳 ring + 1 帧。
    let too_large = unsafe { stream.push(Samples::Interleaved(big.as_ptr()), info(0, ring + 1)) };
    assert_eq!(too_large, Err(PushError::TooLarge));
    // SAFETY: 空指针在读取前即被拒绝。
    let null = unsafe { stream.push(Samples::Interleaved(std::ptr::null()), info(0, 4)) };
    assert_eq!(null, Err(PushError::InvalidBuffer));
    let words = [0u32; 16];
    let unaligned = words.as_ptr().cast::<u8>().wrapping_add(1).cast::<f32>();
    // SAFETY: 未对齐指针在读取前即被拒绝。
    let misaligned = unsafe { stream.push(Samples::Interleaved(unaligned), info(0, 4)) };
    assert_eq!(misaligned, Err(PushError::InvalidBuffer));
    push(&mut stream, 16).unwrap();

    let header = read_block(&mut sub, &mut out);
    assert_eq!(header.frame_position, u64::from(ring) + 9);
    assert!(header.discontinuity);
    assert_eq!(only(&reader).dropped_blocks, 3);
    let diagnostics = reader.diagnostics();
    assert_eq!(diagnostics.failures, 3);
    assert_eq!(
        diagnostics.last_failure.map(|f| f.code),
        Some(FailureCode::InvalidBuffer)
    );
}

#[test]
fn attaches_at_latest_or_earliest() {
    let (_, hub, reader) = hub();
    let mut stream = hub
        .open_stream(format(48_000, 2), Qpc::default(), never_dead)
        .unwrap();
    for _ in 0..10 {
        push(&mut stream, 100).unwrap();
    }
    let listed = only(&reader);
    let mut out = vec![0.0; 4096];

    let mut earliest = reader.attach(&listed, Start::Earliest).unwrap();
    assert_eq!(read_block(&mut earliest, &mut out).frame_position, 0);

    let mut latest = reader.attach(&listed, Start::Latest).unwrap();
    assert_eq!(latest.read(&mut out), Read::Pending);
    push(&mut stream, 100).unwrap();
    assert_eq!(read_block(&mut latest, &mut out).frame_position, 1000);
}

#[test]
fn earliest_skips_overwritten_history() {
    let (_, hub, reader) = hub();
    let mut stream = hub
        .open_stream(format(8_000, 1), Qpc::default(), never_dead)
        .unwrap();
    let ring = u64::from(only(&reader).ring_frames);
    // 采样环被写满三圈，描述环未满：起点由采样环决定。
    for _ in 0..12 {
        push(&mut stream, (ring / 4) as u32).unwrap();
    }
    let mut sub = reader.attach(&only(&reader), Start::Earliest).unwrap();
    let mut out = vec![0.0; sub.max_block_samples()];
    let first = read_block(&mut sub, &mut out);
    // 最早完整的是最后 4 块，再留 1/8 余量后从倒数第 3 块开始。
    assert_eq!(first.frame_position, ring * 9 / 4);
}

#[test]
fn lapped_reader_gets_exact_gap() {
    let (_, hub, reader) = hub();
    let mut stream = hub
        .open_stream(format(48_000, 1), Qpc::default(), never_dead)
        .unwrap();
    let mut sub = reader.attach(&only(&reader), Start::Latest).unwrap();
    let mut out = vec![0.0; sub.max_block_samples()];
    // 描述环被套圈。
    let blocks = BLOCKS_PER_STREAM as u64 * 2 + 5;
    for _ in 0..blocks {
        push(&mut stream, 3).unwrap();
    }
    assert_eq!(
        sub.read(&mut out),
        Read::Overrun {
            lost_frames: (blocks - 1) * 3
        }
    );
    assert_eq!(
        read_block(&mut sub, &mut out).frame_position,
        (blocks - 1) * 3
    );
    assert_eq!(sub.read(&mut out), Read::Pending);

    // 只有采样环被套圈：描述完好，采样已被覆盖。
    let ring = only(&reader).ring_frames;
    let base = stream.frame_position();
    for _ in 0..3 {
        push(&mut stream, ring / 2).unwrap();
    }
    assert_eq!(
        sub.read(&mut out),
        Read::Overrun {
            lost_frames: u64::from(ring)
        }
    );
    assert_eq!(
        read_block(&mut sub, &mut out).frame_position,
        base + u64::from(ring)
    );
}

#[test]
fn small_buffer_keeps_cursor() {
    let (_, hub, reader) = hub();
    let mut stream = hub
        .open_stream(format(48_000, 2), Qpc::default(), never_dead)
        .unwrap();
    let mut sub = reader.attach(&only(&reader), Start::Latest).unwrap();
    push(&mut stream, 64).unwrap();
    let mut small = vec![0.0; 127];
    assert_eq!(sub.read(&mut small), Read::BufferTooSmall { required: 128 });
    let mut out = vec![0.0; 128];
    assert_eq!(read_block(&mut sub, &mut out).frames, 64);
}

#[test]
fn ended_stream_drains_before_reporting_end() {
    let (_, hub, reader) = hub();
    let mut stream = hub
        .open_stream(format(48_000, 2), Qpc::default(), never_dead)
        .unwrap();
    let mut sub = reader.attach(&only(&reader), Start::Latest).unwrap();
    for _ in 0..3 {
        push(&mut stream, 10).unwrap();
    }
    drop(stream);
    assert!(only(&reader).ended);
    let mut out = vec![0.0; 64];
    for i in 0..3 {
        assert_eq!(read_block(&mut sub, &mut out).frame_position, i * 10);
    }
    assert_eq!(sub.read(&mut out), Read::Ended);
    assert_eq!(sub.read(&mut out), Read::Ended);
}

fn open(hub: &HubWriter, at: Qpc) -> StreamWriter {
    hub.open_stream(format(48_000, 2), at, never_dead).unwrap()
}

#[test]
fn sixty_four_streams_and_the_sixty_fifth_is_rejected() {
    let (_, hub, reader) = hub();
    let mut streams: Vec<_> = (0..STREAM_SLOTS)
        .map(|_| open(&hub, seconds(1.0)))
        .collect();
    let infos: Vec<_> = reader.streams().collect();
    assert_eq!(infos.len(), STREAM_SLOTS);
    let mut readers: Vec<_> = infos
        .iter()
        .map(|info| reader.attach(info, Start::Latest).unwrap())
        .collect();
    let mut out = vec![0.0; 4096];
    for (i, stream) in streams.iter_mut().enumerate() {
        push_silent(stream, i as u32 + 1);
        push(stream, 100).unwrap();
    }
    for i in 0..STREAM_SLOTS {
        assert_eq!(infos[i].key, streams[i].key());
        let sub = &mut readers[i];
        assert!(matches!(sub.read(&mut out), Read::Block(h) if h.silent));
        assert_eq!(read_block(sub, &mut out).frame_position, i as u64 + 1);
    }

    let now = seconds(2.0);
    assert_eq!(
        hub.open_stream(format(48_000, 2), now, never_dead).err(),
        Some(OpenError::SlotsExhausted)
    );
    let diagnostics = reader.diagnostics();
    assert_eq!(
        (diagnostics.streams_opened, diagnostics.streams_rejected),
        (STREAM_SLOTS as u64, 1)
    );
    assert_eq!(
        diagnostics.last_failure,
        Some(Failure {
            code: FailureCode::SlotsExhausted,
            hresult: 0,
            qpc: now,
        })
    );
    for stream in &mut streams {
        push(stream, 50).unwrap();
    }
    for (i, sub) in readers.iter_mut().enumerate() {
        let header = read_block(sub, &mut out);
        assert_eq!((header.frame_position, header.frames), (i as u64 + 101, 50));
        assert_eq!(sub.read(&mut out), Read::Pending);
    }
    assert_eq!(reader.streams().count(), STREAM_SLOTS);

    hub.reject_stream(Failure {
        code: FailureCode::Unknown(99),
        hresult: 0x8889_0008_u32 as i32,
        qpc: now,
    });
    let diagnostics = reader.diagnostics();
    assert_eq!(diagnostics.streams_rejected, 2);
    assert_eq!(
        diagnostics.last_failure.map(|f| (f.code, f.hresult)),
        Some((FailureCode::Unknown(99), 0x8889_0008_u32 as i32))
    );
}

#[test]
fn reuse_prefers_settled_then_free_then_recently_ended_slots() {
    let (_, hub, reader) = hub();
    let [mut s0, s1, mut s2, _s3] = std::array::from_fn(|_| open(&hub, seconds(1.0)));
    let old = reader.stream(0).unwrap();
    let mut old_reader = reader.attach(&old, Start::Latest).unwrap();
    let mut out = vec![0.0; 64];
    push(&mut s0, 8).unwrap();
    // 槽 2 不显式结束，以最近一块的时刻（2.2 s）为准。
    // SAFETY: 静音块不读取指针。
    unsafe {
        s2.push(
            Samples::Silent,
            BlockInfo {
                qpc: seconds(2.2),
                ..info(0, 10)
            },
        )
    }
    .unwrap();
    s1.end(seconds(2.0));
    s0.end(seconds(2.5));
    drop(s2);

    let mut alive = Vec::new();
    let mut open_at = |at: f64| {
        let stream = open(&hub, seconds(at));
        let key = stream.key();
        alive.push(stream);
        key
    };
    assert_eq!(open_at(3.9).slot, 4);
    assert_eq!(open_at(4.0).slot, 1);
    assert_eq!(open_at(4.1).slot, 5);
    assert_eq!(open_at(4.3).slot, 2);
    for slot in 6..STREAM_SLOTS {
        assert_eq!(open_at(4.4).slot, slot);
    }
    alive.pop().unwrap().end(seconds(4.45));
    let reopened = open(&hub, seconds(4.4));
    assert_eq!(reopened.key().slot, 0);
    assert_eq!(
        (reopened.key().generation, reopened.key().opened),
        (old.key.generation + 1, seconds(4.4))
    );
    assert_eq!(old_reader.read(&mut out), Read::Replaced);
    assert!(reader.attach(&old, Start::Latest).is_none());
    let last = open(&hub, seconds(4.5));
    assert_eq!(last.key().slot, STREAM_SLOTS - 1);
    assert_eq!(
        hub.open_stream(format(48_000, 2), seconds(4.5), never_dead)
            .err(),
        Some(OpenError::SlotsExhausted)
    );

    let listed = reader.stream(0).unwrap();
    assert_eq!(listed.key, reopened.key());
    assert!(reader.attach(&listed, Start::Earliest).is_some());
}

#[test]
fn attach_checks_the_whole_stream_identity() {
    let (_, hub, reader) = hub();
    let _stream = open(&hub, seconds(1.0));
    let info = reader.stream(0).unwrap();
    for forged in [
        StreamInfo {
            ring_frames: info.ring_frames * 2,
            ..info
        },
        StreamInfo {
            format: format(48_000, 8),
            ..info
        },
        StreamInfo {
            key: StreamKey {
                opened: seconds(0.5),
                ..info.key
            },
            ..info
        },
        StreamInfo {
            key: StreamKey {
                slot: STREAM_SLOTS,
                ..info.key
            },
            ..info
        },
    ] {
        assert!(
            reader.attach(&forged, Start::Latest).is_none(),
            "{forged:?}"
        );
    }

    // 重建的共享段：世代号从头开始，宿主不变。
    let (_, rebuilt, rebuilt_reader) = common::hub();
    let _again = open(&rebuilt, seconds(3.0));
    let again = rebuilt_reader.stream(0).unwrap();
    assert_eq!(
        (again.key.slot, again.key.generation, again.key.owner),
        (info.key.slot, info.key.generation, info.key.owner)
    );
    assert_ne!(again.key, info.key);
    assert!(rebuilt_reader.attach(&info, Start::Latest).is_none());
    assert!(rebuilt_reader.attach(&again, Start::Latest).is_some());
}

#[test]
fn opening_commits_the_ring_and_reports_commit_failures() {
    let memory = Arc::new(Committing::new());
    let hub = HubWriter::new(memory.clone(), HOST, frequency()).unwrap();
    let reader = HubReader::new(memory.clone()).unwrap();

    *memory.fail.lock().unwrap() = Some(0x8007_05af_u32 as i32);
    let now = seconds(1.0);
    let failed = hub.open_stream(format(48_000, 2), now, never_dead).err();
    let error = CommitError {
        hresult: 0x8007_05af_u32 as i32,
    };
    assert_eq!(failed, Some(OpenError::Commit(error)));
    assert_eq!(reader.streams().count(), 0);
    let diagnostics = reader.diagnostics();
    assert_eq!(
        (diagnostics.streams_opened, diagnostics.streams_rejected),
        (0, 1)
    );
    assert_eq!(
        diagnostics.last_failure,
        Some(Failure {
            code: FailureCode::MemoryCommit,
            hresult: error.hresult,
            qpc: now,
        })
    );

    *memory.fail.lock().unwrap() = None;
    let stereo = open(&hub, seconds(2.0));
    let surround = hub
        .open_stream(format(48_000, 8), seconds(2.0), never_dead)
        .unwrap();
    assert_eq!((stereo.key().slot, surround.key().slot), (0, 1));
    let ring = 2 * 1024 * 1024;
    assert_eq!(
        *memory.committed.lock().unwrap(),
        [
            METADATA_SIZE..METADATA_SIZE + 32_768 * 2 * 4,
            METADATA_SIZE..METADATA_SIZE + 32_768 * 2 * 4,
            METADATA_SIZE + ring..METADATA_SIZE + ring + 32_768 * 8 * 4,
        ]
    );
    assert_eq!(
        stereo.memory_ranges()[1],
        memory.committed.lock().unwrap()[1]
    );
    assert_eq!(
        surround.memory_ranges()[1],
        memory.committed.lock().unwrap()[2]
    );
    let [metadata, _] = surround.memory_ranges();
    assert_eq!((metadata.start % 4096, metadata.len() % 4096), (0, 0));
    assert!(metadata.end <= METADATA_SIZE);
    assert!(metadata.start >= hub.header_range().end);
    assert!(stereo.memory_ranges()[0].end <= metadata.start);
}

#[test]
fn only_committed_ranges_are_accessed() {
    let memory = Arc::new(Committing::new());
    *memory.readable.lock().unwrap() = METADATA_SIZE - 1;
    assert_eq!(
        HubWriter::new(memory.clone(), HOST, frequency()).err(),
        Some(LayoutError::NotReady)
    );
    assert_eq!(
        HubReader::new(memory.clone()).err(),
        Some(LayoutError::NotReady)
    );

    *memory.readable.lock().unwrap() = METADATA_SIZE;
    let hub = HubWriter::new(memory.clone(), HOST, frequency()).unwrap();
    let reader = HubReader::new(memory.clone()).unwrap();
    let _stream = open(&hub, seconds(1.0));
    let info = reader.stream(0).unwrap();
    assert!(reader.attach(&info, Start::Latest).is_none());
    *memory.readable.lock().unwrap() = usize::MAX;
    assert!(reader.attach(&info, Start::Latest).is_some());
}

struct Committing {
    heap: HeapMemory,
    fail: Mutex<Option<i32>>,
    committed: Mutex<Vec<Range<usize>>>,
    readable: Mutex<usize>,
}

impl Committing {
    fn new() -> Self {
        Self {
            heap: HeapMemory::new(),
            fail: Mutex::new(None),
            committed: Mutex::new(Vec::new()),
            readable: Mutex::new(usize::MAX),
        }
    }
}

// SAFETY: 委托给 `HeapMemory`，`committed` 只会少报。
unsafe impl SharedMemory for Committing {
    fn region(&self) -> NonNull<[u8]> {
        self.heap.region()
    }

    fn committed(&self, range: Range<usize>) -> bool {
        range.end <= *self.readable.lock().unwrap()
    }
}

// SAFETY: 委托给 `HeapMemory`；失败时不改变任何东西。
unsafe impl WritableMemory for Committing {
    fn commit(&self, range: Range<usize>) -> Result<(), CommitError> {
        self.committed.lock().unwrap().push(range.clone());
        match *self.fail.lock().unwrap() {
            Some(hresult) => Err(CommitError { hresult }),
            None => self.heap.commit(range),
        }
    }
}

#[test]
fn stream_info_reports_latest_block_time() {
    let (_, hub, reader) = hub();
    let mut streams: Vec<_> = (0..STREAM_SLOTS)
        .map(|_| open(&hub, Qpc::default()))
        .collect();
    let last = |slot| reader.stream(slot).unwrap().last_block;
    assert_eq!(last(0), None);

    push(&mut streams[0], 480).unwrap();
    assert_eq!(last(0), Some(Qpc::from_ticks(0)));
    push_silent(&mut streams[0], 480);
    assert_eq!(last(0), Some(Qpc::from_ticks(480)));
    let ring = reader.stream(0).unwrap().ring_frames;
    // SAFETY: 超限的块在读取采样前即被丢弃。
    let dropped = unsafe { streams[0].push(Samples::Silent, info(960, ring + 1)) };
    assert_eq!(dropped, Err(PushError::TooLarge));
    assert_eq!(last(0), Some(Qpc::from_ticks(480)));

    for _ in 0..BLOCKS_PER_STREAM + 3 {
        push_silent(&mut streams[1], 1);
    }
    assert_eq!(last(1), Some(Qpc::from_ticks(BLOCKS_PER_STREAM as u64 + 2)));

    drop(streams.remove(1));
    let ended = reader.stream(1).unwrap();
    assert!(ended.ended);
    assert_eq!(
        ended.last_block,
        Some(Qpc::from_ticks(BLOCKS_PER_STREAM as u64 + 2))
    );
    let reopened = open(&hub, Qpc::default());
    assert_eq!(reopened.key().slot, 1);
    assert_eq!(last(1), None);
    drop(streams);
}

#[test]
fn dead_owner_slots_are_reclaimed() {
    let (memory, hub, reader) = hub();
    let streams: Vec<_> = (0..STREAM_SLOTS)
        .map(|_| open(&hub, Qpc::default()))
        .collect();
    let mut out = vec![0.0; 64];
    let mut orphan = reader
        .attach(&reader.stream(0).unwrap(), Start::Latest)
        .unwrap();

    let successor = ProcessIdentity {
        pid: 200,
        created: 9,
    };
    let other = HubWriter::new(memory, successor, frequency()).unwrap();
    assert_eq!(reader.host(), Some(successor));
    let mut asked = 0;
    let refused = other.open_stream(format(48_000, 2), Qpc::default(), |pid, created| {
        assert_eq!((pid, created), (HOST.pid, Some(HOST.created)));
        asked += 1;
        true
    });
    assert_eq!(refused.err(), Some(OpenError::SlotsExhausted));
    assert_eq!(asked, STREAM_SLOTS);

    let reclaimed = other
        .open_stream(format(48_000, 2), Qpc::default(), |pid, _| pid != HOST.pid)
        .unwrap();
    assert_eq!(reclaimed.key().slot, 0);
    assert_eq!(orphan.read(&mut out), Read::Replaced);
    assert_eq!(reader.stream(0).unwrap().key.owner, successor);
    drop(streams);
}

struct InvalidRegion {
    buffer: Box<[u8]>,
    offset: usize,
    len: usize,
}

// SAFETY: 缓冲区由 Box 保活，偏移和长度在分配范围内；测试只读。
unsafe impl SharedMemory for InvalidRegion {
    fn region(&self) -> NonNull<[u8]> {
        NonNull::from(&self.buffer[self.offset..][..self.len])
    }

    fn committed(&self, _: Range<usize>) -> bool {
        true
    }
}

#[test]
fn rejects_invalid_regions() {
    let open = |len, skew| {
        let buffer = vec![0u8; len + 4096 + skew].into_boxed_slice();
        let offset = buffer.as_ptr().align_offset(4096) + skew;
        HubReader::new(Arc::new(InvalidRegion {
            buffer,
            offset,
            len,
        }))
        .err()
    };
    assert_eq!(
        open(HUB_SIZE - 1, 0),
        Some(LayoutError::TooSmall { len: HUB_SIZE - 1 })
    );
    assert_eq!(open(HUB_SIZE, 8), Some(LayoutError::Misaligned));
    assert_eq!(
        HubReader::new(Arc::new(HeapMemory::new())).err(),
        Some(LayoutError::NotReady)
    );

    // 在完整、已发布的头部中分别制造魔数和版本不符。
    for version in [false, true] {
        let (memory, _, _) = hub();
        let header = memory.region().cast::<u8>();
        use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
        // SAFETY: 头部已提交，魔数和版本分别为偏移 0 和 8 的对齐原子整数。
        unsafe {
            if version {
                header
                    .add(8)
                    .cast::<AtomicU32>()
                    .as_ref()
                    .fetch_xor(1, Ordering::Relaxed);
            } else {
                header
                    .cast::<AtomicU64>()
                    .as_ref()
                    .fetch_xor(1, Ordering::Relaxed);
            }
        }
        assert_eq!(
            HubReader::new(memory.clone()).err(),
            Some(LayoutError::Incompatible)
        );
        assert_eq!(
            HubWriter::new(memory, HOST, frequency()).err(),
            Some(LayoutError::Incompatible)
        );
    }
}
