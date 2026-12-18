use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use wavesprig_core::{OutputLayout, ProcessIdentity, Qpc, QpcFrequency, StreamFormat, StreamKey};
use wavesprig_dsp::{
    ChannelMatrix, DEFAULT_CEILING_DB, Limiter, MixGains, SincKernel, SmoothedGain, db_to_gain,
};
use wavesprig_transport::STREAM_SLOTS;

use crate::hub::{HubLink, HubState, Selection};
use crate::source::{Read, Source, Start, StreamInfo, StreamSource, block_samples};
use crate::stream::{Stream, StreamCounters, StreamSetup, StreamState, Timeline};

const GAIN_RAMP: Duration = Duration::from_millis(20);

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EngineConfig {
    qpc_frequency: QpcFrequency,
    /// 输出采样率，块长为其 1/100（10 ms）。
    pub sample_rate: u32,
}

impl EngineConfig {
    pub fn new(qpc_frequency: QpcFrequency) -> Self {
        Self {
            qpc_frequency,
            sample_rate: 48_000,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MixConfig {
    pub layout: OutputLayout,
    pub gains: MixGains,
    /// 线性输出增益。
    pub output_gain: f32,
    pub limiter: bool,
    /// 线性限幅上限。
    pub ceiling: f32,
    /// 从分流点到交出输出块的总延迟预算。
    pub latency: Duration,
}

impl Default for MixConfig {
    fn default() -> Self {
        Self {
            layout: OutputLayout::Stereo,
            gains: MixGains::default(),
            output_gain: 1.0,
            limiter: true,
            ceiling: db_to_gain(DEFAULT_CEILING_DB),
            latency: Duration::from_millis(40),
        }
    }
}

/// 仅传递增益值，不发布其他状态，读写可用 Relaxed。
#[derive(Debug)]
pub struct SharedGain(AtomicU32);

impl SharedGain {
    pub fn set(&self, gain: f32) {
        self.0.store(gain.to_bits(), Ordering::Relaxed);
    }

    pub fn get(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }
}

impl Default for SharedGain {
    fn default() -> Self {
        Self(AtomicU32::new(1.0_f32.to_bits()))
    }
}

#[derive(Debug)]
pub struct AudioBlock<'a> {
    /// 首帧经过分流点的 QPC 时刻，已扣除处理延迟。
    pub time: Qpc,
    pub frame: i64,
    pub frames: usize,
    pub sample_rate: u32,
    pub layout: OutputLayout,
    planar: &'a [f32],
}

impl<'a> AudioBlock<'a> {
    pub fn channels(&self) -> usize {
        self.layout.channels()
    }

    pub fn planar(&self) -> &'a [f32] {
        self.planar
    }

    #[expect(clippy::indexing_slicing, reason = "总线按声道分块，声道号已检查")]
    pub fn channel(&self, channel: usize) -> &'a [f32] {
        assert!(channel < self.channels(), "channel out of bounds");
        &self.planar[channel * self.frames..][..self.frames]
    }

