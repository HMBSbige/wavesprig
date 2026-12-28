use std::collections::VecDeque;

use wavesprig_core::OutputLayout;

use crate::{ChannelMatrix, MixGains, finite_or_zero};

const LIMITER_LOOKAHEAD_SECONDS: f64 = 0.0015;
const RELEASE_SECONDS: f64 = 0.08;
// 释放尾部归位到 1，恢复逐位直通。
const SNAP: f64 = 1e-9;

/// 多声道共用增益。前瞻窗口的最小增益经指数释放、等长滑动平均后作用于延迟音频。
/// 布局与限幅设置不变时，峰值到达输出的平均窗口内每项都已受其约束。
#[derive(Debug)]
pub struct Limiter {
    channels: usize,
    lookahead: usize,
    ceiling: f32,
    enabled: bool,
    release: f64,
    delay: Box<[f32]>,
    // (帧号，所需增益)，按增益递增。
    queue: VecDeque<(u64, f32)>,
    frame: u64,
    envelope: f64,
    smooth: Box<[f64]>,
    pos: usize,
    smooth_sum: f64,
    smooth_reduced: usize,
}

impl Limiter {
    pub fn new(channels: usize, sample_rate: u32, ceiling: f32) -> Self {
        assert!(channels > 0, "channel count must be positive");
        let rate = f64::from(sample_rate);
        let lookahead = ((LIMITER_LOOKAHEAD_SECONDS * rate).round() as usize).max(1);
        Self {
            channels,
            lookahead,
            ceiling: sanitize_ceiling(ceiling),
            enabled: true,
            release: (-1.0 / (RELEASE_SECONDS * rate)).exp(),
            delay: vec![0.0; lookahead.strict_mul(channels)].into_boxed_slice(),
            queue: VecDeque::with_capacity(lookahead + 1),
            frame: 0,
            envelope: 1.0,
            smooth: vec![1.0; lookahead].into_boxed_slice(),
            pos: 0,
            smooth_sum: lookahead as f64,
            smooth_reduced: 0,
        }
    }

    /// 固定延迟（帧）。关闭限幅时延迟不变，切换不改变时间戳。
    pub fn latency(&self) -> usize {
        self.lookahead
    }

    /// 线性上限，非有限值或非正值按 1 处理。
    pub fn set_ceiling(&mut self, ceiling: f32) {
        self.ceiling = sanitize_ceiling(ceiling);
    }

    /// 关闭时已有衰减照常释放。
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    /// 重映射前瞻窗口中的音频，不重置延迟、包络或平滑增益。
    pub fn set_layout(&mut self, from: OutputLayout, to: OutputLayout, gains: &MixGains) {
        assert_eq!(self.channels, from.channels());
        let matrix = ChannelMatrix::for_channels(self.channels, from.mask(), to, gains);
        let mut delay = vec![0.0; self.lookahead * to.channels()];
        for (source, target) in self
            .delay
            .chunks_exact(self.channels)
            .zip(delay.chunks_exact_mut(to.channels()))
        {
            matrix.apply(source, target, 1);
            // 折叠有限采样也可能溢出，延迟缓冲仍保持与输入相同的有限值约束。
            for sample in target {
                *sample = finite_or_zero(*sample);
            }
        }
        self.delay = delay.into_boxed_slice();
        self.channels = to.channels();
    }

    /// 跳帧时丢弃延迟采样，保留固定延迟与增益平滑状态。
    pub fn clear_delay(&mut self) {
        self.delay.fill(0.0);
    }

