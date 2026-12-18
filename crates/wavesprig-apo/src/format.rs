use std::num::NonZeroUsize;

use wavesprig_core::{ChannelMask, StreamFormat};
use windows::{
    Win32::{
        Foundation::{E_POINTER, S_FALSE, S_OK},
        Media::Audio::Apo::{
            APO_CONNECTION_DESCRIPTOR, APOERR_FORMAT_NOT_SUPPORTED, IAudioMediaType,
            UNCOMPRESSEDAUDIOFORMAT,
        },
    },
    core::{GUID, HRESULT},
};

/// `KSDATAFORMAT_SUBTYPE_IEEE_FLOAT`。
const SUBTYPE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

fn uncompressed(media: &IAudioMediaType) -> Option<UNCOMPRESSEDAUDIOFORMAT> {
    // SAFETY: 接口有效；输出缓冲有效。
    if unsafe { media.IsCompressedFormat() }.ok()?.as_bool() {
        return None;
    }
    let mut format = UNCOMPRESSEDAUDIOFORMAT::default();
    // SAFETY: 媒体类型有效，输出缓冲区与结构同长。
    unsafe { media.GetUncompressedAudioFormat(&raw mut format) }.ok()?;
    Some(format)
}

/// 直通要求相同的未压缩格式；不匹配时以 S_FALSE 建议对侧格式。
pub(crate) fn negotiate(
    opposite: Option<&IAudioMediaType>,
    requested: Option<&IAudioMediaType>,
) -> (HRESULT, Option<IAudioMediaType>) {
    let wanted = requested.and_then(uncompressed);
    let other = opposite.map(|o| (o, uncompressed(o)));
    match (requested, wanted, other) {
        (Some(r), Some(_), None) => (S_OK, Some(r.clone())),
        (Some(r), Some(w), Some((_, Some(o)))) if same(&w, &o) => (S_OK, Some(r.clone())),
        (_, _, Some((o, Some(_)))) => (S_FALSE, Some(o.clone())),
        (None, _, None) => (E_POINTER, None),
        _ => (APOERR_FORMAT_NOT_SUPPORTED, None),
    }
}

fn same(a: &UNCOMPRESSEDAUDIOFORMAT, b: &UNCOMPRESSEDAUDIOFORMAT) -> bool {
    a.guidFormatType == b.guidFormatType
        && a.dwSamplesPerFrame == b.dwSamplesPerFrame
        && a.dwBytesPerSampleContainer == b.dwBytesPerSampleContainer
        && a.dwValidBitsPerSample == b.dwValidBitsPerSample
        && a.fFramesPerSecond.to_bits() == b.fFramesPerSecond.to_bits()
        && a.dwChannelMask == b.dwChannelMask
}

fn frame_bytes(format: &UNCOMPRESSEDAUDIOFORMAT) -> Option<NonZeroUsize> {
    let bytes = (format.dwSamplesPerFrame as usize)
        .checked_mul(format.dwBytesPerSampleContainer as usize)?;
    NonZeroUsize::new(bytes)
}

