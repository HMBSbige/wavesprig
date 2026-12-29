#![cfg(test)]

//! 走真实 wavesprig-transport（堆内存 Hub）的写者与读者。

use std::alloc::{GlobalAlloc, Layout as AllocLayout, System};
use std::cell::Cell;
use std::f64::consts::TAU;
use std::sync::Arc;

use wavesprig_capture::{
    Engine, HubSource, HubState, MixConfig, RawCapture, RawEvent, Selection, Source, SourceError,
    StreamState,
};
use wavesprig_core::{ChannelMask, ProcessIdentity, Qpc, QpcFrequency, StreamFormat};
use wavesprig_transport::{
    BLOCKS_PER_STREAM, BlockInfo, HeapMemory, HubWriter, PushError, STREAM_SLOTS, Samples,
    SharedMemory, StreamWriter, WritableMemory,
};

/// 只统计打开了计数开关的线程上的分配。
struct CountingAllocator;

thread_local! {
    static ALLOCATIONS: Cell<Option<usize>> = const { Cell::new(None) };
}

fn note_allocation() {
    ALLOCATIONS.update(|count| count.map(|n| n + 1));
}

// SAFETY: 原样转发给系统分配器，只额外计数。
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: AllocLayout) -> *mut u8 {
        note_allocation();
        // SAFETY: 调用方满足 `GlobalAlloc::alloc` 的约定，原样转发。
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: AllocLayout) {
        // SAFETY: `ptr` 由同一系统分配器以 `layout` 分配。
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: AllocLayout, new_size: usize) -> *mut u8 {
        note_allocation();
        // SAFETY: `ptr` 来自 System，调用方保证布局与新大小有效。
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: CountingAllocator = CountingAllocator;

const FREQ: u64 = 10_000_000;
const HOST: ProcessIdentity = ProcessIdentity {
    pid: 4242,
    created: 7,
};

const FREQUENCY: QpcFrequency = QpcFrequency::new(FREQ).unwrap();

fn hub() -> (Arc<HeapMemory>, HubWriter) {
    let memory = Arc::new(HeapMemory::new());
    let writable: Arc<dyn WritableMemory> = memory.clone();
    let writer = HubWriter::new(writable, HOST, FREQUENCY).unwrap();
    (memory, writer)
}

fn source(memory: &Arc<HeapMemory>) -> impl Source + use<> {
    let memory = Arc::clone(memory);
    HubSource::new(
        move || Ok(Arc::clone(&memory) as Arc<dyn SharedMemory>),
        |host| host == HOST,
    )
}

fn push(writer: &mut StreamWriter, samples: &[f32], frames: u32, qpc: u64) {
    let info = BlockInfo {
        frames,
        qpc: Qpc::from_ticks(qpc),
        engine_time: None,
        discontinuity: false,
    };
    // SAFETY: `samples` 含 `frames * channels` 个采样，调用期间不被写入。
    unsafe { writer.push(Samples::Interleaved(samples.as_ptr()), info) }.unwrap();
}

#[test]
fn interrupted_registration_requires_a_unique_live_stream_owner() {
    let (memory, first) = hub();
    let format = StreamFormat::new(48_000, 2, ChannelMask::STEREO).unwrap();
    let start = Qpc::from_ticks(FREQ);
    let old = first.open_stream(format, start, |_, _| true).unwrap();
    memory.interrupt_registration();
    let next = ProcessIdentity {
        pid: HOST.pid,
        created: HOST.created + 1,
    };
    let second = HubWriter::new(memory.clone(), next, FREQUENCY).unwrap();
    let new = second.open_stream(format, start, |_, _| true).unwrap();
    let mut reader = HubSource::new(|| Ok(memory.clone() as Arc<dyn SharedMemory>), |_| true);
    assert_eq!(reader.check(None), Err(SourceError::NotReady));
    let mut only_first = source(&memory);
    assert_eq!(only_first.check(None), Ok(HOST));
    drop(old);
    assert_eq!(reader.check(None), Ok(next));
    assert_eq!(only_first.check(Some(HOST)), Err(SourceError::NotReady));
    drop(new);
    assert_eq!(reader.check(Some(next)), Err(SourceError::NotReady));
}

fn stereo_stream(writer: &HubWriter, now: u64) -> StreamWriter {
    let format = StreamFormat::new(48_000, 2, ChannelMask::STEREO).unwrap();
    writer
        .open_stream(format, Qpc::from_ticks(now), |_, _| true)
        .unwrap()
}

fn stereo_engine(source: impl Source) -> Engine<impl Source> {
    Engine::new(
        source,
        FREQUENCY,
        48_000,
        MixConfig::default(),
        Selection::All,
    )
}

#[test]
fn mixing_and_raw_capture_drain_exit_tail_unless_deselected() {
    use std::collections::BTreeSet;

    for selected in [true, false] {
        let (memory, writer) = hub();
        let mut stream = stereo_stream(&writer, FREQ);
        let alive = Cell::new(true);
        let source = || HubSource::new(|| Ok(memory.clone()), |_| alive.get());
        let mut engine = stereo_engine(source());
        let mut raw = RawCapture::new(source(), FREQUENCY, Selection::All);
        let mut tail_peak = 0.0_f32;
        let mut raw_tail = Vec::new();
        for ms in (0..=560).step_by(10) {
            let now = FREQ + ms * FREQ / 1000;
            // 恰逢存活检查；最后一块刚发布，仍在混音延迟预算内。
            if ms == 500 {
                push(&mut stream, &[0.5; 960], 480, now);
                alive.set(false);
                if !selected {
                    engine.set_selection(Selection::Streams(BTreeSet::new()));
                    raw.set_selection(Selection::Streams(BTreeSet::new()));
                }
            }
            raw.poll(Qpc::from_ticks(now), |event| {
                if let RawEvent::Block { samples, .. } = event {
                    raw_tail.extend_from_slice(samples);
                }
            });
            if let Some(block) = engine.next_block(Qpc::from_ticks(now)) {
                for sample in block.planar() {
                    tail_peak = tail_peak.max(sample.abs());
                }
            }
        }
        if selected {
            assert!(tail_peak > 0.1, "final block was lost: {tail_peak}");
        } else {
            assert_eq!(tail_peak, 0.0, "deselected stream drained its tail");
        }
        assert_eq!(raw_tail, vec![0.5; if selected { 960 } else { 0 }]);
        assert_eq!(engine.status().host, None);
        assert_eq!(raw.host(), None);
    }
}

#[test]
fn host_change_keeps_new_stream_separate_from_old_tail() {
    for reuse_slot in [false, true] {
        let (memory, first) = hub();
        let mut old = stereo_stream(&first, FREQ);
        let old_key = old.key();
        let source = || HubSource::new(|| Ok(memory.clone()), |_| true);
        let mut raw = RawCapture::new(source(), FREQUENCY, Selection::All);
        let mut engine = stereo_engine(source());
        raw.poll(Qpc::from_ticks(FREQ), |_| {});
        let _ = engine.next_block(Qpc::from_ticks(FREQ));
        push(&mut old, &[0.5; 960], 480, FREQ);
        old.end(Qpc::from_ticks(FREQ));
        // 只有过了复用宽限期，结束槽才会优先于空槽。
        let now = FREQ + if reuse_slot { 3 * FREQ } else { FREQ / 100 };
        let successor = ProcessIdentity {
            created: HOST.created + 1,
            ..HOST
        };
        let second = HubWriter::new(memory.clone(), successor, FREQUENCY).unwrap();
        let mut new = stereo_stream(&second, now);
        let new_key = new.key();
        assert_eq!(new_key.slot == old_key.slot, reuse_slot);
        let mut blocks = Vec::new();
        // 第二块验证新宿主的流没有被旧宿主的结束事件一并关闭。
        for tick in now..=now + 1 {
            push(&mut new, &[0.75; 960], 480, tick);
            raw.poll(Qpc::from_ticks(tick), |event| {
                if let RawEvent::Block { key, samples, .. } = event {
                    assert_eq!(samples, &[if key == old_key { 0.5 } else { 0.75 }; 960]);
                    blocks.push(key);
                }
            });
            let _ = engine.next_block(Qpc::from_ticks(tick));
        }
        let expected = if reuse_slot {
            vec![new_key, new_key]
        } else {
            vec![old_key, new_key, new_key]
        };
        assert_eq!(blocks, expected);
        let status = engine.status();
        assert_eq!(status.host, Some(successor));
        let new_stream = status.streams.iter().find(|s| s.key == new_key).unwrap();
        assert_eq!(new_stream.state, StreamState::Receiving);
    }
}

#[test]
fn an_interrupted_host_check_does_not_replay_or_skip_the_surviving_stream() {
    let (memory, writer) = hub();
    let mut first = stereo_stream(&writer, FREQ);
    let source = HubSource::new(|| Ok(memory.clone() as Arc<dyn SharedMemory>), |_| true);
    let mut raw = RawCapture::new(source, FREQUENCY, Selection::All);
    let mut opened = Vec::new();
    let mut blocks = Vec::new();
    let mut poll = |at| {
        raw.poll(Qpc::from_ticks(at), |event| match event {
            RawEvent::Started { key, .. } => opened.push(key),
            RawEvent::Block { key, header, .. } => blocks.push((key, header.frame_position)),
            _ => {}
        });
    };
    poll(FREQ);
    push(&mut first, &[0.25; 2], 1, FREQ);
    poll(FREQ + 1);
    memory.interrupt_registration();
    let other = ProcessIdentity {
        created: HOST.created + 1,
        ..HOST
    };
    let second = HubWriter::new(memory.clone(), other, FREQUENCY).unwrap();
    let competing = stereo_stream(&second, 2 * FREQ);
    poll(2 * FREQ);
    push(&mut first, &[0.5; 2], 1, 3 * FREQ);
    drop(competing);
    poll(4 * FREQ);

    // 没有活动流时会释放映射；在旧槽宽限期内重连，不能重新交付已结束的流。
    let key = first.key();
    first.end(Qpc::from_ticks(4 * FREQ));
    poll(4 * FREQ + FREQ / 10);
    let mut next = stereo_stream(&writer, 4 * FREQ + FREQ / 5);
    assert_ne!(next.key().slot, key.slot);
    push(&mut next, &[0.75; 2], 1, 4 * FREQ + FREQ / 5);
    poll(4 * FREQ + FREQ / 4);
    assert_eq!(opened, [key, next.key()]);
    assert_eq!(blocks, [(key, 0), (key, 1), (next.key(), 0)]);
}

#[test]
fn raw_gaps_begin_at_attachment_and_are_not_counted_twice() {
    let reject = |stream: &mut StreamWriter| {
        let info = BlockInfo {
            frames: 480,
            qpc: Qpc::from_ticks(FREQ),
            engine_time: None,
            discontinuity: false,
        };
        // SAFETY: 空指针在读取前即被拒绝，非零帧数仍推进流内位置。
        let rejected = unsafe { stream.push(Samples::Interleaved(std::ptr::null()), info) };
        assert_eq!(rejected, Err(PushError::InvalidBuffer));
    };
    for (history, rejected, overrun) in [
        (0, false, false),
        (0, true, false),
        (4, true, false),
        (4, false, true),
    ] {
        let (memory, writer) = hub();
        let mut stream = stereo_stream(&writer, FREQ);
        if history != 0 {
            push(&mut stream, &[0.25; 8], history, FREQ);
        }
        if rejected {
            reject(&mut stream);
        }
        let history = stream.frame_position();
        let mut raw = RawCapture::new(source(&memory), FREQUENCY, Selection::All);
        let mut publish = || {
            if overrun {
                for _ in 0..BLOCKS_PER_STREAM {
                    push(&mut stream, &[0.5; 2], 1, FREQ);
                }
            } else {
                reject(&mut stream);
            }
            push(&mut stream, &[0.5; 2], 1, FREQ);
        };
        let mut gaps = Vec::new();
        let mut positions = Vec::new();
        // 首轮紧跟附着，下一轮已有成功交付的帧。两者都只报告附着后的缺口。
        for round in 0..2 {
            if round == 1 {
                publish();
            }
            raw.poll(Qpc::from_ticks(FREQ + round), |event| match event {
                RawEvent::Started { .. } => publish(),
                RawEvent::Gap {
                    position, frames, ..
                } => gaps.push((position, frames)),
                RawEvent::Block { header, .. } => positions.push(header.frame_position),
                RawEvent::Ended { .. } => panic!("unexpected end"),
            });
        }
        let lost = if overrun {
            BLOCKS_PER_STREAM as u64
        } else {
            480
        };
        assert_eq!(gaps, [(history, lost), (history + lost + 1, lost)]);
        assert_eq!(positions, [history + lost, history + 2 * lost + 1]);
    }
}

#[test]
fn mixing_and_raw_capture_over_heap_hub() {
    check_mix(1, None, 4000);
    check_mix(STREAM_SLOTS, None, 2000);
    check_mix(STREAM_SLOTS, Some(37), 2000);
}

fn check_mix(count: usize, chosen: Option<usize>, duration_ms: u64) {
    let (memory, writer) = hub();
    let format = StreamFormat::new(48_000, 2, ChannelMask::STEREO).unwrap();
    let start = 1000 * FREQ;
    let mut streams: Vec<_> = (0..count)
        .map(|_| {
            writer
                .open_stream(format, Qpc::from_ticks(start), |_, _| true)
                .unwrap()
        })
        .collect();
    let selection = match chosen {
        Some(slot) => Selection::Streams([streams[slot].key()].into()),
        None => Selection::All,
    };
    let mut engine = Engine::new(
        source(&memory),
        FREQUENCY,
        48_000,
        MixConfig::default(),
        selection,
    );
    let mut raw = RawCapture::new(source(&memory), FREQUENCY, Selection::All);
    // 各流频率不同，总和不触发限幅，漏掉或重复任一条都会使混音偏离。
    let tone = |i: usize, t: f64| {
        if count == 1 {
            0.5 * (TAU * 1000.0 * t).sin()
        } else {
            (0.25 / count as f64) * (TAU * (100.0 + 37.0 * i as f64) * t).sin()
        }
    };
    let mut block = vec![0.0_f32; 960];
    let mut output = None;
    let mut raw_checked = vec![0_u64; count];
    let sample_at = start + (duration_ms - 500) * FREQ / 1000;
    for ms in 0..duration_ms {
        let now = start + ms * FREQ / 1000;
        if ms % 10 == 0 {
            for (i, stream) in streams.iter_mut().enumerate() {
                let pos = stream.frame_position();
                for (j, frame) in block.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                    frame.fill(tone(i, (pos + j as u64) as f64 / 48_000.0) as f32);
                }
                push(stream, &block, 480, now);
            }
        }
        // 首次附着和保存输出需要分配，只统计稳态。
        if ms == 500 {
            ALLOCATIONS.set(Some(0));
        }
        if ms == duration_ms - 600 {
            assert_eq!(ALLOCATIONS.replace(None), Some(0));
        }
        while let Some(b) = engine.next_block(Qpc::from_ticks(now)) {
            if output.is_none() && b.time.ticks() >= sample_at {
                output = Some((b.time.ticks(), b.channel(0).to_vec()));
            }
        }
        raw.poll(Qpc::from_ticks(now), |e| {
            if let RawEvent::Block {
                key,
                header,
                samples,
            } = e
            {
                for (j, frame) in samples.as_chunks::<2>().0.iter().enumerate() {
                    let t = (header.frame_position + j as u64) as f64 / 48_000.0;
                    let want = tone(key.slot, t) as f32;
                    assert!(frame.iter().all(|x| x.to_bits() == want.to_bits()));
                }
                raw_checked[key.slot] += u64::from(header.frames);
            }
        });
    }
    assert!(
        raw_checked.iter().all(|&frames| frames >= 48_000),
        "{raw_checked:?}"
    );

    let status = engine.status();
    assert_eq!(status.hub, HubState::Receiving);
    assert!(
        status
            .streams
            .iter()
            .all(|s| s.state == StreamState::Receiving)
    );
    let mut slots: Vec<_> = status.streams.iter().map(|s| s.key.slot).collect();
    slots.sort_unstable();
    let expected: Vec<_> = match chosen {
        Some(slot) => vec![slot],
        None => (0..count).collect(),
    };
    assert_eq!(slots, expected);
    assert_eq!(status.unselected_receiving, count - expected.len());
    assert_eq!(
        status.totals.gaps + status.totals.late_frames + status.totals.reanchors,
        0
    );

    let (time, samples) = output.unwrap();
    for (j, &y) in samples.iter().enumerate() {
        let t = (time - start) as f64 / FREQ as f64 + j as f64 / 48_000.0;
        let expected: f64 = expected.iter().map(|&i| tone(i, t)).sum();
        assert!(
            (f64::from(y) - expected).abs() < 1e-5,
            "{j}: {y} vs {expected}"
        );
    }
}