    pub fn process(&mut self, block: &mut [f32], frames: usize) {
        assert_eq!(
            block.len(),
            frames.strict_mul(self.channels),
            "block size does not match channel count"
        );
        #[expect(
            clippy::indexing_slicing,
            reason = "已核对块长，延迟槽位 pos 始终小于 lookahead"
        )]
        for j in 0..frames {
            let mut incoming = 0.0_f32;
            let mut outgoing = 0.0_f32;
            let slot = &mut self.delay[self.pos * self.channels..][..self.channels];
            for (c, delayed) in slot.iter_mut().enumerate() {
                let sample = &mut block[c * frames + j];
                let x = finite_or_zero(*sample);
                *sample = std::mem::replace(delayed, x);
                incoming = incoming.max(x.abs());
                outgoing = outgoing.max(sample.abs());
            }
            let required = if self.enabled && incoming > self.ceiling {
                self.ceiling / incoming
            } else {
                1.0
            };
            let mut gain = self.next_gain(required);
            // 布局、开关或上限变化后，旧窗口的增益可能不足。保持联动，钳位只消除舍入误差。
            if self.enabled && outgoing * gain > self.ceiling {
                gain = self.ceiling / outgoing;
            }
            if gain < 1.0 {
                for x in block[j..].iter_mut().step_by(frames) {
                    *x *= gain;
                    if self.enabled {
                        *x = x.clamp(-self.ceiling, self.ceiling);
                    }
                }
            }
            self.pos = (self.pos + 1) % self.lookahead;
        }
    }

    #[expect(
        clippy::indexing_slicing,
        reason = "读取队首前已入队，pos 对非零的 smooth 长度取余"
    )]
    fn next_gain(&mut self, required: f32) -> f32 {
        // 先移除过期帧，保证即使增益严格递增也只需 lookahead + 1 个位置。
        let oldest = self.frame.saturating_sub(self.lookahead as u64);
        self.queue.pop_front_if(|(frame, _)| *frame < oldest);
        while self
            .queue
            .pop_back_if(|(_, gain)| *gain >= required)
            .is_some()
        {}
        self.queue.push_back((self.frame, required));
        self.frame += 1;
        let held = f64::from(self.queue[0].1);

        let released = 1.0 - (1.0 - self.envelope) * self.release;
        self.envelope = if held < released {
            held
        } else if 1.0 - released < SNAP {
            1.0
        } else {
            released
        };

        let old = std::mem::replace(&mut self.smooth[self.pos], self.envelope);
        self.smooth_reduced =
            self.smooth_reduced + usize::from(self.envelope < 1.0) - usize::from(old < 1.0);
        if self.smooth_reduced == 0 {
            self.smooth_sum = self.lookahead as f64;
            1.0
        } else {
            self.smooth_sum += self.envelope - old;
            (self.smooth_sum / self.lookahead as f64) as f32
        }
    }
}

