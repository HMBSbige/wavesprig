//! WAVE_FORMAT_EXTENSIBLE 浮点 WAV。尺寸溢出时按 EBU Tech 3306 将预留的 JUNK 块回填为 RF64 的 ds64。

use std::io::{self, Seek, SeekFrom, Write};

use wavesprig_core::StreamFormat;

/// `KSDATAFORMAT_SUBTYPE_IEEE_FLOAT`。
const IEEE_FLOAT: [u8; 16] = [
    0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71,
];
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xfffe;
/// `ds64` 的负载：RIFF 尺寸、data 尺寸、采样帧数各 8 字节，表长 4 字节。
const DS64_LEN: u32 = 28;
const FMT_LEN: u32 = 40;
const FACT_LEN: u32 = 4;
const JUNK_AT: u64 = 12;
const FACT_AT: u64 = JUNK_AT + 8 + DS64_LEN as u64 + 8 + FMT_LEN as u64;
const DATA_AT: u64 = FACT_AT + 8 + FACT_LEN as u64;
pub const WAV_HEADER_LEN: u64 = DATA_AT + 8;

/// 写出到 `W`。调用 [`WavWriter::finish`] 收尾；未收尾即丢弃时尽力收尾并忽略错误。
pub struct WavWriter<W: Write + Seek> {
    inner: Option<W>,
    block_align: u16,
    data_bytes: u64,
}

impl<W: Write + Seek> WavWriter<W> {
    /// 从当前位置开始写文件头，`inner` 应为空文件。
    pub fn new(mut inner: W, format: StreamFormat) -> io::Result<Self> {
        let channels = format.channels();
        let block_align = (channels * 4) as u16;
        let rate = format.sample_rate();
        let byte_rate = rate
            .checked_mul(u32::from(block_align))
            .ok_or(io::ErrorKind::InvalidInput)?;
        let mut header = Vec::with_capacity(WAV_HEADER_LEN as usize);
        header.extend_from_slice(b"RIFF\0\0\0\0WAVE");
        header.extend_from_slice(b"JUNK");
        header.extend_from_slice(&DS64_LEN.to_le_bytes());
        header.extend_from_slice(&[0; DS64_LEN as usize]);
        header.extend_from_slice(b"fmt ");
        header.extend_from_slice(&FMT_LEN.to_le_bytes());
        header.extend_from_slice(&WAVE_FORMAT_EXTENSIBLE.to_le_bytes());
        header.extend_from_slice(&(channels as u16).to_le_bytes());
        header.extend_from_slice(&rate.to_le_bytes());
        header.extend_from_slice(&byte_rate.to_le_bytes());
        header.extend_from_slice(&block_align.to_le_bytes());
        header.extend_from_slice(&32_u16.to_le_bytes());
        header.extend_from_slice(&22_u16.to_le_bytes());
        header.extend_from_slice(&32_u16.to_le_bytes());
        header.extend_from_slice(&format.mask().bits().to_le_bytes());
        header.extend_from_slice(&IEEE_FLOAT);
        header.extend_from_slice(b"fact");
        header.extend_from_slice(&FACT_LEN.to_le_bytes());
        header.extend_from_slice(&[0; FACT_LEN as usize]);
        header.extend_from_slice(b"data\0\0\0\0");
        debug_assert_eq!(header.len() as u64, WAV_HEADER_LEN);
        inner.write_all(&header)?;
        Ok(Self {
            inner: Some(inner),
            block_align,
            data_bytes: 0,
        })
    }

    /// 帧交错采样，长度须为声道数的整数倍。
    pub fn write(&mut self, samples: &[f32]) -> io::Result<()> {
        let bytes = size_of_val(samples);
        if !bytes.is_multiple_of(usize::from(self.block_align)) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.append(bytes as u64, |inner| {
            let mut buf = [[0; 4]; 1024];
            for chunk in samples.chunks(buf.len()) {
                #[expect(clippy::indexing_slicing, reason = "按缓冲区长度分块，每个采样占一项")]
                let output = &mut buf[..chunk.len()];
                for (b, x) in output.iter_mut().zip(chunk) {
                    *b = x.to_le_bytes();
                }
                inner.write_all(output.as_flattened())?;
            }
            Ok(())
        })
    }

