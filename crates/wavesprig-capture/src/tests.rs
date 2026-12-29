use std::cell::RefCell;
use std::collections::{BTreeSet, VecDeque};
use std::f64::consts::TAU;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use wavesprig_core::{
    ChannelMask, OutputLayout, ProcessIdentity, Qpc, QpcFrequency, StreamFormat, StreamKey,
};
use wavesprig_dsp::{ChannelMatrix, SincKernel};
use wavesprig_transport::{BLOCKS_PER_STREAM, STREAM_SLOTS};

use crate::stream::{Stream, Timeline};
use crate::*;

const FREQ: u64 = 10_000_000;
const FREQUENCY: QpcFrequency = QpcFrequency::new(FREQ).unwrap();
const HOST: ProcessIdentity = ProcessIdentity {
    pid: 100,
    created: 1,
};
const MS: f64 = FREQ as f64 / 1000.0;
const US: f64 = FREQ as f64 / 1e6;
const T0: f64 = 10.0 * FREQ as f64;

struct Hub {
    available: bool,
    incompatible: bool,
    host: ProcessIdentity,
    host_alive: bool,
    slots: Vec<Option<Slot>>,
    opens: u64,
    attached: Vec<(usize, Start)>,
}

impl Hub {
    fn live() -> Self {
        Self {
            available: true,
            host: HOST,
            host_alive: true,
            slots: (0..STREAM_SLOTS).map(|_| None).collect(),
            incompatible: false,
            opens: 0,
            attached: Vec::new(),
        }
    }
}

struct Slot {
    info: StreamInfo,
    queue: VecDeque<Item>,
    reads: u64,
}

impl Slot {
    fn new(slot: usize, generation: u32, opened: Qpc, format: StreamFormat) -> Self {
        Self {
            info: StreamInfo {
                key: StreamKey {
                    slot,
                    generation,
                    owner: HOST,
                    opened,
                },
                format,
                ring_frames: 32_768,
                ended: false,
                dropped_blocks: 0,
                last_block: None,
            },
            queue: VecDeque::new(),
            reads: 0,
        }
    }
}

fn raw_capture(hub: &Rc<RefCell<Hub>>, selection: Selection) -> RawCapture<FakeSource> {
    RawCapture::new(FakeSource(Rc::clone(hub)), FREQUENCY, selection)
}

enum Item {
    Block(BlockHeader, Vec<f32>),
    Overrun(u64),
}

struct FakeSource(Rc<RefCell<Hub>>);

struct FakeReader {
    hub: Rc<RefCell<Hub>>,
    slot: usize,
    generation: u32,
    channels: usize,
    next_frame: u64,
}

impl Source for FakeSource {
    type Stream = FakeReader;

    fn host(&self) -> Option<ProcessIdentity> {
        let hub = self.0.borrow();
        hub.available.then_some(hub.host)
    }

    fn check(&mut self, current: Option<ProcessIdentity>) -> Result<ProcessIdentity, SourceError> {
        let mut hub = self.0.borrow_mut();
        if current.is_none() {
            hub.opens += 1;
        }
        if !hub.available {
            Err(SourceError::Missing)
        } else if hub.incompatible {
            Err(SourceError::Failed("incompatible layout".into()))
        } else if !hub.host_alive {
            Err(SourceError::HostExited)
        } else {
            Ok(hub.host)
        }
    }

    fn stream(&self, slot: usize) -> Option<StreamInfo> {
        let hub = self.0.borrow();
        hub.slots
            .get(slot)?
            .as_ref()
            .filter(|_| hub.available)
            .map(|s| s.info)
    }

    fn attach(&mut self, info: &StreamInfo, start: Start) -> Option<FakeReader> {
        let mut hub = self.0.borrow_mut();
        let slot = hub.slots.get_mut(info.key.slot)?.as_mut()?;
        if slot.info.key.generation != info.key.generation {
            return None;
        }
        let mut blocks = slot.queue.iter().filter_map(|item| match item {
            Item::Block(header, _) => Some(header),
            Item::Overrun(_) => None,
        });
        let next_frame = match start {
            Start::Latest => blocks
                .next_back()
                .map_or(0, |h| h.frame_position.wrapping_add(u64::from(h.frames))),
            Start::Earliest => blocks.next().map_or(0, |h| h.frame_position),
        };
        if start == Start::Latest {
            slot.queue.clear();
        }
        hub.attached.push((info.key.slot, start));
        Some(FakeReader {
            hub: Rc::clone(&self.0),
            slot: info.key.slot,
            generation: info.key.generation,
            channels: info.format.channels(),
            next_frame,
        })
    }
}

impl StreamSource for FakeReader {
    fn read(&mut self, out: &mut [f32]) -> Read {
        let mut hub = self.hub.borrow_mut();
        let Some(slot) = hub.slots[self.slot]
            .as_mut()
            .filter(|s| s.info.key.generation == self.generation)
        else {
            return Read::Replaced;
        };
        slot.reads += 1;
        match slot.queue.pop_front() {
            Some(Item::Block(header, data)) => {
                out[..data.len()].copy_from_slice(&data);
                self.next_frame = header.frame_position.wrapping_add(u64::from(header.frames));
                Read::Block(header)
            }
            Some(Item::Overrun(lost_frames)) => {
                self.next_frame = self.next_frame.wrapping_add(lost_frames);
                Read::Overrun { lost_frames }
            }
            None if slot.info.ended => Read::Ended,
            None => Read::Pending,
        }
    }

    fn max_block_samples(&self) -> usize {
        8192 * self.channels
    }

    fn next_frame(&self) -> u64 {
        self.next_frame
    }
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

#[derive(Clone, Copy)]
struct Jitter {
    base: f64,
    spike_chance: f64,
    spike: f64,
}

const NO_JITTER: Jitter = Jitter {
    base: 0.0,
    spike_chance: 0.0,
    spike: 0.0,
};

const ROUGH: Jitter = Jitter {
    base: 2.0 * MS,
    spike_chance: 0.02,
    spike: 25.0 * MS,
};

type Signal = Box<dyn FnMut(u64, &mut [f32]) -> bool>;

struct Device {
    slot: usize,
    format: StreamFormat,
    period: u32,
    rate: f64,
    origin: f64,
    pos: u64,
    last_callback: f64,
    prefill: u32,
    pause: Option<(u64, f64)>,
    stop: Option<u64>,
    offset: f64,
    jitter: Jitter,
    rng: Rng,
    signal: Signal,
    overrun_at: Option<(u64, u64)>,
    pending_overrun: Option<u64>,
    discontinuity_at: Option<u64>,
    stall_at: Option<(u64, f64)>,
}

impl Device {
    fn new(slot: usize, rate: u32, channels: usize, mask: ChannelMask, ppm: f64) -> Self {
        let format = StreamFormat::new(rate, channels, mask).unwrap();
        Self {
            slot,
            format,
            period: rate / 100,
            rate: f64::from(rate) * (1.0 + ppm * 1e-6) / FREQ as f64,
            origin: T0 + 50.0 * MS,
            pos: 0,
            last_callback: f64::NEG_INFINITY,
            prefill: 3,
            pause: None,
            stop: None,
            offset: 0.0,
            jitter: NO_JITTER,
            rng: Rng(slot as u64 + 7),
            signal: Box::new(|_, _| false),
            overrun_at: None,
            pending_overrun: None,
            discontinuity_at: None,
            stall_at: None,
        }
    }

    fn with_signal(mut self, signal: impl FnMut(u64, &mut [f32]) -> bool + 'static) -> Self {
        self.signal = Box::new(signal);
        self
    }

    fn ideal(&self, pos: u64) -> f64 {
        self.origin + pos as f64 / self.rate
    }