fn sanitize_ceiling(ceiling: f32) -> f32 {
    if ceiling.is_finite() && ceiling > 0.0 {
        ceiling
    } else {
        1.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db_to_gain;

    fn noise(len: usize, amplitude: f32, seed: u32) -> Vec<f32> {
        let mut state = seed;
        (0..len)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state as f32 / u32::MAX as f32 * 2.0 - 1.0) * amplitude
            })
            .collect()
    }

    #[test]
    fn untriggered_is_exact_delay() {
        let ceiling = db_to_gain(-1.0);
        let mut limiter = Limiter::new(2, 48_000, ceiling);
        let d = limiter.latency();
        assert_eq!(d, 72);
        let frames = 480;
        let input = noise(frames * 2 * 10, ceiling, 1);
        let mut output = input.clone();
        for block in output.chunks_exact_mut(frames * 2) {
            limiter.process(block, frames);
        }
        let at = |data: &[f32], c: usize, j: usize| {
            data[(j / frames) * frames * 2 + c * frames + j % frames]
        };
        for j in d..frames * 10 {
            for c in 0..2 {
                assert_eq!(at(&output, c, j).to_bits(), at(&input, c, j - d).to_bits());
            }
        }
    }

    #[test]
    fn linked_peaks_never_exceed_ceiling_and_recover() {
        let ceiling = db_to_gain(-1.0);
        let mut limiter = Limiter::new(2, 48_000, ceiling);
        let frames = 4800;
        let mut block = vec![0.0; frames * 2];
        for j in 0..frames {
            let t = j as f32 / 48_000.0;
            block[j] = 2.0 * (std::f32::consts::TAU * 100.0 * t).sin();
            block[frames + j] = 0.1;
        }
        limiter.process(&mut block, frames);
        assert!(block.iter().all(|x| x.abs() <= ceiling));
        let quiet_min = block[frames + 1000..]
            .iter()
            .fold(1.0_f32, |m, x| m.min(*x));
        assert!(quiet_min < 0.1 * 0.6, "{quiet_min}");
        let mut silence = vec![0.25; 96_000 * 2];
        limiter.process(&mut silence, 96_000);
        assert_eq!(silence[96_000 - 1], 0.25);
    }

    #[test]
    fn falling_peaks_leave_the_window_in_order() {
        let mut limiter = Limiter::new(2, 48_000, 1.0);
        let frames = limiter.latency() * 4;
        let mut block = vec![1.0; frames * 2];
        for (j, sample) in block[..frames].iter_mut().enumerate() {
            *sample = 4.0 - j as f32 / 1024.0;
        }
        limiter.process(&mut block, frames);
        let gain = &block[frames + limiter.latency()..];
        assert!((gain[0] - 0.25).abs() < 1e-6);
        let d = limiter.latency();
        // 衰减缓慢减弱，释放速度不构成限制，第二个窗口应取第 1..=d 帧的平均增益。
        let expected = (1..=d)
            .map(|j| 1.0 / (4.0 - j as f64 / 1024.0))
            .sum::<f64>()
            / d as f64;
        assert!(
            (gain[d] - expected as f32).abs() < 1e-6,
            "{} vs {expected}",
            gain[d]
        );
    }

    #[test]
    fn single_spike_is_caught_by_smooth_lookahead_ramp() {
        let mut limiter = Limiter::new(1, 48_000, 0.5);
        let d = limiter.latency();
        let mut block = vec![0.4; 1000];
        block[500] = 4.0;
        limiter.process(&mut block, 1000);
        assert_eq!(block[500 + d], 0.5);
        assert!(block.iter().all(|x| x.abs() <= 0.5));
        let ramp = &block[499..500 + d];
        assert_eq!(ramp[0], 0.4);
        assert!(ramp.array_windows().all(|[a, b]| b < a && a - b < 0.01));
        assert!((block[500 + d / 2] - 0.4 * (37.0 * 0.125 + 35.0) / 72.0).abs() < 1e-6);
    }

    #[test]
    fn non_finite_input_is_silence_and_keeps_state_clean() {
        let mut limiter = Limiter::new(1, 48_000, 0.9);
        let mut block = vec![f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.5];
        limiter.process(&mut block, 4);
        let mut tail = vec![0.5; 200];
        limiter.process(&mut tail, 200);
        let start = limiter.latency() - 4;
        assert_eq!(&tail[start..start + 4], &[0.0, 0.0, 0.0, 0.5]);
        for &sample in &tail[start + 4..] {
            assert_eq!(sample, 0.5);
        }
    }

    #[test]
    fn clearing_and_remapping_keep_the_gain_ramp() {
        let from = OutputLayout::Surround51;
        let mut reference = Limiter::new(2, 48_000, 0.5);
        let mut remapped = Limiter::new(from.channels(), 48_000, 0.5);
        let mut cleared = Limiter::new(2, 48_000, 0.5);
        let d = reference.latency();
        let n = d + 1;
        let mut stereo = vec![0.4; n * 2];
        stereo[d] = 4.0;
        let mut surround = vec![0.0; n * from.channels()];
        surround[..stereo.len()].copy_from_slice(&stereo);
        cleared.process(&mut stereo.clone(), n);
        reference.process(&mut stereo, n);
        remapped.process(&mut surround, n);
        remapped.set_layout(from, OutputLayout::Stereo, &MixGains::default());
        cleared.clear_delay();

        let output = |limiter: &mut Limiter| {
            assert_eq!(limiter.latency(), d);
            let mut block = vec![0.25; 4 * d];
            limiter.process(&mut block, 2 * d);
            block
        };
        let mut expected = output(&mut reference);
        assert!(expected[..d - 1].array_windows().all(|[a, b]| b < a));
        assert_eq!(expected[d - 1], 0.5);
        assert_eq!(output(&mut remapped), expected);
        for channel in expected.chunks_exact_mut(2 * d) {
            channel[..d].fill(0.0);
        }
        assert_eq!(output(&mut cleared), expected);
    }

    #[test]
    fn disabling_releases_smoothly() {
        let mut limiter = Limiter::new(1, 48_000, 0.5);
        let mut loud = vec![1.0; 4800];
        limiter.process(&mut loud, 4800);
        assert!((loud[4799] - 0.5).abs() < 1e-6);
        limiter.set_enabled(false);
        let mut more = vec![1.0; 96_000];
        limiter.process(&mut more, 96_000);
        let steps: f32 = more
            .array_windows()
            .map(|[a, b]| (b - a).abs())
            .fold(0.0, f32::max);
        assert!(steps < 1e-3, "{steps}");
        assert!(more[479] > 0.5 && more[479] < 1.0);
        assert_eq!(more[95_999], 1.0);
    }

    #[test]
    fn enabling_or_lowering_ceiling_keeps_delayed_channels_linked() {
        for (enabled, ceiling) in [(false, 0.5), (true, 1.0)] {
            let mut limiter = Limiter::new(2, 48_000, ceiling);
            let d = limiter.latency();
            limiter.set_enabled(enabled);
            let mut block = vec![1.0; d * 2];
            block[d..].fill(-0.25);
            limiter.process(&mut block, d);
            assert!(block.iter().all(|&x| x == 0.0));

            limiter.set_enabled(true);
            limiter.set_ceiling(0.5);
            block.fill(0.0);
            limiter.process(&mut block, d);
            assert_eq!(limiter.latency(), d);
            assert_eq!(&block[..d], vec![0.5; d]);
            assert_eq!(&block[d..], vec![-0.125; d]);
        }
    }

    #[test]
    fn folding_surround_limits_the_delayed_stereo_pair_together() {
        let from = OutputLayout::Surround51;
        let gains = MixGains::default();
        let mut limiter = Limiter::new(from.channels(), 48_000, 1.0);
        let d = limiter.latency();
        let mut input = vec![0.0; d * from.channels()];
        input[..d].fill(0.8);
        input[d..2 * d].fill(0.1);
        input[2 * d..3 * d].fill(0.8);
        limiter.process(&mut input, d);
        limiter.set_layout(from, OutputLayout::Stereo, &gains);

        // 折叠后只有左声道超限，右声道仍须按相同比例衰减。
        let mut output = vec![0.0; d * 2];
        limiter.process(&mut output, d);
        let center = 0.8 * gains.center;
        let right = (0.1 + center) / (0.8 + center);
        assert!(
            output[..d]
                .iter()
                .all(|&x| (1.0 - x).abs() < 1e-6 && x <= 1.0)
        );
        assert!(output[d..].iter().all(|&x| (x - right).abs() < 1e-6));
    }

    #[test]
    fn folding_overflow_silences_only_the_affected_channel() {
        let from = OutputLayout::Surround51;
        let mut limiter = Limiter::new(from.channels(), 48_000, 1.0);
        limiter.set_enabled(false);
        let d = limiter.latency();
        let mut input = vec![0.0; d * from.channels()];
        input[0] = f32::MAX;
        input[2 * d] = f32::MAX;
        limiter.process(&mut input, d);
        limiter.set_layout(from, OutputLayout::Stereo, &MixGains::default());
        let mut output = [0.0; 2];
        limiter.process(&mut output, 1);
        assert_eq!(output[0], 0.0);
        assert!(output[1].is_finite() && output[1] > 0.0);
    }
}
