use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use wavesprig_capture::WAV_HEADER_LEN;
use wavesprig_deploy::ports::PortError;

use crate::update::Http;

pub(crate) enum FakeHttp {
    Offline,
    Body(Vec<u8>),
    /// 收到一部分后不再有进展，直到取消。
    Stalled,
}

impl Http for FakeHttp {
    fn get(
        &self,
        _: &str,
        _: u64,
        cancelled: &AtomicBool,
        receive: &mut dyn FnMut(&[u8]) -> Result<(), PortError>,
    ) -> Result<(), PortError> {
        match self {
            Self::Offline => Err(PortError::other("offline")),
            Self::Body(body) => body.chunks(8).try_for_each(receive),
            Self::Stalled => {
                receive(b"partial")?;
                while !cancelled.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(1));
                }
                Err(PortError::other("cancelled"))
            }
        }
    }
}

pub(crate) fn read_wav(path: &Path) -> (u16, u32, Vec<f32>) {
    let header = WAV_HEADER_LEN as usize;
    let bytes = std::fs::read(path).unwrap();
    assert_eq!(&bytes[0..4], b"RIFF");
    let u16_at = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]);
    let u32_at = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
    assert_eq!(u32_at(4) as usize, bytes.len() - 8);
    let fmt = 12 + 8 + 28;
    let data_len = u32_at(header - 4) as usize;
    assert_eq!(data_len, bytes.len() - header);
    let samples = bytes[header..]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect();
    (u16_at(fmt + 10), u32_at(fmt + 12), samples)
}
