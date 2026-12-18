use std::time::Duration;

use super::*;

fn extensible(rate: u32, channels: u16, subtype: GUID) -> Vec<u8> {
    let mut bytes = vec![0u8; 40];
    bytes[0..2].copy_from_slice(&WAVE_FORMAT_EXTENSIBLE.to_le_bytes());
    bytes[2..4].copy_from_slice(&channels.to_le_bytes());
    bytes[4..8].copy_from_slice(&rate.to_le_bytes());
    bytes[14..16].copy_from_slice(&32u16.to_le_bytes());
    bytes[16..18].copy_from_slice(&22u16.to_le_bytes());
    bytes[24..28].copy_from_slice(&subtype.data1.to_le_bytes());
    bytes[28..30].copy_from_slice(&subtype.data2.to_le_bytes());
    bytes[30..32].copy_from_slice(&subtype.data3.to_le_bytes());
    bytes[32..40].copy_from_slice(&subtype.data4);
    bytes
}

const SUBTYPE_PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);

#[test]
fn accepts_only_float_mix_formats() {
    let surround = DeviceFormat::parse(&extensible(44_100, 6, SUBTYPE_FLOAT)).unwrap();
    assert_eq!(
        surround,
        DeviceFormat {
            rate: 44_100,
            channels: 6,
        }
    );
    assert_eq!(
        DeviceFormat::parse(&extensible(48_000, 2, SUBTYPE_PCM)),
        None
    );
    let mut float = extensible(48_000, 2, SUBTYPE_FLOAT);
    float[0..2].copy_from_slice(&WAVE_FORMAT_IEEE_FLOAT.to_le_bytes());
    assert_eq!(DeviceFormat::parse(&float[..18]).unwrap().channels, 2);
    float[14..16].copy_from_slice(&16u16.to_le_bytes());
    assert_eq!(DeviceFormat::parse(&float[..18]), None);
    assert_eq!(DeviceFormat::parse(&float[..10]), None);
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

#[test]
#[ignore = "在默认播放设备上实际出声"]
fn plays_a_tone_on_the_default_endpoint() {
    let endpoints = Endpoints::new().unwrap();
    let endpoint = endpoints.default_endpoint().unwrap().unwrap();
    assert!(
        raw_supported(&endpoints, endpoint).unwrap(),
        "端点不支持 RAW"
    );
    let player = Player::start(endpoint, "WaveSprig").unwrap();
    let rate = player.sample_rate();
    let feed = player.feed();
    let block = rate as usize / 100;
    for n in 0..100 {
        let samples = (0..block)
            .flat_map(|i| {
                let t = (n * block + i) as f32 / rate as f32;
                let x = 0.1 * (std::f32::consts::TAU * 440.0 * t).sin();
                [x, x]
            })
            .collect();
        feed.push(samples);
        thread::sleep(Duration::from_millis(10));
    }
    assert!(player.failure().is_none(), "{:?}", player.failure());
}
