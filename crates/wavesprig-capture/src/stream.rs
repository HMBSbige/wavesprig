//! 回调抖动和预填只会推迟时间戳，故用下包络估计设备时钟。待定段取最早的推算起点，
//! 到渲染时才提交；提交后用窗口内最大提前量调节读头速率。暂停按 QPC 补静音，
//! 源帧缺口只在环中留洞，不移动时间线。插值窗口必须完整落在同一段有效数据内。

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use wavesprig_core::{Qpc, QpcFrequency};
use wavesprig_dsp::{ChannelMatrix, Interpolator, Planar, PlanarMut, SincKernel};

use crate::hub::receiving;
use crate::source::{BlockHeader, StreamInfo};

const WINDOW: Duration = Duration::from_secs(1);
const BANDWIDTH_HZ: f64 = 0.01;
// 捕获阶段带宽较高，随后指数衰减以抑制速率抖动。
const ACQUISITION_BANDWIDTH_HZ: f64 = 0.1;
const ACQUISITION: Duration = Duration::from_secs(15);
const DAMPING: f64 = 0.8;
const MAX_DRIFT_PPM: f64 = 1000.0;
const PAUSE_THRESHOLD: Duration = Duration::from_millis(10);
const MERGE_TOLERANCE: Duration = Duration::from_millis(5);
const REANCHOR_THRESHOLD: Duration = Duration::from_millis(50);
const FADE: Duration = Duration::from_millis(4);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StreamCounters {
    pub gaps: u64,
    pub lost_frames: u64,
    pub overruns: u64,
    /// 只计实际生效的重锚。
    pub reanchors: u64,
    pub late_frames: u64,
}

// 输出帧号与相对引擎纪元的 QPC 刻度严格线性。
#[derive(Clone, Copy, Debug)]
pub(crate) struct Timeline {
    pub rate: u32,
    pub block: usize,
    pub ticks: f64,
    pub ticks_per_frame: f64,
    pub origin: f64,
}

impl Timeline {
    pub(crate) fn time(&self, frame: i64) -> f64 {
        self.origin + frame as f64 * self.ticks_per_frame
    }

    pub(crate) fn ticks_of(&self, d: Duration) -> f64 {
        d.as_secs_f64() * self.ticks
    }
}

// 预分配上限，渲染时不得扩容。
const MAX_SEGMENTS: usize = 8;
const MAX_HOLES: usize = 16;
const RING_MARGIN: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Debug)]
struct Segment {
    start: u64,
    end: Option<u64>,
    // 提交后由读头给出映射。
    anchor: f64,
    confirmed: bool,
    // 仅暂停检测产生的段可并回。须有两个迟到量一致且非追赶突发的块才允许接管。
    last: Option<(f64, f64)>,
    // 仅在并回旧段时计为迟到。
    behind: u64,
}

/// 读头：时间线帧 `frame` 处的源帧位置 `int + frac`。
#[derive(Clone, Copy, Debug)]
struct Head {
    frame: i64,
    int: i64,
    frac: f64,
}

impl Head {
    fn advance(&mut self, frames: usize, step: f64) {
        let x = self.frac + frames as f64 * step;
        let whole = x.floor();
        self.frame += frames as i64;
        self.int += whole as i64;
        self.frac = x - whole;
    }
}

struct MatrixRamp {
    from: ChannelMatrix,
    start: u64,
    len: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamState {
    Receiving,
    Idle,
    Draining,
}

pub(crate) struct Stream<R> {
    pub reader: Option<R>,
    pub info: StreamInfo,
    timeline: Timeline,
    ring: Box<[f32]>,
    cap: u64,
    data_end: Option<u64>,
    holes: VecDeque<(u64, u64)>,
    /// 最后一个非静音块的末尾；此后的位置全为零，可跳过插值。
    sound_end: u64,

    nominal_hz: f64,
    rate_hz: f64,
    drift_hz: f64,
    window_start: Option<f64>,
    window_max: f64,
    pub locked_at: Option<f64>,
    segments: VecDeque<Segment>,
    head: Option<Head>,
    started: bool,
    fade_in: f32,
    /// 已取消选择；值为是否已淡出。
    cut: Option<bool>,

