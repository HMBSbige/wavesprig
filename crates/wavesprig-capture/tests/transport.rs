#![cfg(test)]

//! 走真实 wavesprig-transport（堆内存 Hub）的写者与读者。

use std::alloc::{GlobalAlloc, Layout as AllocLayout, System};
use std::cell::Cell;
use std::f64::consts::TAU;
use std::sync::Arc;

use wavesprig_capture::{
    Engine, HubSource, HubState, MixConfig, RawCapture, RawEvent, Selection, Source, StreamState,
};
use wavesprig_core::{ChannelMask, ProcessIdentity, Qpc, QpcFrequency, StreamFormat};
use wavesprig_transport::{
    BlockInfo, HeapMemory, HubWriter, STREAM_SLOTS, Samples, SharedMemory, StreamWriter,
    WritableMemory,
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
