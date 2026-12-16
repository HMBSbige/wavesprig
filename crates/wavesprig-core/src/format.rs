use std::fmt;

use crate::{ChannelMask, MAX_CHANNELS};

/// 交错 float32。按 WAVEFORMATEXTENSIBLE 取最低的 channels 个位置，
/// 位置不足时缩混忽略尾部声道；空掩码使用默认布局。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct StreamFormat {
    sample_rate: u32,
    channels: u8,
    mask: ChannelMask,
}

impl StreamFormat {
    pub fn new(sample_rate: u32, channels: usize, mask: ChannelMask) -> Result<Self, FormatError> {
        if sample_rate == 0 {
            return Err(FormatError::ZeroSampleRate);
        }
        if !(1..=MAX_CHANNELS).contains(&channels) {
            return Err(FormatError::Channels(channels));
        }
        let mask = if mask == ChannelMask::EMPTY {
            ChannelMask::default_for(channels)
        } else {
            mask.lowest(channels)
        };
        Ok(Self {
            sample_rate,
            channels: channels as u8,
            mask,
        })
    }

    pub const fn sample_rate(self) -> u32 {
        self.sample_rate
    }

    pub const fn channels(self) -> usize {
        self.channels as usize
    }

    pub const fn mask(self) -> ChannelMask {
        self.mask
    }
}

/// [`StreamFormat::new`] 拒绝的参数。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormatError {
    ZeroSampleRate,
    Channels(usize),
}

impl fmt::Display for FormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroSampleRate => f.write_str("sample rate is zero"),
            Self::Channels(n) => write!(f, "channel count {n} is outside 1..={MAX_CHANNELS}"),
        }
    }
}

impl std::error::Error for FormatError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_channel_positions() {
        for (channels, bits, expected) in [
            (6, 0x60f, ChannelMask::SURROUND_5_1_SIDE),
            (6, 0, ChannelMask::SURROUND_5_1),
            (8, 0, ChannelMask::SURROUND_7_1),
            (1, 0x8000_0000, ChannelMask::MONO),
            (2, 0x60f, ChannelMask::STEREO),
            (4, 0x3, ChannelMask::STEREO),
        ] {
            let format =
                StreamFormat::new(48_000, channels, ChannelMask::from_bits_truncate(bits)).unwrap();
            assert_eq!(format.channels(), channels);
            assert_eq!(format.mask(), expected);
        }
    }

    #[test]
    fn rejects_invalid_parameters() {
        let stereo = ChannelMask::STEREO;
        assert_eq!(
            StreamFormat::new(0, 2, stereo),
            Err(FormatError::ZeroSampleRate)
        );
        assert_eq!(
            StreamFormat::new(1, 0, stereo),
            Err(FormatError::Channels(0))
        );
        assert_eq!(
            StreamFormat::new(1, MAX_CHANNELS + 1, stereo),
            Err(FormatError::Channels(MAX_CHANNELS + 1))
        );
    }
}