    fn next_callback(&mut self) -> Option<f64> {
        if self.stop.is_some_and(|s| self.pos >= s) {
            return None;
        }
        if let Some((_, pause)) = self.pause.take_if(|(at, _)| self.pos >= *at) {
            self.origin += pause;
            self.prefill = 3;
        }
        if let Some((_, lost)) = self.overrun_at.take_if(|(at, _)| self.pos >= *at) {
            self.pos += lost;
            self.pending_overrun = Some(lost);
        }
        let stall = self
            .stall_at
            .take_if(|(at, _)| self.pos >= *at)
            .map_or(0.0, |(_, extra)| extra);
        let ideal = if self.prefill > 0 {
            self.ideal(self.pos + u64::from(self.period * (self.prefill - 1)))
        } else {
            let mut delay = self.rng.next() * self.jitter.base;
            if self.rng.next() < self.jitter.spike_chance {
                delay += self.rng.next() * self.jitter.spike;
            }
            self.ideal(self.pos) + delay + stall
        };
        Some((ideal + self.offset).max(self.last_callback + 50.0 * US))
    }

    fn emit(&mut self, hub: &mut Hub, time: f64) {
        self.prefill = self.prefill.saturating_sub(1);
        self.last_callback = time;
        let channels = self.format.channels();
        let mut data = vec![0.0; self.period as usize * channels];
        let audible = (self.signal)(self.pos, &mut data);
        let Some(slot) = hub.slots[self.slot].as_mut() else {
            self.pos += u64::from(self.period);
            return;
        };
        if let Some(lost) = self.pending_overrun.take() {
            slot.queue.push_back(Item::Overrun(lost));
        }
        slot.info.last_block = Some(Qpc::from_ticks(time as u64));
        let discontinuity = self
            .discontinuity_at
            .take_if(|at| self.pos >= *at)
            .is_some();
        slot.queue.push_back(Item::Block(
            BlockHeader {
                frame_position: self.pos,
                frames: self.period,
                qpc: Qpc::from_ticks(time as u64),
                engine_time: None,
                silent: !audible,
                discontinuity,
            },
            data,
        ));
        self.pos += u64::from(self.period);
        if self.stop.is_some_and(|s| self.pos >= s) {
            slot.info.ended = true;
        }
    }
}

fn sine(rate: u32, freq: f64, amplitudes: Vec<f32>) -> impl FnMut(u64, &mut [f32]) -> bool {
    move |pos, data| {
        let channels = amplitudes.len();
        for (j, frame) in data.chunks_exact_mut(channels).enumerate() {
            let x = (TAU * freq * (pos + j as u64) as f64 / f64::from(rate)).sin() as f32;
            for (y, a) in frame.iter_mut().zip(&amplitudes) {
                *y = x * a;
            }
        }
        true
    }
}

#[derive(Default)]
struct Recording {
    first_frame: i64,
    first_time: u64,
    channels: Vec<Vec<f32>>,
}

impl Recording {
    fn push(&mut self, block: &AudioBlock<'_>) {
        if self.channels.is_empty() {
            self.first_frame = block.frame;
            self.first_time = block.time.ticks();
            self.channels = vec![Vec::new(); block.channels()];
        }
        let expected = i128::from(self.first_time)
            + (i128::from(block.frame - self.first_frame) * i128::from(FREQ)).div_euclid(48_000);
        assert_eq!(
            i128::from(block.time.ticks()),
            expected,
            "时间戳必须严格线性"
        );
        for (c, ch) in self.channels.iter_mut().enumerate() {
            ch.extend_from_slice(block.channel(c));
        }
    }

    fn time(&self, index: usize) -> f64 {
        self.first_time as f64 + index as f64 * FREQ as f64 / 48_000.0
    }

    fn range(&self, t: f64, seconds: f64) -> std::ops::Range<usize> {
        let a = ((t - self.first_time as f64) / FREQ as f64 * 48_000.0).ceil() as usize;
        a..a + (seconds * 48_000.0) as usize
    }
}

/// 最小二乘拟合正弦，返回幅度、相位与相对残差（dB）。
fn fit(y: &[f32], w: f64) -> (f64, f64, f64) {
    let (mut ss, mut sc, mut cc, mut sy, mut cy) = (0.0, 0.0, 0.0, 0.0, 0.0);
    for (j, &y) in y.iter().enumerate() {
        let (s, c) = (w * j as f64).sin_cos();
        let y = f64::from(y);
        ss += s * s;
        sc += s * c;
        cc += c * c;
        sy += s * y;
        cy += c * y;
    }
    let det = ss * cc - sc * sc;
    let (a, b) = ((sy * cc - cy * sc) / det, (cy * ss - sy * sc) / det);
    let (mut err, mut sig) = (0.0, 0.0);
    for (j, &y) in y.iter().enumerate() {
        let (s, c) = (w * j as f64).sin_cos();
        let model = a * s + b * c;
        err += (f64::from(y) - model).powi(2);
        sig += model * model;
    }
    (a.hypot(b), b.atan2(a), 10.0 * (err / sig).log10())
}

/// 相对理想时刻的误差（微秒，正值为晚）、幅度和 THD+N。
fn timing(
    rec: &Recording,
    ch: usize,
    range: std::ops::Range<usize>,
    device: &Device,
    freq: f64,
) -> (f64, f64, f64) {
    let nominal = f64::from(device.format.sample_rate());
    let w_tick = TAU * freq * device.rate / nominal;
    let w = w_tick * FREQ as f64 / 48_000.0;
    let (amp, phase, thdn) = fit(&rec.channels[ch][range.clone()], w);
    let expected = w_tick * (rec.time(range.start) - device.origin);
    let diff = (phase - expected).rem_euclid(TAU);
    let diff = if diff > TAU / 2.0 { diff - TAU } else { diff };
    (-diff / w_tick / US, amp, thdn)
}

struct Sim {
    hub: Rc<RefCell<Hub>>,
    engine: Engine<FakeSource>,
    now: u64,
    devices: Vec<Device>,
    next: Vec<Option<f64>>,
}

impl Sim {
    fn new(mix: MixConfig) -> Self {
        let hub = Rc::new(RefCell::new(Hub::live()));
        let source = FakeSource(Rc::clone(&hub));
        let engine = Engine::new(source, FREQUENCY, 48_000, mix, Selection::All);
        Self {
            hub,
            engine,
            now: T0 as u64,
            devices: Vec::new(),
            next: Vec::new(),
        }
    }

    fn add(&mut self, device: Device) -> usize {
        self.add_generation(device, 1)
    }

    fn add_owned(&mut self, device: Device, owner: ProcessIdentity) -> usize {
        let slot = device.slot;
        let index = self.add(device);
        self.hub.borrow_mut().slots[slot]
            .as_mut()
            .unwrap()
            .info
            .key
            .owner = owner;
        index
    }

    fn seconds(&self) -> f64 {
        (self.now as f64 - T0) / FREQ as f64
    }

    fn add_generation(&mut self, mut device: Device, generation: u32) -> usize {
        self.hub.borrow_mut().slots[device.slot] = Some(Slot::new(
            device.slot,
            generation,
            Qpc::from_ticks(self.now),
            device.format,
        ));
        self.next.push(device.next_callback());
        self.devices.push(device);
        self.devices.len() - 1
    }

