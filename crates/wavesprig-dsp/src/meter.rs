use crate::finite_or_zero;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ChannelLevel {
    pub peak: f32,
    pub rms: f32,
}

/// 累积自上次 [`LevelMeter::take`] 以来的电平；非有限采样按静音计。
#[derive(Clone, Debug)]
pub struct LevelMeter {
    channels: Box<[(f32, f64)]>,
    frames: u64,
}

impl LevelMeter {
    pub fn new(channels: usize) -> Self {
        Self {
            channels: vec![(0.0, 0.0); channels].into_boxed_slice(),
            frames: 0,
        }
    }

    pub fn channels(&self) -> usize {
        self.channels.len()
    }

    pub fn process_planar(&mut self, block: &[f32], frames: usize) {
        if frames == 0 {
            return;
        }
        for (channel, (peak, sum)) in block.chunks_exact(frames).zip(&mut self.channels) {
            for &x in channel {
                let x = finite_or_zero(x);
                *peak = peak.max(x.abs());
                *sum += f64::from(x).powi(2);
            }
        }
        self.frames += frames as u64;
    }

    /// 即使输出缓冲区较短，也清零所有声道。
    pub fn take(&mut self, levels: &mut [ChannelLevel]) {
        let frames = self.frames.max(1) as f64;
        for (level, &(peak, sum)) in levels.iter_mut().zip(&self.channels) {
            *level = ChannelLevel {
                peak,
                rms: (sum / frames).sqrt() as f32,
            };
        }
        self.channels.fill((0.0, 0.0));
        self.frames = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::FRAC_1_SQRT_2;

    #[test]
    fn short_output_resets_all_channels() {
        let mut meter = LevelMeter::new(2);
        meter.process_planar(&[f32::MAX, 1.0], 1);
        let mut first = [ChannelLevel::default()];
        meter.take(&mut first);
        assert_eq!(first[0].rms, f32::MAX);
        let mut levels = [ChannelLevel::default(); 2];
        meter.take(&mut levels);
        assert_eq!(levels, [ChannelLevel::default(); 2]);
    }

    #[test]
    fn sine_levels() {
        let mut meter = LevelMeter::new(2);
        let frames = 48_000;
        let mut block = vec![0.0; frames * 2];
        for j in 0..frames {
            block[j] = (std::f32::consts::TAU * 1000.0 * j as f32 / 48_000.0).sin();
            block[frames + j] = if j == 7 { f32::NAN } else { -0.25 };
        }
        meter.process_planar(&block, frames);
        let mut levels = [ChannelLevel::default(); 2];
        meter.take(&mut levels);
        assert!((levels[0].peak - 1.0).abs() < 1e-6);
        assert!((levels[0].rms - FRAC_1_SQRT_2).abs() < 1e-5);
        assert_eq!(levels[1].peak, 0.25);
    }
}
