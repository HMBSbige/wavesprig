use crate::finite_or_zero;

/// 在固定帧数内线性过渡，末帧直接取目标值以免累积误差。
#[derive(Clone, Debug)]
pub struct SmoothedGain {
    current: f32,
    target: f32,
    step: f32,
    remaining: usize,
    ramp: usize,
}

impl SmoothedGain {
    pub fn new(initial: f32, ramp_frames: usize) -> Self {
        let initial = sanitize(initial);
        Self {
            current: initial,
            target: initial,
            step: 0.0,
            remaining: 0,
            ramp: ramp_frames.max(1),
        }
    }

    pub fn set_target(&mut self, target: f32) {
        let target = sanitize(target);
        #[expect(
            clippy::float_cmp,
            reason = "目标不变时不得重启过渡，任何可表示的变化都需生效"
        )]
        if target != self.target {
            self.target = target;
            self.remaining = self.ramp;
            self.step = (target - self.current) / self.ramp as f32;
        }
    }

    pub fn apply(&mut self, block: &mut [f32], frames: usize) {
        if frames == 0 {
            return;
        }
        let ramped = self.remaining.min(frames);
        let gain_at = |elapsed: usize| {
            if elapsed >= self.remaining {
                self.target
            } else {
                self.current + self.step * elapsed as f32
            }
        };
        for channel in block.chunks_exact_mut(frames) {
            let (ramp, steady) = channel.split_at_mut(ramped);
            for (j, x) in ramp.iter_mut().enumerate() {
                *x = finite_or_zero(*x) * gain_at(j + 1);
            }
            for x in steady {
                *x = finite_or_zero(*x) * self.target;
            }
        }
        self.current = gain_at(ramped);
        self.remaining -= ramped;
    }
}

fn sanitize(gain: f32) -> f32 {
    finite_or_zero(gain).max(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unity_is_bit_exact() {
        let mut gain = SmoothedGain::new(1.0, 64);
        let mut block = [0.123_456_7, -0.987_654_3, 1e-30, 3.0];
        let copy = block;
        gain.apply(&mut block, 2);
        assert_eq!(block.map(f32::to_bits), copy.map(f32::to_bits));
    }

    #[test]
    fn ramps_linearly_across_blocks_and_lands_on_target() {
        let mut gain = SmoothedGain::new(1.0, 10);
        gain.set_target(0.0);
        let mut first = [1.0; 2 * 4];
        gain.apply(&mut first, 4);
        let expected = [0.9, 0.8, 0.7, 0.6];
        assert!(
            first[..4]
                .iter()
                .zip(expected)
                .all(|(a, b)| (a - b).abs() < 1e-6)
        );
        assert_eq!(&first[4..], &first[..4]);
        let mut second = [1.0; 8];
        gain.apply(&mut second, 8);
        assert!((second[0] - 0.5).abs() < 1e-6);
        assert_eq!(&second[5..], &[0.0, 0.0, 0.0]);
    }

    #[test]
    fn retarget_mid_ramp_continues_from_current() {
        let mut gain = SmoothedGain::new(0.0, 4);
        gain.set_target(1.0);
        let mut block = [1.0; 2];
        gain.apply(&mut block, 2);
        assert_eq!(block, [0.25, 0.5]);
        gain.set_target(0.0);
        let mut block = [1.0; 4];
        gain.apply(&mut block, 4);
        assert_eq!(block, [0.375, 0.25, 0.125, 0.0]);
    }

    #[test]
    fn non_finite_samples_and_targets_are_silence() {
        let mut gain = SmoothedGain::new(f32::NAN, 4);
        let mut sample = [1.0];
        gain.apply(&mut sample, 1);
        assert_eq!(sample, [0.0]);
        gain = SmoothedGain::new(1.0, 4);
        let mut block = [f32::INFINITY, f32::NAN, 0.5];
        gain.apply(&mut block, 3);
        assert_eq!(block, [0.0, 0.0, 0.5]);
    }
}