pub(crate) fn tap_format(format: &UNCOMPRESSEDAUDIOFORMAT) -> Option<StreamFormat> {
    let rate = format.fFramesPerSecond;
    let float32 = format.guidFormatType == SUBTYPE_FLOAT
        && format.dwBytesPerSampleContainer == 4
        && format.dwValidBitsPerSample == 32;
    // u32::MAX 转为 f32 会向上舍入到 2^32。
    if !float32 || rate.fract() != 0.0 || f64::from(rate) > f64::from(u32::MAX) {
        return None;
    }
    StreamFormat::new(
        rate as u32,
        format.dwSamplesPerFrame as usize,
        ChannelMask::from_bits_truncate(format.dwChannelMask),
    )
    .ok()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Transfer {
    Bytes(NonZeroUsize),
    /// 无法安全复制：原地保留，否则静音。
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Layout {
    pub transfer: Transfer,
    pub max_frames: u32,
}

pub(crate) struct Connection {
    pub max_frames: u32,
    pub format: Option<UNCOMPRESSEDAUDIOFORMAT>,
}

impl Connection {
    /// # Safety
    /// `descriptor` 为空或指向有效的连接描述。
    pub(crate) unsafe fn read(descriptor: *const APO_CONNECTION_DESCRIPTOR) -> Option<Self> {
        // SAFETY: 由调用方保证。
        let descriptor = unsafe { descriptor.as_ref() }?;
        Some(Self {
            max_frames: descriptor.u32MaxFrameCount,
            format: descriptor.pFormat.as_ref().and_then(uncompressed),
        })
    }
}

impl Layout {
    pub(crate) fn new(input: &Connection, output: &Connection) -> Self {
        let max_frames = input.max_frames.min(output.max_frames);
        let frame = |c: &Connection| c.format.as_ref().and_then(frame_bytes);
        let transfer = match (frame(input), frame(output)) {
            // 最大字节数也须可表示，之后按帧数计算长度不会溢出。
            (Some(i), Some(o))
                if i == o
                    && i.get()
                        .checked_mul(max_frames as usize)
                        .is_some_and(|n| isize::try_from(n).is_ok()) =>
            {
                Transfer::Bytes(i)
            }
            _ => Transfer::Unknown,
        };
        Self {
            transfer,
            max_frames,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn format(
        subtype: GUID,
        channels: u32,
        container: u32,
        bits: u32,
        rate: f32,
    ) -> UNCOMPRESSEDAUDIOFORMAT {
        UNCOMPRESSEDAUDIOFORMAT {
            guidFormatType: subtype,
            dwSamplesPerFrame: channels,
            dwBytesPerSampleContainer: container,
            dwValidBitsPerSample: bits,
            fFramesPerSecond: rate,
            dwChannelMask: 0,
        }
    }

    const PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);

    #[test]
    fn taps_only_float32_up_to_max_channels() {
        let f = tap_format(&format(SUBTYPE_FLOAT, 8, 4, 32, 48_000.0)).unwrap();
        assert_eq!((f.sample_rate(), f.channels()), (48_000, 8));
        assert_eq!(f.mask(), ChannelMask::SURROUND_7_1);
        for rejected in [
            format(SUBTYPE_FLOAT, 17, 4, 32, 48_000.0),
            format(SUBTYPE_FLOAT, 0, 4, 32, 48_000.0),
            format(PCM, 2, 4, 32, 48_000.0),
            format(PCM, 2, 2, 16, 48_000.0),
            format(SUBTYPE_FLOAT, 2, 8, 64, 48_000.0),
            format(SUBTYPE_FLOAT, 2, 4, 32, 44_099.5),
            format(SUBTYPE_FLOAT, 2, 4, 32, f32::NAN),
            format(SUBTYPE_FLOAT, 2, 4, 32, 4_294_967_296.0),
            format(SUBTYPE_FLOAT, 2, 4, 32, 0.0),
        ] {
            assert_eq!(tap_format(&rejected), None, "{rejected:?}");
        }
    }

    #[test]
    fn layout_requires_equal_frame_sizes() {
        let connection = |format, max_frames| Connection { max_frames, format };
        let s24 = Some(format(PCM, 6, 3, 24, 48_000.0));
        let f32x2 = Some(format(SUBTYPE_FLOAT, 2, 4, 32, 48_000.0));
        let layout = Layout::new(&connection(s24, 480), &connection(s24, 960));
        assert_eq!(
            layout.transfer,
            Transfer::Bytes(NonZeroUsize::new(18).unwrap())
        );
        assert_eq!(layout.max_frames, 480);
        assert_eq!(
            Layout::new(&connection(s24, 480), &connection(f32x2, 480)).transfer,
            Transfer::Unknown
        );
        assert_eq!(
            Layout::new(&connection(None, 480), &connection(f32x2, 480)).transfer,
            Transfer::Unknown
        );
        let huge = Some(format(PCM, u32::MAX, u32::MAX, 32, 48_000.0));
        assert_eq!(
            Layout::new(&connection(huge, u32::MAX), &connection(huge, u32::MAX)).transfer,
            Transfer::Unknown
        );
    }
}
