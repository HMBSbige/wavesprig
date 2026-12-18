#![cfg(test)]
#![cfg(not(loom))]

mod common;

use std::{
    hint,
    sync::{
        Arc, Barrier,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use common::*;
use wavesprig_core::Qpc;
use wavesprig_transport::{
    BLOCKS_PER_STREAM, HubReader, Read, Samples, Start, StreamReader, StreamWriter,
};

const CHANNELS: usize = 4;
const RATE: u32 = 48_000;

/// 固定种子的 xorshift，块大小可复现。
struct Sizes(u64);

impl Sizes {
    fn next(&mut self, max: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % u64::from(max)) as u32 + 1
    }
}

fn push_from(stream: &mut StreamWriter, data: &[f32], frames: u32) {
    let start = stream.frame_position();
    let offset = start as usize * CHANNELS;
    assert!(offset + frames as usize * CHANNELS <= data.len());
    // SAFETY: 上面检查了切片范围。
    unsafe {
        stream.push(
            Samples::Interleaved(data.as_ptr().add(offset)),
            info(start, frames),
        )
    }
    .unwrap();
}

#[derive(Debug, Default)]
struct Tally {
    blocks: u64,
    frames: u64,
    lost: u64,
    overruns: u64,
}

fn consume(mut sub: StreamReader, mut expected: u64, mut pause: impl FnMut(u64)) -> Tally {
    let mut out = vec![0.0; sub.max_block_samples()];
    let mut tally = Tally::default();
    loop {
        match sub.read(&mut out) {
            Read::Block(header) => {
                assert_eq!(header.frame_position, expected, "{tally:?}");
                check_block(&header, &out, CHANNELS);
                expected += u64::from(header.frames);
                tally.blocks += 1;
                tally.frames += u64::from(header.frames);
                pause(tally.blocks);
            }
            Read::Overrun { lost_frames } => {
                assert!(lost_frames > 0);
                expected += lost_frames;
                tally.lost += lost_frames;
                tally.overruns += 1;
            }
            Read::Pending => hint::spin_loop(),
            Read::Ended => break,
            other => panic!("{other:?}"),
        }
    }
    tally
}

fn attach(reader: &HubReader) -> StreamReader {
    let info = reader.streams().next().unwrap();
    reader.attach(&info, Start::Latest).unwrap()
}

#[test]
fn concurrent_readers_get_exact_data_and_gaps() {
    const FRAMES: u64 = 1 << 20;
    let (_, hub, reader) = hub();
    let data = pattern(0, FRAMES as u32, CHANNELS);
    let mut stream = hub
        .open_stream(format(RATE, CHANNELS), Qpc::default(), |_, _| true)
        .unwrap();
    let reader = Arc::new(reader);
    let start = Arc::new(Barrier::new(4));
    // 写者推入每块前公布其末尾：读到的最近块不会超出，且随时间不倒退。
    let written = Arc::new(AtomicU64::new(0));
    let slot = stream.key().slot;

    let fast = thread::spawn({
        let (sub, start) = (attach(&reader), start.clone());
        move || {
            start.wait();
            consume(sub, 0, |_| {})
        }
    });
    let slow = thread::spawn({
        let (sub, start) = (attach(&reader), start.clone());
        move || {
            start.wait();
            consume(sub, 0, |blocks| {
                if blocks % 4 == 0 {
                    thread::sleep(Duration::from_millis(2));
                }
            })
        }
    });

    let poller = thread::spawn({
        let (reader, start, written) = (reader.clone(), start.clone(), written.clone());
        move || {
            start.wait();
            let mut previous = None;
            loop {
                let Some(info) = reader.stream(slot) else {
                    continue;
                };
                let limit = written.load(Ordering::SeqCst);
                if let Some(qpc) = info.last_block {
                    assert!(qpc.ticks() < limit, "{qpc:?} 超出已推入的 {limit}");
                    assert!(previous <= Some(qpc), "{previous:?} -> {qpc:?}");
                    previous = Some(qpc);
                }
                if info.ended {
                    return;
                }
            }
        }
    });

    start.wait();
    let began = Instant::now();
    let mut sizes = Sizes(0x9e37_79b9_7f4a_7c15);
    while stream.frame_position() < FRAMES {
        let frames = sizes
            .next(512)
            .min((FRAMES - stream.frame_position()) as u32);
        written.store(
            stream.frame_position() + u64::from(frames),
            Ordering::SeqCst,
        );
        push_from(&mut stream, &data, frames);
        let due = Duration::from_secs_f64(stream.frame_position() as f64 / f64::from(RATE) / 50.0);
        while began.elapsed() < due {
            hint::spin_loop();
        }
    }
    drop(stream);

    let fast = fast.join().unwrap();
    let slow = slow.join().unwrap();
    poller.join().unwrap();
    assert_eq!(fast.frames + fast.lost, FRAMES);
    assert_eq!(slow.frames + slow.lost, FRAMES);
    assert!(slow.overruns > 0);
}

#[test]
fn reader_keeping_up_loses_nothing() {
    let (_, hub, reader) = hub();
    let data = pattern(0, 1 << 20, CHANNELS);
    let mut stream = hub
        .open_stream(format(RATE, CHANNELS), Qpc::default(), |_, _| true)
        .unwrap();
    let ring = reader.stream(0).unwrap().ring_frames;
    let mut sub = attach(&reader);
    let mut out = vec![0.0; sub.max_block_samples()];
    let mut sizes = Sizes(42);
    let (mut unread_frames, mut unread_blocks, mut expected) = (0, 0, 0);
    loop {
        let frames = sizes.next(256);
        if stream.frame_position() + u64::from(frames) > 1 << 20 {
            break;
        }
        if unread_frames + frames > ring || unread_blocks == BLOCKS_PER_STREAM {
            loop {
                match sub.read(&mut out) {
                    Read::Block(header) => {
                        assert_eq!(header.frame_position, expected);
                        check_block(&header, &out, CHANNELS);
                        expected += u64::from(header.frames);
                    }
                    Read::Pending => break,
                    other => panic!("{other:?}"),
                }
            }
            (unread_frames, unread_blocks) = (0, 0);
        }
        push_from(&mut stream, &data, frames);
        unread_frames += frames;
        unread_blocks += 1;
    }
    drop(stream);
    assert_eq!(consume(sub, expected, |_| {}).lost, 0);
}

#[test]
fn writer_cost_does_not_depend_on_readers() {
    const BLOCKS: usize = 2000;
    const FRAMES: u32 = 480;

    fn median_push(readers: usize) -> Duration {
        let (_, hub, reader) = hub();
        let data = pattern(0, FRAMES * BLOCKS as u32, CHANNELS);
        let mut stream = hub
            .open_stream(format(RATE, CHANNELS), Qpc::default(), |_, _| true)
            .unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let handles: Vec<_> = (0..readers)
            .map(|_| {
                let (mut sub, stop) = (attach(&reader), stop.clone());
                thread::spawn(move || {
                    let mut out = vec![0.0; sub.max_block_samples()];
                    while !stop.load(Ordering::Relaxed) {
                        hint::black_box(sub.read(&mut out));
                    }
                })
            })
            .collect();
        let mut times: Vec<_> = (0..BLOCKS)
            .map(|_| {
                let begin = Instant::now();
                push_from(&mut stream, &data, FRAMES);
                begin.elapsed()
            })
            .collect();
        stop.store(true, Ordering::Relaxed);
        for handle in handles {
            handle.join().unwrap();
        }
        times.sort_unstable();
        times[BLOCKS / 2]
    }

    let alone = median_push(0);
    let busy = median_push(3);
    assert!(
        busy < alone * 8 + Duration::from_micros(20),
        "alone {alone:?}, busy {busy:?}"
    );
}
