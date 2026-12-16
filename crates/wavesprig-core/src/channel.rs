use std::{fmt, ops};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OutputLayout {
    #[default]
    #[serde(rename = "stereo")]
    Stereo,
    #[serde(rename = "5.1")]
    Surround51,
    #[serde(rename = "7.1")]
    Surround71,
}

impl OutputLayout {
    pub const fn mask(self) -> ChannelMask {
        match self {
            Self::Stereo => ChannelMask::STEREO,
            Self::Surround51 => ChannelMask::SURROUND_5_1_SIDE,
            Self::Surround71 => ChannelMask::SURROUND_7_1,
        }
    }

    pub const fn channels(self) -> usize {
        self.mask().count()
    }
}

/// WAVEFORMATEXTENSIBLE 的 18 个扬声器位，交错顺序从低位到高位。
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct ChannelMask(u32);

impl ChannelMask {
    pub const EMPTY: Self = Self(0);

    pub const FRONT_LEFT: Self = Self(0x1);
    pub const FRONT_RIGHT: Self = Self(0x2);
    pub const FRONT_CENTER: Self = Self(0x4);
    pub const LOW_FREQUENCY: Self = Self(0x8);
    pub const BACK_LEFT: Self = Self(0x10);
    pub const BACK_RIGHT: Self = Self(0x20);
    pub const FRONT_LEFT_OF_CENTER: Self = Self(0x40);
    pub const FRONT_RIGHT_OF_CENTER: Self = Self(0x80);
    pub const BACK_CENTER: Self = Self(0x100);
    pub const SIDE_LEFT: Self = Self(0x200);
    pub const SIDE_RIGHT: Self = Self(0x400);
    pub const TOP_CENTER: Self = Self(0x800);
    pub const TOP_FRONT_LEFT: Self = Self(0x1000);
    pub const TOP_FRONT_CENTER: Self = Self(0x2000);
    pub const TOP_FRONT_RIGHT: Self = Self(0x4000);
    pub const TOP_BACK_LEFT: Self = Self(0x8000);
    pub const TOP_BACK_CENTER: Self = Self(0x10000);
    pub const TOP_BACK_RIGHT: Self = Self(0x20000);

    const ALL: Self = Self(0x3_ffff);

    pub const MONO: Self = Self::FRONT_CENTER;
    pub const STEREO: Self = Self(0x3);
    /// 5.1（后置环绕，`KSAUDIO_SPEAKER_5POINT1`）。
    pub const SURROUND_5_1: Self = Self(0x3f);
    /// 5.1（侧置环绕，`KSAUDIO_SPEAKER_5POINT1_SURROUND`）。
    pub const SURROUND_5_1_SIDE: Self = Self(0x60f);
    pub const SURROUND_7_1: Self = Self(0x63f);

    pub const fn from_bits_truncate(bits: u32) -> Self {
        Self(bits & Self::ALL.0)
    }

    pub const fn bits(self) -> u32 {
        self.0
    }

    pub const fn count(self) -> usize {
        self.0.count_ones() as usize
    }

    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// 未指定布局且超过 8 声道时，从最低位依次分配。
    pub const fn default_for(channels: usize) -> Self {
        match channels {
            0 => Self::EMPTY,
            1 => Self::MONO,
            2 => Self::STEREO,
            3 => Self(0x7),
            4 => Self(0x33),
            5 => Self(0x37),
            6 => Self::SURROUND_5_1,
            7 => Self(0x13f),
            8 => Self::SURROUND_7_1,
            n => Self::ALL.lowest(n),
        }
    }

    pub(crate) const fn lowest(self, n: usize) -> Self {
        let mut rest = self.0;
        let mut kept = 0;
        let mut i = 0;
        while i < n && rest != 0 {
            let low = rest.isolate_lowest_one();
            kept |= low;
            rest ^= low;
            i += 1;
        }
        Self(kept)
    }

    pub const fn index_of(self, channel: Self) -> Option<usize> {
        if channel.0.is_power_of_two() && self.contains(channel) {
            Some((self.0 & (channel.0 - 1)).count_ones() as usize)
        } else {
            None
        }
    }

    pub fn iter(self) -> impl Iterator<Item = Self> {
        let mut bits = self.0;
        std::iter::from_fn(move || {
            let low = bits.isolate_lowest_one();
            bits ^= low;
            (low != 0).then_some(Self(low))
        })
    }
}

impl fmt::Debug for ChannelMask {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ChannelMask({:#x})", self.0)
    }
}

impl ops::BitOr for ChannelMask {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iterates_in_bit_order() {
        let mask = ChannelMask::SURROUND_7_1;
        let order: Vec<_> = mask.iter().collect();
        assert_eq!(
            order,
            [
                ChannelMask::FRONT_LEFT,
                ChannelMask::FRONT_RIGHT,
                ChannelMask::FRONT_CENTER,
                ChannelMask::LOW_FREQUENCY,
                ChannelMask::BACK_LEFT,
                ChannelMask::BACK_RIGHT,
                ChannelMask::SIDE_LEFT,
                ChannelMask::SIDE_RIGHT,
            ]
        );
        assert_eq!(mask.index_of(ChannelMask::SIDE_LEFT), Some(6));
        assert_eq!(mask.index_of(ChannelMask::TOP_CENTER), None);
        assert_eq!(mask.index_of(ChannelMask::STEREO), None);
    }

    #[test]
    fn truncates_undefined_bits() {
        assert_eq!(
            ChannelMask::from_bits_truncate(0x8000_0003),
            ChannelMask::STEREO
        );
        assert_eq!(ChannelMask::from_bits_truncate(u32::MAX), ChannelMask::ALL);
    }

    #[test]
    fn default_layouts_match_channel_count() {
        for n in 0..=18 {
            assert_eq!(ChannelMask::default_for(n).count(), n, "{n}");
        }
        assert_eq!(ChannelMask::default_for(19), ChannelMask::ALL);
        assert_eq!(ChannelMask::default_for(10).bits(), 0x3ff);
    }
}
