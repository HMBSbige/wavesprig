#![cfg(test)]
#![cfg(loom)]

mod common;

use std::sync::Arc;

use common::*;
use loom::{model::Builder, thread};
use wavesprig_core::{ProcessIdentity, Qpc};
use wavesprig_transport::{HeapMemory, HubWriter, Read, Start, ring_frames};

fn model(f: impl Fn() + Sync + Send + 'static) {
    let mut builder = Builder::new();
    builder.preemption_bound.get_or_insert(3);
    builder.check(f);
}

#[test]
fn lapped_reader_sees_whole_blocks_or_exact_gaps() {
    const BLOCKS: u32 = 3;
    const FRAMES: u32 = 2;
    model(|| {
        let (_, hub, reader) = hub();
        // 单声道 8 Hz：采样环 4 帧，正好两块。
        let mut stream = hub
            .open_stream(format(8, 1), Qpc::default(), |_, _| true)
            .unwrap();
        let info = reader.streams().next().unwrap();
        let mut sub = reader.attach(&info, Start::Latest).unwrap();

        let writer = thread::spawn(move || {
            for _ in 0..BLOCKS {
                push(&mut stream, FRAMES).unwrap();
            }
        });

        let mut out = [0.0; 4];
        let mut expected = 0;
        let mut ended = false;
        let mut step = |sub: &mut wavesprig_transport::StreamReader| match sub.read(&mut out) {
            Read::Block(header) => {
                assert_eq!(header.frame_position, expected);
                check_block(&header, &out, 1);
                expected += u64::from(header.frames);
            }
            Read::Overrun { lost_frames } => {
                assert!(lost_frames > 0);
                expected += lost_frames;
            }
            Read::Pending => {}
            Read::Ended => ended = true,
            other => panic!("{other:?}"),
        };
        for _ in 0..2 {
            step(&mut sub);
        }
        writer.join().unwrap();
        for _ in 0..BLOCKS * 2 {
            step(&mut sub);
        }
        assert!(ended);
        assert_eq!(expected, u64::from(BLOCKS * FRAMES));
    });
}

#[test]
fn concurrent_claims_take_distinct_slots() {
    model(|| {
        let memory = Arc::new(HeapMemory::new());
        let first = HubWriter::new(memory.clone(), HOST, frequency()).unwrap();
        let second = HubWriter::new(
            memory,
            ProcessIdentity {
                pid: 200,
                created: 9,
            },
            frequency(),
        )
        .unwrap();
        let other =
            thread::spawn(move || second.open_stream(format(8, 1), Qpc::default(), |_, _| true));
        let mine = first.open_stream(format(8, 1), Qpc::default(), |_, _| true);
        let theirs = other.join().unwrap();
        assert_ne!(mine.unwrap().key().slot, theirs.unwrap().key().slot);
    });
}

#[test]
fn attach_racing_with_reuse_sees_one_generation() {
    model(|| {
        let (_, hub, reader) = hub();
        let first = hub
            .open_stream(format(8, 1), Qpc::from_ticks(1), |_, _| true)
            .unwrap();
        // 占住另一个槽，复用只能落在槽 0。
        let _other = hub
            .open_stream(format(8, 1), Qpc::from_ticks(1), |_, _| true)
            .unwrap();
        let writer = thread::spawn(move || {
            first.end(Qpc::from_ticks(2));
            hub.open_stream(format(8, 2), Qpc::from_ticks(3), |_, _| true)
                .unwrap()
                .key()
        });
        let attached = reader
            .stream(0)
            .and_then(|info| reader.attach(&info, Start::Latest));
        let second = writer.join().unwrap();
        assert_eq!((second.slot, second.generation), (0, 2));
        if let Some(sub) = attached {
            let (channels, opened) = if sub.key().generation == 1 {
                (1, 1)
            } else {
                (2, 3)
            };
            assert_eq!(sub.key().opened, Qpc::from_ticks(opened));
            assert_eq!(sub.format(), format(8, channels));
            assert_eq!(sub.ring_frames(), ring_frames(8, channels));
        }
    });
}