    fn run(&mut self, until: f64, step: Duration, mut on_block: impl FnMut(&AudioBlock<'_>)) {
        let step = (step.as_secs_f64() * FREQ as f64) as u64;
        let end = (T0 + until * FREQ as f64) as u64;
        while self.now < end {
            self.now += step;
            for (d, next) in self.devices.iter_mut().zip(&mut self.next) {
                while let Some(t) = *next
                    && t <= self.now as f64
                {
                    d.emit(&mut self.hub.borrow_mut(), t);
                    *next = d.next_callback();
                }
            }
            while let Some(block) = self.engine.next_block(Qpc::from_ticks(self.now)) {
                on_block(&block);
            }
        }
    }

    fn record(&mut self, until: f64, rec: &mut Recording) {
        self.run(until, Duration::from_millis(5), |b| rec.push(b));
    }
}

fn stereo_tone(slot: usize, ppm: f64, freq: f64, amplitude: f32) -> Device {
    Device::new(slot, 48_000, 2, ChannelMask::STEREO, ppm).with_signal(sine(
        48_000,
        freq,
        vec![amplitude; 2],
    ))
}

#[test]
fn silence_without_hub_keeps_strict_timeline_and_paces_retries() {
    let mut sim = Sim::new(MixConfig::default());
    sim.hub.borrow_mut().available = false;
    let mut rec = Recording::default();
    sim.run(2.0, Duration::from_millis(5), |block| {
        rec.push(block);
        assert_eq!(
            block.frame + block.frames as i64,
            rec.first_frame + rec.channels[0].len() as i64
        );
    });
    assert_eq!(rec.channels[0].len(), 200 * 480);
    assert!(rec.channels.iter().flatten().all(|&sample| sample == 0.0));
    assert_eq!(rec.first_time, (T0 + 5.0 * MS - 50.0 * MS) as u64);
    assert_eq!(
        sim.engine.status().hub,
        HubState::WaitingForHub {
            reason: SourceError::Missing
        }
    );
    assert_eq!(sim.hub.borrow().opens, 100);

    {
        let mut hub = sim.hub.borrow_mut();
        hub.available = true;
        hub.incompatible = true;
        hub.opens = 0;
    }
    sim.record(4.0, &mut rec);
    assert!(matches!(sim.engine.status().hub, HubState::Failed { .. }));
    assert_eq!(sim.hub.borrow().opens, 4);
}

fn status_of(sim: &Sim) -> StreamStatus {
    sim.engine
        .status()
        .streams
        .into_iter()
        .next()
        .expect("有一条流")
}

fn record_device(device: Device, until: f64) -> (Recording, Device, StreamStatus) {
    let mut sim = Sim::new(MixConfig::default());
    sim.add(device);
    let mut rec = Recording::default();
    sim.record(until, &mut rec);
    let status = status_of(&sim);
    (rec, sim.devices.pop().unwrap(), status)
}

fn max_step(samples: &[f32]) -> f32 {
    samples
        .array_windows()
        .map(|[a, b]| (b - a).abs())
        .fold(0.0, f32::max)
}

fn ingest_mono(stream: &mut Stream<()>, pos: u64, samples: &[f32]) {
    stream.ingest(
        &BlockHeader {
            frame_position: pos,
            frames: samples.len() as u32,
            qpc: Qpc::from_ticks(pos),
            engine_time: None,
            silent: false,
            discontinuity: false,
        },
        samples,
        pos as f64,
    );
}

fn buffered_mono_stream(frames: usize, sample: f32) -> Stream<()> {
    let format = StreamFormat::new(48_000, 1, ChannelMask::MONO).unwrap();
    let matrix = ChannelMatrix::new(
        format,
        OutputLayout::Stereo,
        &MixGains {
            center: 1.0,
            ..MixGains::default()
        },
    );
    let mut stream = Stream::new(
        Slot::new(0, 1, Qpc::from_ticks(0), format).info,
        (),
        Timeline {
            rate: 48_000,
            block: 480,
            ticks: 48_000.0,
            ticks_per_frame: 1.0,
            origin: 0.0,
        },
        Arc::new(SincKernel::new(48_000, 48_000)),
        matrix,
        Duration::from_millis(50),
        0.0,
    );
    for (block, samples) in vec![sample; frames].chunks(480).enumerate() {
        ingest_mono(&mut stream, (block * 480) as u64, samples);
    }
    stream
}

#[test]
fn overflowing_hole_history_never_replays_old_ring_samples() {
    // 先用非零数据绕环，缺口对应的槽位仍含旧采样；渲染前积累超过洞表上限的缺口。
    let mut stream = buffered_mono_stream(48_000, 1.0);
    for gap in 0..17 {
        ingest_mono(&mut stream, 48_000 + gap * 960 + 480, &[0.25; 480]);
    }
    assert_eq!(stream.counters.gaps, 17);
    assert_eq!(stream.counters.lost_frames, 17 * 480);

    for gap in 0..17 {
        assert!(!stream.render(48_000 + gap * 960));
        assert!(stream.out.iter().all(|&x| x == 0.0), "gap {gap}");
        stream.render(48_000 + gap * 960 + 480);
        // 最早两洞之间允许保守静音，其余有效区间必须仍输出新采样。
        if gap > 0 {
            assert_eq!(stream.out[240], 0.25, "gap {gap}");
            assert_eq!(stream.out[480 + 240], 0.25, "gap {gap}");
        }
    }
}

#[test]
fn retargeting_matrix_uses_the_current_interpolated_coefficients() {
    let mut stream = buffered_mono_stream(4800, 0.5);
    let format = stream.info.format;
    let matrix = |center| {
        ChannelMatrix::new(
            format,
            OutputLayout::Stereo,
            &MixGains {
                center,
                ..MixGains::default()
            },
        )
    };
    let ramp = Duration::from_millis(20);
    stream.render(0);
    assert_eq!(stream.out[479], 0.5);

    stream.set_matrix(matrix(0.0), ramp);
    stream.render(480);
    assert!((stream.out[479] - (0.5 - 0.5 * 479.0 / 960.0)).abs() < 1e-6);

    // 960 帧渐变走到一半，连续改目标但尚未渲染，也不能推进实际系数。
    for center in [1.0, 0.25, 1.0] {
        stream.set_matrix(matrix(center), ramp);
    }
    stream.render(960);
    for channel in stream.out.as_chunks::<480>().0 {
        for (j, &sample) in channel.iter().enumerate() {
            let expected = 0.25 + 0.25 * j as f32 / 960.0;
            assert!(
                (sample - expected).abs() < 1e-6,
                "frame {j}: {sample} vs {expected}"
            );
        }
    }
    stream.render(1440);
    stream.render(1920);
    assert_eq!(&*stream.out, &[0.5; 960]);
}

#[test]
fn drift_of_200_ppm_for_one_hour_does_not_accumulate_and_buffer_stays_bounded() {
    const BURST: f64 = 300.0;
    const OFFSET: f64 = 30.0;
    for ppm in [200.0, -200.0] {
        let mut sim = Sim::new(MixConfig::default());
        let mut tone = sine(48_000, 1000.0, vec![0.5; 2]);
        // 每五分钟只发声半秒，以有限内存验证整小时漂移。
        let mut device =
            Device::new(0, 48_000, 2, ChannelMask::STEREO, ppm).with_signal(move |pos, data| {
                let t = pos as f64 / 48_000.0 - OFFSET;
                t >= 0.0 && t % BURST < 0.5 && tone(pos, data)
            });
        device.jitter = Jitter {
            base: 1.0 * MS,
            spike_chance: 0.01,
            spike: 20.0 * MS,
        };
        let index = sim.add(device);
        for minute in 1..=60 {
            let mut rec = Recording::default();
            sim.record(f64::from(minute) * 60.0, &mut rec);
            let status = status_of(&sim);
            assert!(
                status.buffered > 0.03 && status.buffered < 0.07,
                "{}",
                status.buffered
            );
            if (minute - 1) % 5 == 0 {
                let source_time = OFFSET + f64::from(minute - 1) * 60.0;
                let device = &sim.devices[index];
                let from = device.ideal((source_time * 48_000.0) as u64) + 0.15 * FREQ as f64;
                let (err, amp, _) = timing(&rec, 0, rec.range(from, 0.2), device, 1000.0);
                assert!(err.abs() < 100.0, "时间误差 {err} us");
                assert!((amp - 0.5).abs() < 1e-3);
            }
        }
        let status = status_of(&sim);
        assert!((status.drift_ppm - ppm).abs() < 1.0, "{}", status.drift_ppm);
        assert_eq!(status.counters, StreamCounters::default());
    }
}

#[test]
fn timing_stays_locked_with_drift_jitter_and_prefill() {
    for (ppm, jitter, prefill, seconds, window, max_error, max_thdn) in [
        (0.0, NO_JITTER, 3, 3.0, (0.2, 2.8, 0.1), 0.01, -140.0),
        (150.0, ROUGH, 4, 40.0, (20.0, 39.5, 0.5), 60.0, -50.0),
    ] {
        let mut device = stereo_tone(0, ppm, 1000.0, 0.5);
        device.jitter = jitter;
        device.prefill = prefill;
        let (rec, device, status) = record_device(device, seconds);
        assert_eq!(status.counters, StreamCounters::default());
        assert_eq!(status.state, StreamState::Receiving);
        for t in (5..((seconds - 1.0) * 10.0) as u32).map(|k| 0.1 * f64::from(k)) {
            let (_, amp, _) = timing(
                &rec,
                1,
                rec.range(T0 + t * FREQ as f64, 0.01),
                &device,
                1000.0,
            );
            assert!((amp - 0.5).abs() < 2e-3, "t = {t}: {amp}");
        }
        let (mut t, to, every) = window;
        while t + 0.1 <= to {
            let range = rec.range(T0 + t * FREQ as f64, 0.1);
            let (err, _, thdn) = timing(&rec, 0, range, &device, 1000.0);
            assert!(
                err.abs() < max_error && thdn < max_thdn,
                "{ppm} ppm, t = {t}: {err} us, {thdn} dB"
            );
            t += every;
        }
    }
}

#[test]
fn streams_started_in_the_same_engine_cycle_are_sample_aligned() {
    for (ppm, jitter) in [(0.0, NO_JITTER), (150.0, ROUGH)] {
        let mut sim = Sim::new(MixConfig::default());
        let mut a = stereo_tone(0, ppm, 1000.0, 0.5);
        let mut b = stereo_tone(1, ppm, 1000.0, -0.5);
        b.offset = 3.0 * US;
        for d in [&mut a, &mut b] {
            d.jitter = jitter;
            d.rng = Rng(42);
        }
        sim.add(a);
        sim.add(b);
        let mut rec = Recording::default();
        sim.record(20.0, &mut rec);
        let tail = &rec.channels[0][rec.range(T0 + 2.0 * FREQ as f64, 17.0)];
        let residual = tail.iter().fold(0.0_f32, |m, x| m.max(x.abs()));
        let dt = 2.0 * f64::from(residual).asin() / (TAU * 1000.0) * 48_000.0;
        assert!(dt < 0.2, "{dt}");
    }
}

#[test]
fn independent_start_and_stop_do_not_disturb_other_streams() {
    let run = |with_second: bool| {
        let mut sim = Sim::new(MixConfig::default());
        let mut a = stereo_tone(0, 80.0, 1000.0, 0.5);
        a.jitter = ROUGH;
        sim.add(a);
        if with_second {
            let mut b =
                Device::new(1, 44_100, 2, ChannelMask::STEREO, -300.0).with_signal(|_, _| true);
            b.origin += 1300.0 * MS;
            b.stop = Some(44_100 * 14 / 10);
            b.jitter = ROUGH;
            sim.add(b);
        }
        let mut rec = Recording::default();
        sim.record(5.0, &mut rec);
        (rec.channels, sim.engine.status())
    };
    let (alone, _) = run(false);
    let (together, status) = run(true);
    assert_eq!(status.streams.len(), 1, "第二条流结束后应被移除");
    assert_eq!(alone, together);
}

#[test]
fn pause_and_resume_inserts_exact_silence() {
    let mut device = stereo_tone(0, 0.0, 1000.0, 0.5);
    device.jitter.base = 0.5 * MS;
    device.pause = Some((48_000 * 3, 500.0 * MS));
    let (rec, d, status) = record_device(device, 8.0);
    assert_eq!(status.counters.reanchors, 1);
    assert_eq!(status.counters.late_frames, 0);
    let resume = d.ideal(48_000 * 3);
    let paused = resume - 500.0 * MS;
    let silence = &rec.channels[0][rec.range(paused + 5.0 * MS, 0.49)];
    assert!(silence.iter().all(|&x| x == 0.0));
    let before = &rec.channels[0][rec.range(paused - 15.0 * MS, 0.01)];
    let after = &rec.channels[0][rec.range(resume + 5.0 * MS, 0.01)];
    assert!(before.iter().any(|&x| x.abs() > 0.4) && after.iter().any(|&x| x.abs() > 0.4));
    let (err, amp, _) = timing(&rec, 0, rec.range(resume + 20.0 * MS, 0.2), &d, 1000.0);
    assert!(err.abs() < 30.0 && (amp - 0.5).abs() < 1e-3, "{err} {amp}");
    let edges = rec.range(paused - 10.0 * MS, 0.52);
    assert!(max_step(&rec.channels[0][edges]) < 0.07);
}

fn states(sim: &mut Sim, until: f64) -> Vec<(f64, HubState, Vec<StreamState>)> {
    let mut states = Vec::new();
    while sim.seconds() < until {
        let next = sim.seconds() + 0.05;
        sim.run(next, Duration::from_millis(5), |_| {});
        let status = sim.engine.status();
        let streams = status.streams.iter().map(|s| s.state).collect();
        states.push((sim.seconds(), status.hub, streams));
    }
    states
}

#[test]
fn open_stream_without_blocks_is_idle() {
    let silent = |pause: f64| {
        let mut sim = Sim::new(MixConfig::default());
        let mut device = Device::new(0, 48_000, 2, ChannelMask::STEREO, 0.0);
        device.pause = Some((48_000, pause * FREQ as f64));
        sim.add(device);
        sim
    };
    let receiving = (HubState::Receiving, vec![StreamState::Receiving]);
    let idle = (HubState::Idle, vec![StreamState::Idle]);

    let mut sim = silent(0.6);
    for (t, hub, streams) in states(&mut sim, 3.0) {
        if t > 0.1 {
            assert_eq!((hub, streams), receiving, "{t:.2} s");
        }
    }

    let mut sim = silent(3.0);
    for (t, hub, streams) in states(&mut sim, 5.0) {
        let expected = match t {
            0.1..1.95 | 4.1.. => &receiving,
            2.1..4.0 => &idle,
            _ => continue,
        };
        assert_eq!(&(hub, streams), expected, "{t:.2} s");
    }

    sim.hub.borrow_mut().slots[0].as_mut().unwrap().info.ended = true;
    sim.run(5.0 + 0.005, Duration::from_millis(5), |_| {});
    assert_eq!(status_of(&sim).state, StreamState::Draining);
}

#[test]
fn continuous_overruns_cannot_starve_the_mixer() {
    let mut sim = Sim::new(MixConfig::default());
    sim.add(stereo_tone(0, 0., 440., 0.1));
    let now = Qpc::from_ticks(sim.now);
    let _ = sim.engine.next_block(now);
    let reads = {
        let mut hub = sim.hub.borrow_mut();
        let slot = hub.slots[0].as_mut().unwrap();
        slot.queue
            .extend((0..=BLOCKS_PER_STREAM).map(|_| Item::Overrun(1)));
        slot.reads
    };
    let _ = sim.engine.next_block(now);
    let hub = sim.hub.borrow();
    let slot = hub.slots[0].as_ref().unwrap();
    assert_eq!(slot.reads - reads, BLOCKS_PER_STREAM as u64);
    assert_eq!(slot.queue.len(), 1);
}

#[test]
fn overrun_gap_has_exact_length_and_keeps_alignment() {
    let mut device = stereo_tone(0, 0.0, 1000.0, 0.5);
    device.overrun_at = Some((48_000 * 2, 4800));
    let (rec, d, status) = record_device(device, 5.0);
    assert_eq!(
        status.counters,
        StreamCounters {
            gaps: 1,
            lost_frames: 4800,
            overruns: 1,
            ..StreamCounters::default()
        }
    );
    let (gap_start, gap_end) = (d.ideal(48_000 * 2), d.ideal(48_000 * 2 + 4800));
    let inner = rec.range(gap_start + 5.0 * MS, 0.09);
    assert!(rec.channels[0][inner].iter().all(|&x| x == 0.0));
    let (err, _, thdn) = timing(&rec, 0, rec.range(gap_end + 10.0 * MS, 0.2), &d, 1000.0);
    assert!(err.abs() < 1.0 && thdn < -100.0, "{err} {thdn}");
    let edges = rec.range(gap_start - 10.0 * MS, 0.12);
    assert!(max_step(&rec.channels[0][edges]) < 0.07);
}

#[test]
fn generation_and_format_change_switch_streams() {
    let mut sim = Sim::new(MixConfig::default());
    let mut first = stereo_tone(0, 0.0, 1000.0, 0.5);
    first.stop = Some(48_000);
    sim.add(first);
    let mut rec = Recording::default();
    sim.record(1.5, &mut rec);
    let mut second = Device::new(0, 44_100, 6, ChannelMask::SURROUND_5_1_SIDE, 0.0)
        .with_signal(sine(44_100, 500.0, vec![0.0, 0.0, 0.4, 0.0, 0.0, 0.0]));
    second.origin = T0 + 1.6 * FREQ as f64;
    let index = sim.add_generation(second, 2);
    sim.record(4.0, &mut rec);
    let status = sim.engine.status();
    assert_eq!(status.streams.len(), 1);
    assert_eq!(status.streams[0].key.generation, 2);
    assert_eq!(status.streams[0].format.sample_rate(), 44_100);
    let range = rec.range(T0 + 2.5 * FREQ as f64, 1.0);
    for ch in 0..2 {
        let (err, amp, thdn) = timing(&rec, ch, range.clone(), &sim.devices[index], 500.0);
        assert!(err.abs() < 1.0, "{err}");
        assert!(
            (amp - 0.4 * std::f64::consts::FRAC_1_SQRT_2).abs() < 1e-5,
            "{amp}"
        );
        assert!(thdn < -100.0, "{thdn}");
    }
}

#[test]
fn hub_loss_and_host_restart_are_recovered() {
    let mut sim = Sim::new(MixConfig::default());
    sim.add(stereo_tone(0, 0.0, 1000.0, 0.5));
    let mut rec = Recording::default();
    sim.record(1.0, &mut rec);
    assert_eq!(sim.engine.status().hub, HubState::Receiving);

    {
        let mut hub = sim.hub.borrow_mut();
        hub.available = false;
        hub.slots[0] = None;
    }
    sim.record(2.0, &mut rec);
    let status = sim.engine.status();
    assert_eq!(
        status.hub,
        HubState::WaitingForHub {
            reason: SourceError::Missing
        }
    );
    assert_eq!(status.streams, []);
    let quiet = rec.range(T0 + 1.6 * FREQ as f64, 0.3);
    assert!(rec.channels[0][quiet].iter().all(|&x| x == 0.0));

    {
        let mut hub = sim.hub.borrow_mut();
        hub.available = true;
        hub.host = RESTARTED;
    }
    let mut device = stereo_tone(1, 0.0, 1000.0, 0.5);
    device.origin = T0 + 2.2 * FREQ as f64;
    let index = sim.add_owned(device, RESTARTED);
    sim.record(4.0, &mut rec);
    let status = sim.engine.status();
    assert_eq!(status.hub, HubState::Receiving);
    assert_eq!(status.host, Some(RESTARTED));
    let (err, amp, _) = timing(
        &rec,
        0,
        rec.range(T0 + 3.0 * FREQ as f64, 0.5),
        &sim.devices[index],
        1000.0,
    );
    assert!(err.abs() < 1.0 && (amp - 0.5).abs() < 1e-4, "{err} {amp}");

    sim.hub.borrow_mut().host_alive = false;
    sim.record(5.0, &mut rec);
    let status = sim.engine.status();
    assert_eq!(
        status.hub,
        HubState::WaitingForHub {
            reason: SourceError::HostExited
        }
    );
    assert_eq!(status.streams, []);
}

const RESTARTED: ProcessIdentity = ProcessIdentity {
    pid: 200,
    created: 2,
};

fn first_sound(slot: usize, origin: f64) -> Device {
    let mut device = stereo_tone(slot, 0.0, 1000.0, 0.5);
    device.origin = origin;
    device.prefill = 1;
    device
}

fn with_hub_present(device: Device, host: ProcessIdentity, until: f64) -> Recording {
    let mut sim = Sim::new(MixConfig::default());
    sim.hub.borrow_mut().host = host;
    sim.add_owned(device, host);
    let mut rec = Recording::default();
    sim.record(until, &mut rec);
    rec
}

#[test]
fn stream_that_brings_up_the_hub_keeps_its_head() {
    for offset in [0.1, 4.0, 9.0, 14.0, 19.9] {
        let mut sim = Sim::new(MixConfig::default());
        sim.hub.borrow_mut().available = false;
        let mut rec = Recording::default();
        sim.record(1.0, &mut rec);
        let origin = sim.now as f64 + offset * MS;
        sim.hub.borrow_mut().available = true;
        sim.add(first_sound(0, origin));
        sim.record(2.0, &mut rec);
        let reference = with_hub_present(first_sound(0, origin), HOST, 2.0);
        assert!(reference.channels[0].iter().any(|&x| x.abs() > 0.4));
        assert!(
            rec.channels == reference.channels,
            "Hub 在 +{offset} ms 出现"
        );
        assert_eq!(sim.hub.borrow().attached, [(0, Start::Earliest)]);
    }
}

#[test]
fn short_sound_that_ended_while_waiting_is_recorded() {
    let run = |available: bool| {
        let mut sim = Sim::new(MixConfig::default());
        sim.hub.borrow_mut().available = available;
        let mut rec = Recording::default();
        sim.record(1.0, &mut rec);
        sim.hub.borrow_mut().available = true;
        let mut device = first_sound(0, sim.now as f64 + MS);
        device.stop = Some(4800);
        sim.add(device);
        sim.run(1.15, Duration::from_millis(150), |b| rec.push(b));
        sim.record(2.0, &mut rec);
        rec.channels
    };
    let waited = run(false);
    let first = waited[0].iter().position(|&x| x != 0.0).unwrap();
    let last = waited[0].iter().rposition(|&x| x != 0.0).unwrap();
    assert!(
        (4700..=4800).contains(&(last + 1 - first)),
        "{first}..{last}"
    );
    assert_eq!(waited, run(true));
}

fn hub_with_residue(sim_hub: &mut Hub) {
    let format = StreamFormat::new(48_000, 2, ChannelMask::STEREO).unwrap();
    for (slot, ended) in [(0, true), (1, false)] {
        let mut stream = Slot::new(slot, 1, Qpc::default(), format);
        stream.info.ended = ended;
        stream.queue = (0..10)
            .map(|k| {
                let header = BlockHeader {
                    frame_position: k * 480,
                    frames: 480,
                    qpc: Qpc::from_ticks((T0 - 0.2 * FREQ as f64) as u64 + k * 100_000),
                    engine_time: None,
                    silent: false,
                    discontinuity: false,
                };
                Item::Block(header, vec![0.5; 960])
            })
            .collect();
        sim_hub.slots[slot] = Some(stream);
    }
}

#[test]
fn first_open_skips_residue_and_ended_streams_for_good() {
    let mut sim = Sim::new(MixConfig::default());
    hub_with_residue(&mut sim.hub.borrow_mut());
    let mut rec = Recording::default();
    sim.record(1.0, &mut rec);
    assert!(rec.channels[0].iter().all(|&x| x == 0.0));
    assert_eq!(sim.hub.borrow().attached, [(1, Start::Latest)]);
    let status = sim.engine.status();
    assert_eq!(status.streams.len(), 1);
    assert_eq!(status.streams[0].key.slot, 1);

    let hub = Rc::new(RefCell::new(Hub::live()));
    hub_with_residue(&mut hub.borrow_mut());
    let mut raw = raw_capture(&hub, Selection::All);
    let mut started = Vec::new();
    for ms in 0..100 {
        raw.poll(Qpc::from_ticks(T0 as u64 + ms * 200_000), |e| match e {
            RawEvent::Started { key, .. } => started.push(key.slot),
            _ => panic!("unexpected event {e:?}"),
        });
    }
    assert_eq!(started, [1]);
    assert_eq!(hub.borrow().attached, [(1, Start::Latest)]);
}

#[test]
fn residue_older_than_the_latency_is_dropped_after_waiting() {
    let mut sim = Sim::new(MixConfig::default());
    sim.hub.borrow_mut().available = false;
    let mut rec = Recording::default();
    sim.record(0.5, &mut rec);
    {
        let mut hub = sim.hub.borrow_mut();
        hub.available = true;
        hub_with_residue(&mut hub);
    }
    sim.record(1.5, &mut rec);
    assert!(rec.channels[0].iter().all(|&x| x == 0.0));
    let attached = sim.hub.borrow().attached.clone();
    assert_eq!(attached, [(0, Start::Earliest), (1, Start::Earliest)]);
    let status = sim.engine.status();
    assert_eq!(status.totals.late_frames, 0);
    assert_eq!(status.streams.len(), 1);
}

#[test]
fn new_host_after_exit_keeps_the_head() {
    for noticed in [true, false] {
        let mut sim = Sim::new(MixConfig::default());
        let mut old = stereo_tone(0, 0.0, 1000.0, 0.5);
        old.stop = Some(48_000);
        sim.add(old);
        let mut rec = Recording::default();
        sim.record(1.2, &mut rec);
        if noticed {
            sim.hub.borrow_mut().host_alive = false;
            while !matches!(sim.engine.status().hub, HubState::WaitingForHub { .. }) {
                assert!(sim.seconds() < 2.0, "未检测到宿主退出");
                let next = sim.seconds() + 0.005;
                sim.record(next, &mut rec);
            }
        }
        {
            let mut hub = sim.hub.borrow_mut();
            hub.host = RESTARTED;
            hub.host_alive = true;
        }
        let origin = sim.now as f64 + 0.1 * MS;
        sim.add_owned(first_sound(1, origin), RESTARTED);
        sim.record(3.0, &mut rec);
        assert_eq!(sim.engine.status().host, Some(RESTARTED));
        let reference = with_hub_present(first_sound(1, origin), RESTARTED, 3.0);
        let after = rec.range(origin - MS, 1.0);
        assert!(
            rec.channels[0][after.clone()] == reference.channels[0][after],
            "健康检查已发现退出：{noticed}"
        );
    }
}

#[test]
fn high_rate_and_44k1_sources_are_resampled_cleanly() {
    for rate in [44_100, 96_000, 192_000] {
        let device = Device::new(0, rate, 2, ChannelMask::STEREO, 0.0).with_signal(sine(
            rate,
            1000.0,
            vec![0.5; 2],
        ));
        let (rec, device, _) = record_device(device, 4.0);
        let (err, amp, thdn) = timing(
            &rec,
            1,
            rec.range(T0 + 3.0 * FREQ as f64, 0.5),
            &device,
            1000.0,
        );
        assert!(err.abs() < 0.01 && (amp - 0.5).abs() < 1e-5 && thdn < -110.0);
    }
}

#[test]
fn surround_channels_stay_separate() {
    let freq = |c: usize| 500.0 + 200.0 * c as f64;
    let mut sim = Sim::new(MixConfig {
        layout: OutputLayout::Surround71,
        ..MixConfig::default()
    });
    let index = sim.add(
        Device::new(0, 48_000, 8, ChannelMask::SURROUND_7_1, 0.0).with_signal(move |pos, data| {
            for (j, frame) in data.as_chunks_mut::<8>().0.iter_mut().enumerate() {
                let t = (pos + j as u64) as f64 / 48_000.0;
                for (c, y) in frame.iter_mut().enumerate() {
                    *y = (0.1 * (TAU * freq(c) * t).sin()) as f32;
                }
            }
            true
        }),
    );
    let mut rec = Recording::default();
    sim.record(1.5, &mut rec);
    let range = rec.range(T0 + FREQ as f64, 0.1);
    for c in 0..8 {
        let (_, amp, thdn) = timing(&rec, c, range.clone(), &sim.devices[index], freq(c));
        assert!(
            (amp - 0.1).abs() < 1e-5 && thdn < -100.0,
            "声道 {c}: {amp}, {thdn} dB"
        );
    }
}

#[test]
fn limiter_caps_peaks_and_settings_change_smoothly() {
    let mut sim = Sim::new(MixConfig::default());
    sim.add(stereo_tone(0, 0.0, 100.0, 2.0));
    let mut rec = Recording::default();
    sim.record(1.0, &mut rec);
    let ceiling = wavesprig_dsp::db_to_gain(-1.0);
    assert!(rec.channels.iter().flatten().all(|x| x.abs() <= ceiling));
    let peak = rec.channels[0][rec.range(T0 + 0.5 * FREQ as f64, 0.2)]
        .iter()
        .fold(0.0_f32, |m, x| m.max(x.abs()));
    assert!(peak > 0.99 * ceiling, "{peak}");

    sim.engine.set_mix(MixConfig {
        output_gain: 0.25,
        ..Default::default()
    });
    let from = rec.channels[0].len();
    sim.record(2.0, &mut rec);
    let after = &rec.channels[0][from..];
    assert!(max_step(after) < 0.02, "{}", max_step(after));
    let tail = &after[after.len() - 4800..];
    let peak = tail.iter().fold(0.0_f32, |m, x| m.max(x.abs()));
    assert!((peak - 0.5).abs() < 1e-3, "{peak}");

    sim.engine.set_endpoint_gain(0.0);
    let from = rec.channels[0].len();
    sim.record(2.5, &mut rec);
    assert!(max_step(&rec.channels[0][from..]) < 0.02);
    assert!(
        rec.channels[0][rec.channels[0].len() - 4800..]
            .iter()
            .all(|&x| x == 0.0)
    );
}

#[test]
fn increasing_latency_preserves_audio_across_the_ring_boundary() {
    let render = |extra: Duration| {
        let mut mix = MixConfig::default();
        let mut sim = Sim::new(mix);
        sim.add(stereo_tone(0, 0.0, 997.0, 0.5));
        sim.run(0.62, Duration::from_millis(5), |_| {});
        mix.latency += extra;
        sim.engine.set_mix(mix);
        let mut rec = Recording::default();
        sim.record(0.72 + extra.as_secs_f64(), &mut rec);
        rec.channels
    };
    let expected = render(Duration::ZERO);
    let grown = render(Duration::from_millis(60));
    assert_eq!(grown.len(), expected.len());
    for (channel, reference) in grown.iter().zip(&expected) {
        assert_eq!(channel.len(), reference.len());
        for (frame, (actual, wanted)) in channel.iter().zip(reference).enumerate() {
            assert_eq!(actual, wanted, "frame {frame}");
        }
    }
}

#[test]
fn layout_change_keeps_timeline_and_audio() {
    let mut sim = Sim::new(MixConfig::default());
    sim.add(
        Device::new(0, 48_000, 1, ChannelMask::MONO, 0.0).with_signal(sine(
            48_000,
            1000.0,
            vec![0.5],
        )),
    );
    let mut rec = Recording::default();
    sim.record(1.0, &mut rec);
    let mut frame = rec.first_frame + rec.channels[0].len() as i64;
    for (layout, end) in [(OutputLayout::Surround71, 2.0), (OutputLayout::Stereo, 3.0)] {
        sim.engine.set_mix(MixConfig {
            layout,
            ..Default::default()
        });
        let mut blocks = 0;
        sim.run(end, Duration::from_millis(5), |b| {
            assert_eq!(b.layout, layout);
            assert_eq!(b.frame, frame);
            frame += b.frames as i64;
            blocks += 1;
            if blocks == 1 {
                // 48 kHz 下前瞻延迟 72 帧；切换后的首毫秒仍应包含先前的声音。
                assert!(b.channel(0)[..48].iter().any(|x| x.abs() > 0.2));
            } else if blocks > 50 && layout == OutputLayout::Surround71 {
                assert!(b.channel(2).iter().any(|x| x.abs() > 0.4));
                assert!(b.channel(0).iter().all(|&x| x == 0.0));
            }
        });
        assert_eq!(blocks, 100);
    }
}

#[test]
fn late_data_is_dropped_counted_and_realigned() {
    let mut device = stereo_tone(0, 0.0, 1000.0, 0.5);
    device.stall_at = Some((48_000 * 2, 80.0 * MS));
    let (rec, d, status) = record_device(device, 4.0);
    assert_eq!(status.counters.reanchors, 0);
    assert_eq!(status.counters.gaps, 0);
    let late = status.counters.late_frames as f64 / 48.0;
    assert!((35.0..55.0).contains(&late), "{late} ms");
    let stall = d.ideal(48_000 * 2);
    let edges = rec.range(stall, 0.1);
    assert!(max_step(&rec.channels[0][edges]) < 0.07);
    let (err, _, thdn) = timing(&rec, 0, rec.range(stall + 200.0 * MS, 0.5), &d, 1000.0);
    assert!(err.abs() < 1.0 && thdn < -100.0, "{err} {thdn}");
}

#[test]
fn non_finite_samples_are_silence() {
    let mut sim = Sim::new(MixConfig::default());
    let mut tone = sine(48_000, 1000.0, vec![0.5; 2]);
    let index = sim.add(
        Device::new(0, 48_000, 2, ChannelMask::STEREO, 0.0).with_signal(move |pos, data| {
            tone(pos, data);
            if (48_000..48_960).contains(&pos) {
                data[0] = f32::NAN;
                data[3] = f32::INFINITY;
            }
            true
        }),
    );
    let mut rec = Recording::default();
    sim.record(3.0, &mut rec);
    assert!(rec.channels.iter().flatten().all(|x| x.is_finite()));
    let (err, amp, _) = timing(
        &rec,
        0,
        rec.range(T0 + 2.0 * FREQ as f64, 0.5),
        &sim.devices[index],
        1000.0,
    );
    assert!(err.abs() < 1.0 && (amp - 0.5).abs() < 1e-5);
}

#[test]
fn raw_capture_is_bit_exact_and_reports_gaps() {
    let hub = Rc::new(RefCell::new(Hub::live()));
    let mut raw = raw_capture(&hub, Selection::All);
    let format = StreamFormat::new(48_000, 3, ChannelMask::EMPTY).unwrap();
    hub.borrow_mut().slots[4] = Some(Slot::new(4, 9, Qpc::default(), format));
    let mut started = Vec::new();
    raw.poll(Qpc::from_ticks(1), |e| match e {
        RawEvent::Started { key, .. } => started.push(key.slot),
        _ => panic!("unexpected event {e:?}"),
    });
    assert_eq!(started, [4]);

    let odd = [f32::from_bits(0x7fc0_1234), -0.0, f32::MIN_POSITIVE / 2.0];
    let header = |frame_position| BlockHeader {
        frame_position,
        frames: 1,
        qpc: Qpc::from_ticks(5),
        engine_time: None,
        silent: false,
        discontinuity: false,
    };
    {
        let mut hub = hub.borrow_mut();
        let queue = &mut hub.slots[4].as_mut().unwrap().queue;
        // 首块前连续两次套圈应合并为同一缺口，首块后也不能重复计数。
        queue.push_back(Item::Overrun(4));
        queue.push_back(Item::Overrun(6));
        queue.push_back(Item::Block(header(10), odd.to_vec()));
        queue.push_back(Item::Overrun(10));
        queue.push_back(Item::Block(header(21), odd.to_vec()));
        hub.slots[4].as_mut().unwrap().info.ended = true;
    }
    let bits = odd.map(f32::to_bits);
    let mut events = 0;
    raw.poll(Qpc::from_ticks(2), |e| {
        match (events, e) {
            (
                1 | 3,
                RawEvent::Block {
                    header, samples, ..
                },
            ) => {
                assert_eq!(header.frame_position, if events == 1 { 10 } else { 21 });
                assert!(samples.iter().map(|x| x.to_bits()).eq(bits));
            }
            (
                0 | 2,
                RawEvent::Gap {
                    position,
                    frames: 10,
                    ..
                },
            ) => assert_eq!(position, if events == 0 { 0 } else { 11 }),
            (4, RawEvent::Ended { key }) => assert_eq!(key.slot, 4),
            (_, event) => panic!("unexpected event {event:?}"),
        }
        events += 1;
    });
    assert_eq!(events, 5);
}

fn key_of(sim: &Sim, slot: usize) -> StreamKey {
    sim.hub.borrow().slots[slot].as_ref().unwrap().info.key
}

fn reselect(amplitude: f32) -> (Recording, [usize; 3], EngineStatus, Vec<(usize, Start)>) {
    let mix = MixConfig {
        limiter: false,
        latency: Duration::from_millis(200),
        ..MixConfig::default()
    };
    let mut sim = Sim::new(mix);
    for (slot, freq) in [500.0, 1000.0, 1500.0].into_iter().enumerate() {
        let amplitude = if slot == 0 { amplitude } else { 0.2 };
        sim.add(stereo_tone(slot, 0.0, freq, amplitude));
    }
    sim.devices[0].overrun_at = Some((24_000, 480));
    let keys: Vec<_> = (0..3).map(|slot| key_of(&sim, slot)).collect();
    let select = |slots: &[usize]| Selection::Streams(slots.iter().map(|&s| keys[s]).collect());
    let mut rec = Recording::default();
    let mut marks = [0; 3];
    sim.engine.set_selection(select(&[0]));
    sim.record(1.5, &mut rec);
    marks[0] = rec.channels[0].len();
    sim.engine.set_selection(select(&[0, 1]));
    sim.record(3.0, &mut rec);
    marks[1] = rec.channels[0].len();
    sim.engine.set_selection(select(&[1]));
    sim.record(3.5, &mut rec);
    marks[2] = rec.channels[0].len();
    let status = sim.engine.status();
    sim.engine.set_selection(select(&[0, 1]));
    sim.record(4.5, &mut rec);
    let attached = sim.hub.borrow().attached.clone();
    (rec, marks, status, attached)
}

#[test]
fn selection_changes_are_smooth_and_cut_streams_do_not_drain() {
    let (rec, [added, cut, readded], status, attached) = reselect(0.2);
    let levels = |at: usize| {
        [500.0, 1000.0, 1500.0].map(|f| fit(&rec.channels[0][at..at + 4800], TAU * f / 48_000.0).0)
    };
    let near =
        |got: [f64; 3], want: [f64; 3]| got.iter().zip(want).all(|(g, w)| (g - w).abs() < 2e-3);
    assert!(near(levels(added - 4800), [0.2, 0.0, 0.0]));
    assert!(near(levels(cut - 4800), [0.2, 0.2, 0.0]));
    assert!(near(levels(cut + 300), [0.0, 0.2, 0.0]));
    let end = rec.channels[0].len();
    assert!(near(levels(end - 4800), [0.2, 0.2, 0.0]));
    assert!(max_step(&rec.channels[0]) < 0.04);

    let (silent, ..) = reselect(0.0);
    let differs =
        |range: std::ops::Range<usize>| rec.channels[0][range.clone()] != silent.channels[0][range];
    // 即使关闭限幅，输出也要加上限幅前瞻。
    let fade_end = cut + (-rec.first_frame) as usize + 192;
    assert!(differs(fade_end - 2..fade_end - 1));
    assert!(!differs(fade_end..readded));
    assert!(differs(readded..end));

    assert_eq!(status.streams.len(), 1);
    assert_eq!(status.totals.overruns, 1);
    assert_eq!(status.unselected_receiving, 2);
    assert_eq!(
        attached,
        [(0, Start::Latest), (1, Start::Latest), (0, Start::Latest)]
    );
}

#[test]
fn stream_selected_soon_after_it_appears_keeps_its_head() {
    let run = |delay: Option<f64>| {
        let mut sim = Sim::new(MixConfig::default());
        if delay.is_some() {
            sim.engine
                .set_selection(Selection::Streams(BTreeSet::new()));
        }
        let mut rec = Recording::default();
        sim.record(0.5, &mut rec);
        let origin = sim.now as f64 + MS;
        sim.add(first_sound(0, origin));
        if let Some(delay) = delay {
            sim.record(0.5 + delay, &mut rec);
            assert_eq!(sim.hub.borrow().attached, []);
            let key = key_of(&sim, 0);
            sim.engine.set_selection(Selection::Streams([key].into()));
        }
        sim.record(1.5, &mut rec);
        let attached = sim.hub.borrow().attached.clone();
        (rec.channels, attached)
    };
    let (reference, attached) = run(None);
    assert_eq!(attached, [(0, Start::Earliest)]);
    let (early, start) = run(Some(0.02));
    assert!(early == reference && start == attached);
    let (late, attached) = run(Some(0.2));
    assert_eq!(attached, [(0, Start::Latest)]);
    let first = |c: &[Vec<f32>]| c[0].iter().position(|&x| x != 0.0).unwrap();
    assert!(first(&late) > first(&reference) + 9000);
}

#[test]
fn only_selected_streams_are_attached_and_read() {
    let mut sim = Sim::new(MixConfig::default());
    for slot in 0..STREAM_SLOTS {
        sim.add(stereo_tone(slot, 0.0, 1000.0, 0.01));
    }
    let chosen = key_of(&sim, 17);
    sim.engine
        .set_selection(Selection::Streams([chosen].into()));
    let mut rec = Recording::default();
    sim.record(1.0, &mut rec);
    {
        let hub = sim.hub.borrow();
        assert_eq!(hub.attached, [(17, Start::Latest)]);
        for (slot, s) in hub.slots.iter().enumerate() {
            let reads = s.as_ref().unwrap().reads;
            assert_eq!(reads > 0, slot == 17, "槽 {slot} 读取 {reads} 次");
        }
    }
    let status = sim.engine.status();
    assert_eq!(status.hub, HubState::Receiving);
    assert_eq!(status.streams.len(), 1);
    assert_eq!(status.unselected_receiving, STREAM_SLOTS - 1);

    let hub = Rc::clone(&sim.hub);
    hub.borrow_mut().attached.clear();
    let mut raw = raw_capture(&hub, Selection::Streams([chosen].into()));
    let mut started = Vec::new();
    let mut ended = Vec::new();
    let mut poll = |raw: &mut RawCapture<FakeSource>, at: u64| {
        raw.poll(Qpc::from_ticks(at), |e| match e {
            RawEvent::Started { key, .. } => started.push(key.slot),
            RawEvent::Ended { key } => ended.push(key.slot),
            _ => {}
        });
    };
    poll(&mut raw, sim.now);
    raw.set_selection(Selection::All);
    poll(&mut raw, sim.now + 1);
    raw.set_selection(Selection::Streams(BTreeSet::new()));
    poll(&mut raw, sim.now + 2);
    assert_eq!(started[0], 17);
    assert_eq!(started.len(), STREAM_SLOTS);
    assert_eq!(ended.len(), STREAM_SLOTS);
    assert!(
        hub.borrow().attached[1..]
            .iter()
            .all(|&(_, s)| s == Start::Latest)
    );
}

#[test]
fn reused_pid_does_not_keep_previous_hosts_streams() {
    let mut sim = Sim::new(MixConfig::default());
    sim.add(stereo_tone(0, 0.0, 1000.0, 0.5));
    sim.add(stereo_tone(2, 0.0, 500.0, 0.25));
    sim.engine
        .set_selection(Selection::Streams([key_of(&sim, 0)].into()));
    sim.run(0.2, Duration::from_millis(5), |_| {});
    assert_eq!(sim.engine.status().unselected_receiving, 1);
    let successor = ProcessIdentity {
        created: HOST.created + 1,
        ..HOST
    };
    sim.hub.borrow_mut().host = successor;
    sim.add_owned(first_sound(1, sim.now as f64 + MS), successor);
    sim.engine.set_selection(Selection::All);
    sim.run(0.5, Duration::from_millis(5), |_| {});
    let status = sim.engine.status();
    assert_eq!(status.streams.len(), 1);
    assert_eq!(status.streams[0].key.owner, successor);
    assert_eq!(status.unselected_receiving, 0);

    let mut raw = raw_capture(&sim.hub, Selection::All);
    let mut owners = Vec::new();
    raw.poll(Qpc::from_ticks(sim.now), |e| {
        if let RawEvent::Started { key, .. } = e {
            owners.push(key.owner);
        }
    });
    assert_eq!(owners, [successor]);
}

#[test]
fn skipping_over_a_silent_discontinuity_switches_at_the_block_boundary() {
    for limiter in [false, true] {
        let mut sim = Sim::new(MixConfig {
            limiter,
            ..MixConfig::default()
        });
        let mut device =
            Device::new(0, 48_000, 2, ChannelMask::STEREO, 0.0).with_signal(|pos, data| {
                if pos >= 24_000 {
                    return false;
                }
                data.fill(0.5);
                true
            });
        device.discontinuity_at = Some(24_000);
        sim.add(device);
        let mut last_audible = false;
        sim.run(0.3, Duration::from_millis(5), |b| {
            last_audible = b.planar().iter().all(|&v| v > 0.0);
        });
        assert!(last_audible);
        let mut recovered = false;
        sim.run(1.3, Duration::from_secs(1), |b| {
            assert!(b.planar().iter().all(|&v| v == 0.0));
            recovered = true;
        });
        assert!(recovered);
        assert_eq!(status_of(&sim).counters.reanchors, 1);
    }
}