    half: usize,
    interpolator: Interpolator,
    matrix: ChannelMatrix,
    ramp: Option<MatrixRamp>,
    window: Box<[f32]>,
    window_stride: usize,
    gains: Box<[f32]>,
    pub out: Box<[f32]>,
    pub counters: StreamCounters,
}

impl<R> Stream<R> {
    pub(crate) fn new(
        info: StreamInfo,
        reader: R,
        timeline: Timeline,
        kernel: Arc<SincKernel>,
        matrix: ChannelMatrix,
        latency: Duration,
        drift_ppm: f64,
    ) -> Self {
        let format = info.format;
        let nominal_hz = f64::from(format.sample_rate());
        let rate_hz = nominal_hz * (1.0 + drift_ppm * 1e-6);
        let half = kernel.half_len();
        let max_step = nominal_hz / f64::from(timeline.rate) * (1.0 + 4e-6 * MAX_DRIFT_PPM);
        let window_stride = (timeline.block as f64 * max_step).ceil() as usize + 2 * half + 4;
        let outputs = matrix.outputs();
        let mut stream = Self {
            reader: Some(reader),
            info,
            timeline,
            ring: Box::default(),
            cap: 0,
            data_end: None,
            holes: VecDeque::with_capacity(MAX_HOLES),
            sound_end: 0,
            nominal_hz,
            rate_hz,
            drift_hz: rate_hz,
            window_start: None,
            window_max: f64::NEG_INFINITY,
            locked_at: None,
            segments: VecDeque::with_capacity(MAX_SEGMENTS),
            head: None,
            started: false,
            fade_in: 0.0,
            cut: None,
            half,
            interpolator: Interpolator::new(kernel),
            matrix,
            ramp: None,
            window: vec![0.0; outputs * window_stride].into_boxed_slice(),
            window_stride,
            gains: vec![0.0; timeline.block].into_boxed_slice(),
            out: vec![0.0; outputs * timeline.block].into_boxed_slice(),
            counters: StreamCounters::default(),
        };
        stream.reserve(latency);
        stream
    }

    pub(crate) fn reserve(&mut self, latency: Duration) {
        let frames = ((latency + RING_MARGIN).as_secs_f64() * self.nominal_hz).ceil() as u64
            + self.window_stride as u64;
        if frames <= self.cap {
            return;
        }
        let channels = self.info.format.channels();
        let mut ring = vec![0.0; frames as usize * channels].into_boxed_slice();
        if let Some(end) = self.data_end {
            let start = end.saturating_sub(self.cap);
            let (before, after) = self.ring.split_at((start % self.cap) as usize * channels);
            let samples = after
                .iter()
                .chain(before)
                .take((end - start) as usize * channels);
            let (before, after) = ring.split_at_mut((start % frames) as usize * channels);
            for (dst, &src) in after.iter_mut().chain(before).zip(samples) {
                *dst = src;
            }
        }
        self.ring = ring;
        self.cap = frames;
    }

    pub(crate) fn set_matrix(&mut self, matrix: ChannelMatrix, ramp: Duration) {
        let outputs = matrix.outputs();
        if outputs == self.matrix.outputs() {
            let start = match (self.head, self.segments.front()) {
                (Some(head), Some(seg)) => seg.start.max(head.int.max(0) as u64),
                _ => self.data_end.unwrap_or(0),
            };
            let len = (ramp.as_secs_f64() * self.nominal_hz).ceil().max(1.0) as u64;
            let mut from = std::mem::replace(&mut self.matrix, matrix);
            if let Some(previous) = self.ramp.take()
                && start < previous.start + previous.len
            {
                let progress = start.saturating_sub(previous.start) as f32 / previous.len as f32;
                from.interpolate_from(&previous.from, progress);
            }
            self.ramp = Some(MatrixRamp { from, start, len });
        } else {
            self.matrix = matrix;
            self.ramp = None;
            self.window = vec![0.0; outputs * self.window_stride].into_boxed_slice();
            self.out = vec![0.0; outputs * self.timeline.block].into_boxed_slice();
        }
    }

