use std::path::Path;

use wavesprig_capture::WAV_HEADER_LEN;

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
