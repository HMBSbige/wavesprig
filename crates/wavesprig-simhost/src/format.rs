use std::fmt;

use windows::{
    Win32::Media::{
        Audio::Apo::{IAudioMediaType, UNCOMPRESSEDAUDIOFORMAT},
        KernelStreaming::KSDATAFORMAT_SUBTYPE_PCM,
        Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
    },
    core::GUID,
};

use crate::com::MediaType;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    F32,
    S16,
    S24,
    S24In32,
    S32,
}

impl Encoding {
    pub const fn container_bytes(self) -> u32 {
        match self {
            Self::S16 => 2,
            Self::S24 => 3,
            Self::F32 | Self::S24In32 | Self::S32 => 4,
        }
    }

    const fn valid_bits(self) -> u32 {
        match self {
            Self::S16 => 16,
            Self::S24 | Self::S24In32 => 24,
            Self::F32 | Self::S32 => 32,
        }
    }

    const fn subtype(self) -> GUID {
        match self {
            Self::F32 => KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
            _ => KSDATAFORMAT_SUBTYPE_PCM,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SampleFormat {
    pub encoding: Encoding,
    pub channels: u32,
    pub sample_rate: u32,
    pub channel_mask: u32,
}

impl SampleFormat {
    pub const fn float(channels: u32, sample_rate: u32, channel_mask: u32) -> Self {
        Self {
            encoding: Encoding::F32,
            channels,
            sample_rate,
            channel_mask,
        }
    }

    pub const fn frame_bytes(&self) -> usize {
        (self.channels * self.encoding.container_bytes()) as usize
    }

    pub fn uncompressed(&self) -> UNCOMPRESSEDAUDIOFORMAT {
        UNCOMPRESSEDAUDIOFORMAT {
            guidFormatType: self.encoding.subtype(),
            dwSamplesPerFrame: self.channels,
            dwBytesPerSampleContainer: self.encoding.container_bytes(),
            dwValidBitsPerSample: self.encoding.valid_bits(),
            fFramesPerSecond: self.sample_rate as f32,
            dwChannelMask: self.channel_mask,
        }
    }

    pub fn media_type(&self) -> IAudioMediaType {
        MediaType::uncompressed(self.uncompressed())
    }
}

impl fmt::Display for SampleFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} {} ch {} Hz mask {:#x}",
            self.encoding, self.channels, self.sample_rate, self.channel_mask
        )
    }
}