    // 结束时没有后续块可供核对，提交剩余段并排空。
    pub(crate) fn end(&mut self) {
        self.reader = None;
        self.segments.iter_mut().for_each(|s| s.confirmed = true);
        if let (Some(last), Some(end)) = (self.segments.back_mut(), self.data_end) {
            last.end.get_or_insert(end);
        }
    }

    pub(crate) fn cut(&mut self) {
        self.reader = None;
        self.cut = Some(false);
    }

    pub(crate) fn is_cut(&self) -> bool {
        self.cut.is_some()
    }

    pub(crate) fn state(&self, now: Qpc, frequency: QpcFrequency) -> StreamState {
        if self.reader.is_none() {
            StreamState::Draining
        } else if receiving(self.info.last_block, now, frequency) {
            StreamState::Receiving
        } else {
            StreamState::Idle
        }
    }

    pub(crate) fn finished(&self) -> bool {
        if self.cut == Some(true) {
            return true;
        }
        if self.reader.is_some() {
            return false;
        }
        match (self.segments.front(), self.head, self.data_end) {
            (None, _, _) | (_, _, None) => true,
            (Some(seg), Some(head), Some(end)) if self.segments.len() == 1 => {
                let end = seg.end.unwrap_or(end);
                head.int.saturating_sub(self.half as i64) >= end as i64
            }
            _ => false,
        }
    }

    fn rate_per_tick(&self) -> f64 {
        self.rate_hz / self.timeline.ticks
    }

    pub(crate) fn drift_ppm(&self) -> f64 {
        (self.drift_hz / self.nominal_hz - 1.0) * 1e6
    }

    pub(crate) fn buffered_seconds(&self) -> f64 {
        match (self.head, self.data_end) {
            (Some(head), Some(end)) => {
                ((end as i64 - head.int) as f64 - head.frac) / self.nominal_hz
            }
            _ => 0.0,
        }
    }

    pub(crate) fn ingest(&mut self, header: &BlockHeader, samples: &[f32], time: f64) {
        self.info.last_block = Some(header.qpc);
        let pos = header.frame_position;
        let frames = u64::from(header.frames);
        match self.data_end {
            None => self.split(pos, time, None),
            Some(end) if pos > end => {
                self.counters.gaps += 1;
                self.counters.lost_frames += pos - end;
                if self.holes.len() == MAX_HOLES {
                    // 合并最早的两个洞，宁可将间隔静音，也不能把旧环数据当成有效采样。
                    if let Some((start, _)) = self.holes.pop_front()
                        && let Some(first) = self.holes.front_mut()
                    {
                        first.0 = start;
                    }
                }
                self.holes.push_back((end, pos));
            }
            Some(end) if pos < end => {
                self.counters.reanchors += 1;
                self.segments.clear();
                self.holes.clear();
                self.head = None;
                self.window_start = None;
                self.split(pos, time, None);
            }
            Some(_) if header.discontinuity => self.split(pos, time, None),
            Some(_) => {}
        }
        self.write_ring(pos, samples);
        self.data_end = Some(pos + frames);
        if !header.silent {
            self.sound_end = pos + frames;
        }
        let period = frames as f64 / self.nominal_hz * self.timeline.ticks;
        self.observe(pos, time, period);
        if let Some(head) = self.head {
            let late = (head.int + self.half as i64 - pos as i64).clamp(0, frames as i64) as u64;
            if let Some(pending) = self.segments.iter_mut().skip(1).next_back() {
                pending.behind += late;
            } else {
                self.counters.late_frames += late;
            }
        }
    }