    /// 写 `frames` 帧静音，用于按时间补齐缺口。
    pub fn write_silence(&mut self, frames: u64) -> io::Result<()> {
        const ZEROS: [u8; 4096] = [0; 4096];
        let bytes = frames
            .checked_mul(u64::from(self.block_align))
            .ok_or(io::ErrorKind::InvalidInput)?;
        self.append(bytes, |inner| {
            let mut left = bytes;
            while left > 0 {
                let n = left.min(ZEROS.len() as u64) as usize;
                #[expect(clippy::indexing_slicing, reason = "n 不超过静音缓冲区长度")]
                inner.write_all(&ZEROS[..n])?;
                left -= n as u64;
            }
            Ok(())
        })
    }

    fn append(
        &mut self,
        bytes: u64,
        write: impl FnOnce(&mut W) -> io::Result<()>,
    ) -> io::Result<()> {
        let total = self
            .data_bytes
            .checked_add(bytes)
            .filter(|&n| n <= u64::MAX - WAV_HEADER_LEN)
            .ok_or(io::ErrorKind::InvalidInput)?;
        #[expect(clippy::expect_used, reason = "只有消耗 self 的 finish 才会取出写入器")]
        write(self.inner.as_mut().expect("writer already finished"))?;
        self.data_bytes = total;
        Ok(())
    }

    pub fn frames(&self) -> u64 {
        self.data_bytes / u64::from(self.block_align)
    }

    /// 回填尺寸并返回底层写入器。
    #[expect(clippy::expect_used, reason = "finish 消耗 self，写入器只能取出一次")]
    pub fn finish(mut self) -> io::Result<W> {
        self.finalize()?;
        Ok(self.inner.take().expect("writer already finished"))
    }

    fn finalize(&mut self) -> io::Result<()> {
        let riff = WAV_HEADER_LEN - 8 + self.data_bytes;
        let frames = self.frames();
        let Some(inner) = self.inner.as_mut() else {
            return Ok(());
        };
        let small = u32::try_from(riff).is_ok();
        let field = |v: u64| if small { v as u32 } else { u32::MAX };
        inner.rewind()?;
        inner.write_all(if small { b"RIFF" } else { b"RF64" })?;
        inner.write_all(&field(riff).to_le_bytes())?;
        if !small {
            inner.seek(SeekFrom::Start(JUNK_AT))?;
            inner.write_all(b"ds64")?;
            inner.write_all(&DS64_LEN.to_le_bytes())?;
            inner.write_all(&riff.to_le_bytes())?;
            inner.write_all(&self.data_bytes.to_le_bytes())?;
            inner.write_all(&frames.to_le_bytes())?;
            inner.write_all(&0_u32.to_le_bytes())?;
        }
        inner.seek(SeekFrom::Start(FACT_AT + 8))?;
        inner.write_all(&field(frames).to_le_bytes())?;
        inner.seek(SeekFrom::Start(DATA_AT + 4))?;
        inner.write_all(&field(self.data_bytes).to_le_bytes())?;
        inner.seek(SeekFrom::End(0))?;
        inner.flush()
    }
}

