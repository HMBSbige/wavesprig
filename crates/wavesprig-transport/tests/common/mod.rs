#![allow(dead_code, reason = "各测试文件只用到其中一部分")]

use std::sync::Arc;

use wavesprig_core::{ChannelMask, ProcessIdentity, Qpc, QpcFrequency, StreamFormat};
use wavesprig_transport::{
    BlockHeader, BlockInfo, HeapMemory, HubReader, HubWriter, PushError, Samples, StreamWriter,
};

pub(crate) const HOST: ProcessIdentity = ProcessIdentity {
    pid: 100,
    created: 7,
};

pub(crate) const TICKS_PER_SECOND: u64 = 1_000_000;

pub(crate) fn frequency() -> QpcFrequency {
    QpcFrequency::new(TICKS_PER_SECOND).unwrap()
}

pub(crate) fn seconds(s: f64) -> Qpc {
    Qpc::from_ticks((s * TICKS_PER_SECOND as f64) as u64)
}

pub(crate) fn hub() -> (Arc<HeapMemory>, HubWriter, HubReader) {
    let memory = Arc::new(HeapMemory::new());
    let writer = HubWriter::new(memory.clone(), HOST, frequency()).unwrap();
    let reader = HubReader::new(memory.clone()).unwrap();
    (memory, writer, reader)
}

pub(crate) fn format(sample_rate: u32, channels: usize) -> StreamFormat {
    StreamFormat::new(sample_rate, channels, ChannelMask::EMPTY).unwrap()
}

pub(crate) fn open(hub: &HubWriter, format: StreamFormat, at: Qpc) -> StreamWriter {
    hub.open_stream(format, at, |_, _| true).unwrap()
}

/// 唯一标识（帧，声道）的有限 float 位模式。
pub(crate) fn sample_bits(frame: u64, channel: usize) -> u32 {
    (frame as u32).wrapping_mul(16).wrapping_add(channel as u32) & 0x3fff_ffff
}

pub(crate) fn pattern(start: u64, frames: u32, channels: usize) -> Vec<f32> {
    (0..u64::from(frames))
        .flat_map(|f| (0..channels).map(move |c| f32::from_bits(sample_bits(start + f, c))))
        .collect()
}

/// 推入以帧位置编码的块；QPC 同样取帧位置，便于发现描述撕裂。
pub(crate) fn push(stream: &mut StreamWriter, frames: u32) -> Result<(), PushError> {
    let start = stream.frame_position();
    let data = pattern(start, frames, stream.format().channels());
    // SAFETY: `data` 恰有 frames * channels 个采样。
    unsafe { stream.push(Samples::Interleaved(data.as_ptr()), info(start, frames)) }
}

pub(crate) fn push_silent(stream: &mut StreamWriter, frames: u32) {
    let start = stream.frame_position();
    // SAFETY: 静音块不读取指针。
    unsafe { stream.push(Samples::Silent, info(start, frames)) }.unwrap();
}

pub(crate) fn info(start: u64, frames: u32) -> BlockInfo {
    BlockInfo {
        frames,
        qpc: Qpc::from_ticks(start),
        engine_time: None,
        discontinuity: false,
    }
}

pub(crate) fn check_block(header: &BlockHeader, out: &[f32], channels: usize) {
    assert_eq!(
        header.qpc,
        Qpc::from_ticks(header.frame_position),
        "描述撕裂"
    );
    let samples = &out[..header.frames as usize * channels];
    for (i, s) in samples.iter().enumerate() {
        let expected = if header.silent {
            0
        } else {
            sample_bits(header.frame_position + (i / channels) as u64, i % channels)
        };
        assert_eq!(s.to_bits(), expected, "块 {header:?} 第 {i} 个采样");
    }
}