    #[expect(
        clippy::indexing_slicing,
        reason = "至多写一圈，先填环尾，剩余采样必能放入环首"
    )]
    fn write_ring(&mut self, pos: u64, samples: &[f32]) {
        let channels = self.info.format.channels();
        let skip = samples.len().saturating_sub(self.ring.len());
        let samples = &samples[skip..];
        let at = (pos + (skip / channels) as u64) % self.cap;
        let (head, tail) = self.ring.split_at_mut(at as usize * channels);
        let (first, second) = samples.split_at(samples.len().min(tail.len()));
        tail[..first.len()].copy_from_slice(first);
        head[..second.len()].copy_from_slice(second);
    }

    // 只有因迟到而分段时，后续块才可能证明这是抖动尖峰。
    fn split(&mut self, pos: u64, time: f64, lateness: Option<f64>) {
        if self.segments.len() == MAX_SEGMENTS {
            return;
        }
        if let Some(last) = self.segments.back_mut() {
            last.end = Some(pos);
        }
        self.segments.push_back(Segment {
            start: pos,
            end: None,
            anchor: time,
            confirmed: lateness.is_none(),
            last: lateness.map(|l| (time, l)),
            behind: 0,
        });
    }

    fn observe(&mut self, pos: u64, time: f64, period: f64) {
        let timeline = self.timeline;
        let rate = self.rate_per_tick();
        let time_at_head = |head: Head| {
            timeline.time(head.frame) + ((pos as i64 - head.int) as f64 - head.frac) / rate
        };
        // 只有首段且已有读头时，锚点才已提交。
        let count = self.segments.len();
        if self.head.is_none() || count > 1 {
            let mut segments = self.segments.iter_mut().rev();
            let Some(seg) = segments.next() else {
                return;
            };
            seg.anchor = seg.anchor.min(time - (pos - seg.start) as f64 / rate);
            let (Some((arrival, previous)), Some(prev)) = (seg.last, segments.next()) else {
                return;
            };
            let expected = match self.head {
                Some(head) if count == 2 => time_at_head(head),
                _ => prev.anchor + (pos as i64 - prev.start as i64) as f64 / rate,
            };
            let lateness = time - expected;
            let tolerance = timeline.ticks_of(MERGE_TOLERANCE);
            if lateness.abs() >= tolerance {
                if time - arrival >= period / 2.0 && (lateness - previous).abs() < tolerance {
                    seg.confirmed = true;
                }
                seg.last = Some((time, lateness));
                return;
            }
            prev.end = seg.end;
            self.counters.late_frames += seg.behind;
            self.segments.pop_back();
        }
        let Some(head) = self.head.filter(|_| self.segments.len() == 1) else {
            return;
        };
        let lateness = time - time_at_head(head);
        if lateness > timeline.ticks_of(PAUSE_THRESHOLD) {
            self.split(pos, time, Some(lateness));
            return;
        }
        // 大幅提前超出漂移调节范围，须建立新映射。
        if -lateness > timeline.ticks_of(REANCHOR_THRESHOLD) {
            self.split(pos, time, None);
            return;
        }
        let start = *self.window_start.get_or_insert(time);
        self.window_max = self.window_max.max(-lateness);
        let elapsed = time - start;
        if elapsed < timeline.ticks_of(WINDOW) {
            return;
        }
        // 提前量（帧）为正说明读头落后：比例项暂时加速，积分项修正漂移估计。
        let error = self.window_max * rate;
        let locked = (time - *self.locked_at.get_or_insert(start)) / timeline.ticks;
        let decay = (-locked / ACQUISITION.as_secs_f64()).exp();
        let bandwidth = BANDWIDTH_HZ + (ACQUISITION_BANDWIDTH_HZ - BANDWIDTH_HZ) * decay;
        let wn = std::f64::consts::TAU * bandwidth;
        let limit = MAX_DRIFT_PPM * 1e-6 * self.nominal_hz;
        self.drift_hz = (self.drift_hz + wn * wn * error * elapsed / timeline.ticks)
            .clamp(self.nominal_hz - limit, self.nominal_hz + limit);
        self.rate_hz = (self.drift_hz + 2.0 * DAMPING * wn * error)
            .clamp(self.nominal_hz - 2.0 * limit, self.nominal_hz + 2.0 * limit);
        self.window_start = Some(time);
        self.window_max = f64::NEG_INFINITY;
    }

    pub(crate) fn skip(&mut self, frames: usize) {
        let step = self.rate_hz / f64::from(self.timeline.rate);
        if let Some(head) = &mut self.head {
            head.advance(frames, step);
        }
        self.fade_in = 0.0;
    }

    /// 渲染时间线帧 `[n0, n0 + block)` 的贡献到 `out`，返回是否可能非零。
    pub(crate) fn render(&mut self, n0: i64) -> bool {
        let timeline = self.timeline;
        let block = timeline.block;
        self.out.fill(0.0);
        let step = self.rate_hz / f64::from(timeline.rate);
        let rate = self.rate_per_tick();
        let guard = self.half as f64 / rate;
        let mut audible = false;
        let mut j = 0;
        while j < block {
            let next = usize::from(self.head.is_some());
            let Some(seg) = self.segments.get(next).filter(|s| s.confirmed) else {
                audible |= self.render_span(j..block, None, step);
                break;
            };
            let (start, anchor) = (seg.start, seg.anchor);
            let at = (anchor + guard - timeline.time(n0)) / timeline.ticks_per_frame;
            let switch = at.ceil().max(j as f64);
            let until = (switch as usize).min(block);
            if j < until {
                audible |= self.render_span(j..until, Some(switch), step);
            }
            if until == block {
                break;
            }
            self.switch(n0, until, step, start, anchor);
            j = until;
        }
        if let Some(head) = &mut self.head {
            head.advance(block, step);
        }
        self.retire();
        if let Some(faded) = &mut self.cut {
            *faded = true;
            let fade = (FADE.as_secs_f64() * f64::from(timeline.rate)).max(1.0);
            for samples in self.out.chunks_exact_mut(block) {
                for (j, y) in samples.iter_mut().enumerate() {
                    *y *= (1.0 - (j + 1) as f64 / fade).max(0.0) as f32;
                }
            }
        }
        audible
    }

    fn switch(&mut self, n0: i64, j: usize, step: f64, start: u64, anchor: f64) {
        let timeline = self.timeline;
        if self.head.is_some() {
            self.segments.pop_front();
            self.counters.reanchors += 1;
        }
        let rate = self.rate_per_tick();
        let at = start as f64 + (timeline.time(n0 + j as i64) - anchor) * rate;
        let skipped = at - (start + self.half as u64) as f64;
        if self.started && skipped > 1.0 {
            self.counters.late_frames += skipped as u64;
        }
        let base = at - j as f64 * step;
        let int = base.floor();
        self.head = Some(Head {
            frame: n0,
            int: int as i64,
            frac: base - int,
        });
        self.started = true;
        self.fade_in = 0.0;
        self.window_start = None;
        self.window_max = f64::NEG_INFINITY;
    }

    // 下一段可能在本块之后接管，当前段也须提前淡出。
    #[expect(
        clippy::indexing_slicing,
        reason = "render 将 frames 限定在当前块内，gains 长度为一个块"
    )]
    fn render_span(&mut self, frames: std::ops::Range<usize>, cut: Option<f64>, step: f64) -> bool {
        let timeline = self.timeline;
        let (Some(head), Some(data_end), Some(seg)) =
            (self.head, self.data_end, self.segments.front())
        else {
            return false;
        };
        let half = self.half as f64;
        let base = head.int;
        let rel = |p: u64| (p as i64 - base) as f64;
        // 暂停未确认时按抖动处理，读头可越过待定分界。
        let end = match self.segments.get(1) {
            Some(next) if !next.confirmed => data_end,
            _ => seg.end.map_or(data_end, |e| e.min(data_end)),
        };
        let mut hi = rel(end);
        if let Some(cut) = cut {
            hi = hi.min(head.frac + cut * step + half + 1.0);
        }
        let lo = rel(seg.start.max(data_end.saturating_sub(self.cap)));
        let fade_out = (FADE.as_secs_f64() * f64::from(timeline.rate)).max(1.0);
        let fade_src = fade_out * step;
        let fade_step = 1.0 / fade_out as f32;

        // 纯静音区也要维护淡入状态。
        let span_first = (head.frac + frames.start as f64 * step).floor() - half + 1.0;
        if base + span_first as i64 >= self.sound_end as i64 {
            let tail = (head.frac + (frames.end - 1) as f64 * step).floor();
            let valid = tail - half + 1.0 >= lo
                && tail + half < hi
                && !self.holes.iter().any(|&(_, b)| rel(b) > span_first);
            self.fade_in = if valid { 1.0 } else { 0.0 };
            return false;
        }
        let mut any = false;
        for j in frames.clone() {
            let x = head.frac + j as f64 * step;
            let first = x.floor() - half + 1.0;
            let last = x.floor() + half;
            // 洞按帧位置排序，只有第一个尚未越过的洞会限制本次插值。
            let limit = self
                .holes
                .iter()
                .find(|&&(_, end)| rel(end) > first)
                .map_or(hi, |&(start, _)| hi.min(rel(start)));
            let gain = if first < lo || last >= limit {
                self.fade_in = 0.0;
                0.0
            } else {
                self.fade_in = (self.fade_in + fade_step).min(1.0);
                let distance = ((limit - 1.0 - last) / fade_src) as f32;
                self.fade_in.min(distance.clamp(0.0, 1.0))
            };
            self.gains[j] = gain;
            any |= gain > 0.0;
        }
        if !any {
            return false;
        }

        let mut audible = false;
        let mut j = frames.start;
        while j < frames.end {
            if self.gains[j] == 0.0 {
                j += 1;
                continue;
            }
            let run_start = j;
            while j < frames.end && self.gains[j] > 0.0 {
                j += 1;
            }
            audible |= self.render_run(run_start..j, head, step);
        }
        audible
    }

    #[expect(
        clippy::indexing_slicing,
        reason = "run 是当前块的非空子区间，每个输出声道和 gains 均为一个块"
    )]
    fn render_run(&mut self, run: std::ops::Range<usize>, head: Head, step: f64) -> bool {
        let block = self.timeline.block;
        let x0 = head.frac + run.start as f64 * step;
        let x1 = head.frac + (run.end - 1) as f64 * step;
        let first = head.int + x0.floor() as i64 - self.half as i64 + 1;
        let end = head.int + x1.floor() as i64 + self.half as i64 + 1;
        if first >= self.sound_end as i64 {
            return false;
        }
        let first = first as u64;
        let len = (end as u64 - first) as usize;
        self.fill_window(first, len);
        let outputs = self.matrix.outputs();
        self.interpolator.render(
            Planar {
                data: &self.window,
                stride: self.window_stride,
                channels: outputs,
            },
            (head.int - first as i64) as f64 + x0,
            step,
            PlanarMut {
                data: &mut self.out[run.start..],
                stride: block,
            },
            run.len(),
        );
        let gains = &self.gains[run.clone()];
        for channel in self.out.chunks_exact_mut(block) {
            for (y, &g) in channel[run.clone()].iter_mut().zip(gains) {
                *y *= g;
            }
        }
        true
    }

    #[expect(
        clippy::indexing_slicing,
        reason = "输入按环尾截断，输出窗口已按最大步长与插值核长度预分配"
    )]
    fn fill_window(&mut self, first: u64, len: usize) {
        let channels = self.info.format.channels();
        let mut done = 0;
        while done < len {
            let p = first + done as u64;
            let at = (p % self.cap) as usize;
            let mut n = (len - done).min(self.cap as usize - at);
            let input = |n: usize| &self.ring[at * channels..][..n * channels];
            let output = &mut self.window[done..];
            match &self.ramp {
                Some(ramp) if p < ramp.start => {
                    n = n.min((ramp.start - p) as usize);
                    ramp.from.apply(input(n), output, self.window_stride);
                }
                Some(ramp) if p < ramp.start + ramp.len => {
                    n = n.min((ramp.start + ramp.len - p) as usize);
                    let t = (p - ramp.start) as f32 / ramp.len as f32;
                    let dt = 1.0 / ramp.len as f32;
                    self.matrix.apply_ramp(
                        &ramp.from,
                        input(n),
                        output,
                        self.window_stride,
                        (t, dt),
                    );
                }
                _ => self.matrix.apply(input(n), output, self.window_stride),
            }
            done += n;
        }
    }

    fn retire(&mut self) {
        let Some(head) = self.head else {
            return;
        };
        let behind = head.int - self.half as i64;
        while self
            .holes
            .pop_front_if(|&mut (_, end)| (end as i64) < behind)
            .is_some()
        {}
        self.ramp.take_if(|r| ((r.start + r.len) as i64) < behind);
    }
}