impl<W: Write + Seek> Drop for WavWriter<W> {
    fn drop(&mut self) {
        let _ = self.finalize();
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use wavesprig_core::ChannelMask;

    use super::*;

    fn u32_at(b: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
    }

    fn u64_at(b: &[u8], at: usize) -> u64 {
        u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
    }

    #[test]
    fn writes_extensible_float_riff() {
        let format = StreamFormat::new(48_000, 6, ChannelMask::SURROUND_5_1_SIDE).unwrap();
        let mut w = WavWriter::new(Cursor::new(Vec::new()), format).unwrap();
        let samples: Vec<f32> = (0..60).map(|i| i as f32 * 0.25 - 3.0).collect();
        w.write(&samples).unwrap();
        w.write_silence(2).unwrap();
        assert_eq!(w.frames(), 12);
        let b = w.finish().unwrap().into_inner();
        assert_eq!(&b[0..4], b"RIFF");
        assert_eq!(u32_at(&b, 4) as usize, b.len() - 8);
        assert_eq!(&b[8..12], b"WAVE");
        assert_eq!(&b[12..16], b"JUNK");
        let fmt = 12 + 8 + 28;
        assert_eq!(&b[fmt..fmt + 4], b"fmt ");
        assert_eq!(u32_at(&b, fmt + 4), 40);
        assert_eq!(u16::from_le_bytes([b[fmt + 8], b[fmt + 9]]), 0xfffe);
        assert_eq!(u16::from_le_bytes([b[fmt + 10], b[fmt + 11]]), 6);
        assert_eq!(u32_at(&b, fmt + 12), 48_000);
        assert_eq!(u32_at(&b, fmt + 16), 48_000 * 24);
        assert_eq!(u32_at(&b, fmt + 28), 0x60f);
        assert_eq!(&b[fmt + 32..fmt + 48], &IEEE_FLOAT);
        assert_eq!(&b[FACT_AT as usize..][..4], b"fact");
        assert_eq!(u32_at(&b, FACT_AT as usize + 8), 12);
        assert_eq!(&b[DATA_AT as usize..][..4], b"data");
        assert_eq!(u32_at(&b, DATA_AT as usize + 4), 12 * 6 * 4);
        let data = &b[WAV_HEADER_LEN as usize..];
        assert_eq!(data.len(), 12 * 6 * 4);
        for (i, x) in samples.iter().enumerate() {
            assert_eq!(
                f32::from_le_bytes(data[i * 4..][..4].try_into().unwrap()),
                *x
            );
        }
        assert!(data[60 * 4..].iter().all(|&x| x == 0));
    }

    #[test]
    fn rejects_byte_rate_overflow_before_writing_header() {
        let format = StreamFormat::new(u32::MAX / 8 + 1, 2, ChannelMask::STEREO).unwrap();
        let mut file = Cursor::new(Vec::new());
        assert!(
            matches!(WavWriter::new(&mut file, format), Err(e) if e.kind() == io::ErrorKind::InvalidInput)
        );
        assert_eq!(file.position(), 0);
    }

    #[test]
    fn rejects_incomplete_frames_and_oversized_writes_before_appending() {
        let format = StreamFormat::new(48_000, 2, ChannelMask::STEREO).unwrap();
        let mut w = WavWriter::new(Cursor::new(Vec::new()), format).unwrap();
        assert_eq!(
            w.write(&[1.0]).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            w.write_silence(u64::MAX / 8 + 1).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(w.frames(), 0);

        let max_frames = (u64::MAX - WAV_HEADER_LEN) / 8;
        w.data_bytes = max_frames * 8;
        assert_eq!(
            w.write(&[0.0; 2]).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(w.frames(), max_frames);
        assert_eq!(w.finish().unwrap().position(), WAV_HEADER_LEN);
    }

    #[test]
    fn oversized_files_become_rf64() {
        let format = StreamFormat::new(44_100, 2, ChannelMask::STEREO).unwrap();
        let mut w = WavWriter::new(Cursor::new(Vec::new()), format).unwrap();
        let size = u64::from(u32::MAX) + 1;
        w.data_bytes = size;
        let b = w.finish().unwrap().into_inner();
        assert_eq!(&b[0..4], b"RF64");
        assert_eq!(u32_at(&b, 4), u32::MAX);
        assert_eq!(&b[12..16], b"ds64");
        assert_eq!(u64_at(&b, 20), WAV_HEADER_LEN - 8 + size);
        assert_eq!(u64_at(&b, 28), size);
        assert_eq!(u64_at(&b, 36), size / 8);
        assert_eq!(u32_at(&b, DATA_AT as usize + 4), u32::MAX);
        assert_eq!(u32_at(&b, FACT_AT as usize + 8), u32::MAX);
    }

    #[test]
    fn drop_finalizes() {
        let format = StreamFormat::new(48_000, 1, ChannelMask::MONO).unwrap();
        let mut file = Cursor::new(Vec::new());
        {
            let mut w = WavWriter::new(&mut file, format).unwrap();
            w.write(&[0.1, 0.2, 0.3]).unwrap();
        }
        let b = file.into_inner();
        assert_eq!(u32_at(&b, DATA_AT as usize + 4), 12);
        assert_eq!(u32_at(&b, 4) as usize, b.len() - 8);
    }
}
