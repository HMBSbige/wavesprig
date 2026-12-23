use windows::Win32::Media::KernelStreaming::KSDATAFORMAT_SUBTYPE_PCM;
use windows::core::GUID;

use super::*;

fn extensible(rate: u32, channels: u16, subtype: GUID) -> WAVEFORMATEXTENSIBLE {
    WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
            nChannels: channels,
            nSamplesPerSec: rate,
            wBitsPerSample: 32,
            cbSize: 22,
            ..Default::default()
        },
        SubFormat: subtype,
        ..Default::default()
    }
}

fn parse(format: &WAVEFORMATEXTENSIBLE) -> Option<DeviceFormat> {
    // SAFETY: 指针覆盖整个扩展格式，cbSize 不超过 22。
    unsafe { DeviceFormat::parse(std::ptr::from_ref(format).cast()) }
}

#[test]
fn accepts_only_float_mix_formats() {
    let format = |rate, channels| Some(DeviceFormat { rate, channels });
    let mut surround = extensible(44_100, 6, KSDATAFORMAT_SUBTYPE_IEEE_FLOAT);
    assert_eq!(parse(&surround), format(44_100, 6));
    surround.Format.cbSize = 0;
    assert_eq!(parse(&surround), None, "缺少扩展字段");

    let mut plain = extensible(48_000, 2, KSDATAFORMAT_SUBTYPE_PCM);
    assert_eq!(parse(&plain), None);
    plain.Format.wFormatTag = WAVE_FORMAT_IEEE_FLOAT as u16;
    plain.Format.cbSize = 0;
    assert_eq!(parse(&plain), format(48_000, 2));
    plain.Format.wBitsPerSample = 16;
    assert_eq!(parse(&plain), None);
}

#[test]
fn stereo_goes_to_front_left_and_right() {
    let mut queue = Queue::new(1_000);
    queue.push(&[0.25, -0.5].repeat(31));
    let mut frame = [MaybeUninit::uninit(); 6];
    let frame = queue.render(&mut frame, 6);
    assert_eq!(frame, [0.25, -0.5, 0.0, 0.0, 0.0, 0.0]);
    let mut mono = [MaybeUninit::uninit()];
    let mono = queue.render(&mut mono, 1);
    assert_eq!(mono, [-0.125]);
}

fn stereo(frames: usize, value: f32) -> Vec<f32> {
    vec![value; frames * 2]
}

#[test]
fn queue_primes_fills_underruns_with_silence_and_catches_up() {
    let assert_front = |samples: &[f32], value| {
        for frame in samples.chunks(4) {
            assert_eq!(frame, [value, value, 0.0, 0.0]);
        }
    };

    // 1 kHz：起播 30 帧，最多积压 150 帧。
    let mut queue = Queue::new(1_000);
    let mut buffer = [MaybeUninit::new(1.0); 10 * 4];

    queue.push(&stereo(20, 0.5));
    let out = queue.render(&mut buffer, 4);
    assert!(out.iter().all(|&x| x == 0.0));
    assert_eq!(queue.samples.len(), 20);

    queue.push(&stereo(15, 0.5));
    let out = queue.render(&mut buffer, 4);
    assert_front(out, 0.5);
    assert_eq!(queue.samples.len(), 25);

    let mut long = [MaybeUninit::new(1.0); 30 * 4];
    let long = queue.render(&mut long, 4);
    let (played, rest) = long.split_at(25 * 4);
    assert_front(played, 0.5);
    assert!(rest.iter().all(|&x| x == 0.0));
    queue.push(&stereo(10, 0.25));
    let out = queue.render(&mut buffer, 4);
    assert!(out.iter().all(|&x| x == 0.0), "未重新积累就出声");

    queue.push(&stereo(200, 0.75));
    assert_eq!(queue.samples.len(), 30);
    let out = queue.render(&mut buffer, 4);
    assert_front(out, 0.75);
}