    pub fn write_interleaved(&self, out: &mut [f32]) {
        assert!(out.len() >= self.planar.len(), "output buffer too small");
        let channels = self.channels();
        for (c, samples) in self.planar.chunks_exact(self.frames).enumerate() {
            let output = out.iter_mut().skip(c).step_by(channels);
            for (y, &x) in output.zip(samples) {
                *y = x;
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct StreamStatus {
    pub key: StreamKey,
    pub format: StreamFormat,
    pub state: StreamState,
    pub drift_ppm: f64,
    /// 读头之后已收到的数据（秒）。
    pub buffered: f64,
    pub counters: StreamCounters,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EngineStatus {
    /// 只计入选中流，未选中流有数据也可为 Idle。
    pub hub: HubState,
    pub host: Option<ProcessIdentity>,
    pub streams: Vec<StreamStatus>,
    pub unselected_receiving: usize,
    /// 含已结束与已取消选择的流。
    pub totals: StreamCounters,
}

/// 调用方用当前 QPC 反复取块直到返回 `None`。流、选择与配置不变时不分配。
pub struct Engine<S: Source> {
    link: HubLink<S>,
    config: EngineConfig,
    mix: MixConfig,
    selection: Selection,
    streams: Vec<Stream<S::Stream>>,
    kernels: Vec<(u32, Arc<SincKernel>)>,
    read_buf: Vec<f32>,
    epoch: Option<u64>,
    timeline: Timeline,
    next_frame: i64,
    bus: Box<[f32]>,
    limiter: Limiter,
    output_gain: SmoothedGain,
    endpoint: SmoothedGain,
    endpoint_gain: SharedGain,
    retired: StreamCounters,
    now: Qpc,
}

impl<S: Source> Engine<S> {
    pub fn new(source: S, config: EngineConfig, mix: MixConfig, selection: Selection) -> Self {
        let rate = config.sample_rate;
        assert!(rate >= 100, "output sample rate is too low");
        let ticks = config.qpc_frequency.hz() as f64;
        let block = rate as usize / 100;
        let ramp = (GAIN_RAMP.as_secs_f64() * f64::from(rate)) as usize;
        let mut limiter = Limiter::new(mix.layout.channels(), rate, mix.ceiling);
        limiter.set_enabled(mix.limiter);
        Self {
            link: HubLink::new(source, config.qpc_frequency),
            config,
            mix,
            selection,
            streams: Vec::with_capacity(STREAM_SLOTS),
            kernels: Vec::new(),
            read_buf: Vec::new(),
            epoch: None,
            timeline: Timeline {
                rate,
                block,
                ticks,
                ticks_per_frame: ticks / f64::from(rate),
                origin: 0.0,
            },
            next_frame: 0,
            bus: vec![0.0; mix.layout.channels() * block].into_boxed_slice(),
            limiter,
            output_gain: SmoothedGain::new(mix.output_gain, ramp),
            endpoint: SmoothedGain::new(1.0, ramp),
            endpoint_gain: SharedGain::default(),
            retired: StreamCounters::default(),
            now: Qpc::default(),
        }
    }

    pub fn endpoint_gain(&self) -> &SharedGain {
        &self.endpoint_gain
    }

    pub fn source(&self) -> &S {
        &self.link.source
    }

    /// 移出的流在下一块内淡出，不播完缓冲。
    pub fn set_selection(&mut self, selection: Selection) {
        for s in &mut self.streams {
            if !selection.contains(&s.info.key) && !s.is_cut() {
                s.cut();
                self.link.release(s.info.key);
            }
        }
        self.selection = selection;
    }

    pub fn set_mix(&mut self, mix: MixConfig) {
        let block = self.timeline.block;
        let layout_changed = mix.layout != self.mix.layout;
        if layout_changed || mix.gains != self.mix.gains {
            for s in &mut self.streams {
                let matrix = ChannelMatrix::new(s.info.format, mix.layout, &mix.gains);
                s.set_matrix(matrix, GAIN_RAMP);
            }
        }
        if layout_changed {
            let channels = mix.layout.channels();
            self.bus = vec![0.0; channels * block].into_boxed_slice();
            self.limiter = Limiter::new(channels, self.timeline.rate, mix.ceiling);
        }
        if mix.latency > self.mix.latency {
            self.streams.iter_mut().for_each(|s| s.reserve(mix.latency));
        }
        self.limiter.set_enabled(mix.limiter);
        self.limiter.set_ceiling(mix.ceiling);
        self.output_gain.set_target(mix.output_gain);
        self.mix = mix;
    }

    // 限幅前瞻计入总延迟预算。
    fn mix_delay(&self) -> f64 {
        let lookahead = self.limiter.latency() as f64 / f64::from(self.timeline.rate);
        (self.mix.latency.as_secs_f64() - lookahead).max(0.0) * self.timeline.ticks
    }

    pub fn next_block(&mut self, now: Qpc) -> Option<AudioBlock<'_>> {
        self.now = now;
        let now = now.ticks();
        let epoch = if let Some(epoch) = self.epoch {
            epoch
        } else {
            // 首块立即到期。
            let block = self.timeline.block as f64 * self.timeline.ticks_per_frame;
            self.timeline.origin = -(self.mix_delay() + block).round();
            *self.epoch.insert(now)
        };
        let relative = (i128::from(now) - i128::from(epoch)) as f64;
        self.pump(now, epoch);
        let block = self.timeline.block as i64;
        let deadline = self.timeline.time(self.next_frame + block) + self.mix_delay();
        if relative < deadline {
            return None;
        }
        let behind = relative - deadline;
        // 积压超过半秒时跳到最新块，避免长时间追赶。
        if behind > 0.5 * self.timeline.ticks {
            let blocks = (behind / (block as f64 * self.timeline.ticks_per_frame)) as i64;
            let frames = blocks * block;
            self.next_frame += frames;
            for s in &mut self.streams {
                s.skip(frames as usize);
            }
        }
        Some(self.render(epoch))
    }

    fn pump(&mut self, now: u64, epoch: u64) {
        if let Some(event) = self.link.maintain(now) {
            for stream in &mut self.streams {
                if event.ends(stream.info.key) {
                    stream.end();
                }
            }
        }

        // 预算内从头读，超出预算的旧数据已赶不上时间线。
        let budget = Qpc::from_nanos(
            self.mix.latency.as_nanos() as u64,
            self.config.qpc_frequency,
        )
        .ticks();
        let revive = |info: &StreamInfo| {
            if now.saturating_sub(info.key.opened.ticks()) <= budget {
                Some(Start::Earliest)
            } else {
                (!info.ended).then_some(Start::Latest)
            }
        };
        let mut scan = self.link.scan();
        while let Some((info, reader)) = self.link.next_stream(&mut scan, &self.selection, revive) {
            self.add_stream(info, reader);
        }

        for s in &mut self.streams {
            while let Some(reader) = s.reader.as_mut() {
                match reader.read(&mut self.read_buf) {
                    Read::Block(header) => {
                        let samples = block_samples(&self.read_buf, &header, s.info.format);
                        let time = (i128::from(header.qpc.ticks()) - i128::from(epoch)) as f64;
                        s.ingest(&header, samples, time);
                    }
                    Read::Pending => break,
                    Read::Overrun { .. } => s.counters.overruns += 1,
                    Read::BufferTooSmall { required } => self.read_buf.resize(required, 0.0),
                    Read::Ended | Read::Replaced | Read::Corrupted => s.end(),
                }
            }
        }
    }

    fn add_stream(&mut self, info: StreamInfo, reader: S::Stream) {
        let input_rate = info.format.sample_rate();
        let kernel = if let Some((_, k)) = self.kernels.iter().find(|(r, _)| *r == input_rate) {
            Arc::clone(k)
        } else {
            let k = Arc::new(SincKernel::new(input_rate, self.timeline.rate));
            self.kernels.push((input_rate, Arc::clone(&k)));
            k
        };
        let required = reader.max_block_samples();
        if self.read_buf.len() < required {
            self.read_buf.resize(required, 0.0);
        }
        let matrix = ChannelMatrix::new(info.format, self.mix.layout, &self.mix.gains);
        // 同一 Hub 共用设备时钟，沿用跟踪最久的流的漂移估计。
        let drift = self
            .streams
            .iter()
            .filter_map(|s| Some((s.locked_at?, s.drift_ppm())))
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map_or(0.0, |(_, ppm)| ppm);
        let setup = StreamSetup {
            kernel,
            matrix,
            latency: self.mix.latency,
            drift_ppm: drift,
        };
        self.streams
            .push(Stream::new(info, reader, setup, self.timeline));
    }

    fn render(&mut self, epoch: u64) -> AudioBlock<'_> {
        let n0 = self.next_frame;
        let block = self.timeline.block;
        self.bus.fill(0.0);
        for s in &mut self.streams {
            if s.render(n0) {
                for (y, &x) in self.bus.iter_mut().zip(s.out.iter()) {
                    *y += x;
                }
            }
        }
        let retired = &mut self.retired;
        self.streams.retain(|s| {
            let done = s.finished();
            if done {
                add_counters(retired, &s.counters);
            }
            !done
        });

        self.endpoint.set_target(self.endpoint_gain.get());
        self.endpoint.apply(&mut self.bus, block);
        self.output_gain.apply(&mut self.bus, block);
        self.limiter.process(&mut self.bus, block);

        self.next_frame += block as i64;
        let first = n0 - self.limiter.latency() as i64;
        let offset = (i128::from(first) * i128::from(self.config.qpc_frequency.hz()))
            .div_euclid(i128::from(self.timeline.rate));
        let time = i128::from(epoch) + self.timeline.origin as i128 + offset;
        AudioBlock {
            time: Qpc::from_ticks(time.clamp(0, i128::from(u64::MAX)) as u64),
            frame: first,
            frames: block,
            sample_rate: self.timeline.rate,
            layout: self.mix.layout,
            planar: &self.bus,
        }
    }

    /// 分配流列表，不在渲染路径上调用。
    pub fn status(&self) -> EngineStatus {
        let mut totals = self.retired;
        let streams: Vec<_> = self
            .streams
            .iter()
            .map(|s| {
                add_counters(&mut totals, &s.counters);
                StreamStatus {
                    key: s.info.key,
                    format: s.info.format,
                    state: s.state(self.now, self.config.qpc_frequency),
                    drift_ppm: s.drift_ppm(),
                    buffered: s.buffered_seconds(),
                    counters: s.counters,
                }
            })
            .collect();
        EngineStatus {
            hub: self
                .link
                .state(streams.iter().any(|s| s.state == StreamState::Receiving)),
            host: self.link.host,
            streams,
            unselected_receiving: self
                .link
                .skipped_receiving(self.now, self.config.qpc_frequency),
            totals,
        }
    }
}

fn add_counters(total: &mut StreamCounters, c: &StreamCounters) {
    total.gaps += c.gaps;
    total.lost_frames += c.lost_frames;
    total.overruns += c.overruns;
    total.reanchors += c.reanchors;
    total.late_frames += c.late_frames;
}
