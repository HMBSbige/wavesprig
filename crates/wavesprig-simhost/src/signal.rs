use crate::format::SampleFormat;

/// 正规 float32：指数编码流号低 7 位，符号和尾数编码帧号低 20 位及声道号低 4 位。
pub const fn marker_bits(stream: u32, frame: u64, channel: u32) -> u32 {
    let frame = frame as u32 & 0xf_ffff;
    (frame >> 19) << 31 | (64 + (stream & 0x7f)) << 23 | (frame & 0x7_ffff) << 4 | (channel & 0xf)
}

/// [`marker_bits`] 的反解：（流号，帧号低 20 位，声道号低 4 位）。不是标记时为 `None`。
pub const fn decode_marker(bits: u32) -> Option<(u32, u32, u32)> {
    let exponent = (bits >> 23) & 0xff;
    if !matches!(exponent, 64..192) {
        return None;
    }
    let frame = (bits >> 31) << 19 | (bits >> 4) & 0x7_ffff;
    Some((exponent - 64, frame, bits & 0xf))
}

pub fn fill_markers(out: &mut [u8], format: SampleFormat, stream: u32, start: u64) {
    let width = format.encoding.container_bytes() as usize;
    for (f, frame) in out.chunks_exact_mut(format.frame_bytes()).enumerate() {
        for (c, sample) in frame.chunks_exact_mut(width).enumerate() {
            let bits = marker_bits(stream, start + f as u64, c as u32);
            #[expect(
                clippy::indexing_slicing,
                reason = "Encoding 的容器宽度仅为 2、3 或 4 字节"
            )]
            sample.copy_from_slice(&bits.to_le_bytes()[..width]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markers_are_finite_and_decodable() {
        for stream in [0, 1, 63, 64, 127] {
            for frame in [0, 1, 0x7_ffff, 0x8_0000, 0xf_ffff, 0x10_0000 + 5] {
                for channel in [0, 7, 15] {
                    let bits = marker_bits(stream, frame, channel);
                    assert!(f32::from_bits(bits).is_normal());
                    assert_eq!(
                        decode_marker(bits),
                        Some((stream, frame as u32 & 0xf_ffff, channel))
                    );
                }
            }
        }
        assert_eq!(decode_marker(0), None);
    }
}
