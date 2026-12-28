use std::f32::consts::FRAC_1_SQRT_2;

use wavesprig_core::{ChannelMask, OutputLayout, StreamFormat};

use crate::{finite_or_zero, planar_capacity};

/// 仅折叠目标中缺失的位置，其余直通。默认系数取 ITU-R BS.775，LFE 不混入。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MixGains {
    pub center: f32,
    pub surround: f32,
    pub lfe: f32,
}

impl Default for MixGains {
    fn default() -> Self {
        Self {
            center: FRAC_1_SQRT_2,
            surround: FRAC_1_SQRT_2,
            lfe: 0.0,
        }
    }
}

const HEIGHT: f32 = FRAC_1_SQRT_2;

/// 按输出声道分行，忽略源掩码未指定位置的声道。
#[derive(Clone, Debug, PartialEq)]
pub struct ChannelMatrix {
    inputs: usize,
    outputs: usize,
    coefs: Box<[f32]>,
    identity: bool,
}

impl ChannelMatrix {
    pub fn new(source: StreamFormat, target: OutputLayout, gains: &MixGains) -> Self {
        Self::for_channels(source.channels(), source.mask(), target, gains)
    }

    pub(crate) fn for_channels(
        inputs: usize,
        source_mask: ChannelMask,
        target: OutputLayout,
        gains: &MixGains,
    ) -> Self {
        let target_mask = target.mask();
        let outputs = target_mask.count();
        let mut coefs = vec![0.0; outputs * inputs].into_boxed_slice();
        #[expect(
            clippy::indexing_slicing,
            reason = "行号来自目标掩码，源掩码的位置数不超过输入声道数"
        )]
        for (input, position) in source_mask.iter().enumerate() {
            route(
                position,
                1.0,
                source_mask,
                target_mask,
                gains,
                &mut |row, gain| {
                    coefs[row * inputs + input] += gain;
                },
            );
        }
        let identity = source_mask == target_mask && inputs == outputs;
        Self {
            inputs,
            outputs,
            coefs,
            identity,
        }
    }

    pub fn outputs(&self) -> usize {
        self.outputs
    }

    /// 原地保存从 `from` 到当前矩阵的插值系数，不分配。
    pub fn interpolate_from(&mut self, from: &Self, progress: f32) {
        assert_eq!(
            (from.inputs, from.outputs),
            (self.inputs, self.outputs),
            "matrices in a transition must have the same size"
        );
        let t = progress.clamp(0.0, 1.0);
        for (b, &a) in self.coefs.iter_mut().zip(from.coefs.iter()) {
            *b = a + (*b - a) * t;
        }
        self.identity &= from.identity;
    }

    /// 交错输入转为分声道输出，相邻声道起点相距 stride 个采样。
    #[expect(clippy::indexing_slicing, reason = "声道和帧号均在已检查的输出容量内")]
    pub fn apply(&self, input: &[f32], output: &mut [f32], stride: usize) {
        let frames = input.len() / self.inputs;
        assert!(frames <= planar_capacity(output.len(), self.outputs, stride));
        if self.identity {
            for (j, frame) in input.chunks_exact(self.inputs).enumerate() {
                for (o, &x) in frame.iter().enumerate() {
                    output[o * stride + j] = finite_or_zero(x);
                }
            }
            return;
        }
        for (o, row) in self.coefs.chunks_exact(self.inputs).enumerate() {
            let out = &mut output[o * stride..][..frames];
            for (y, frame) in out.iter_mut().zip(input.chunks_exact(self.inputs)) {
                *y = row
                    .iter()
                    .zip(frame)
                    .map(|(&c, &x)| c * finite_or_zero(x))
                    .sum();
            }
        }
    }

    /// 第 j 帧按 clamp(first + j * step, 0, 1) 插值，避免切换爆音。
    pub fn apply_ramp(
        &self,
        from: &Self,
        input: &[f32],
        output: &mut [f32],
        stride: usize,
        (first, step): (f32, f32),
    ) {
        assert_eq!(
            (from.inputs, from.outputs),
            (self.inputs, self.outputs),
            "matrices in a transition must have the same size"
        );
        let frames = input.len() / self.inputs;
        assert!(frames <= planar_capacity(output.len(), self.outputs, stride));
        let rows = from
            .coefs
            .chunks_exact(self.inputs)
            .zip(self.coefs.chunks_exact(self.inputs));
        #[expect(
            clippy::indexing_slicing,
            reason = "每行对应一个输出声道，已核对矩阵维度和输出容量"
        )]
        for (j, frame) in input.chunks_exact(self.inputs).enumerate() {
            let t = (first + j as f32 * step).clamp(0.0, 1.0);
            for (o, (a, b)) in rows.clone().enumerate() {
                output[o * stride + j] = frame
                    .iter()
                    .zip(a.iter().zip(b))
                    .map(|(&x, (&a, &b))| (a + (b - a) * t) * finite_or_zero(x))
                    .sum();
            }
        }
    }
}

// 所有布局都包含左右前置，递归折叠必有终点。
fn route(
    position: ChannelMask,
    gain: f32,
    source: ChannelMask,
    target: ChannelMask,
    gains: &MixGains,
    emit: &mut impl FnMut(usize, f32),
) {
    type M = ChannelMask;

    if gain == 0.0 {
        return;
    }
    if let Some(row) = target.index_of(position) {
        emit(row, gain);
        return;
    }
    let mut to =
        |next: ChannelMask, factor: f32| route(next, gain * factor, source, target, gains, emit);
    // 目标位置已有直通信号时，仅将并入的环绕衰减 3 dB。
    let merge = |other: ChannelMask| {
        if source.contains(other) {
            FRAC_1_SQRT_2
        } else {
            1.0
        }
    };
    match position {
        M::FRONT_CENTER => {
            to(M::FRONT_LEFT, gains.center);
            to(M::FRONT_RIGHT, gains.center);
        }
        M::LOW_FREQUENCY => {
            to(M::FRONT_LEFT, gains.lfe);
            to(M::FRONT_RIGHT, gains.lfe);
        }
        M::FRONT_LEFT_OF_CENTER => to(M::FRONT_LEFT, 1.0),
        M::FRONT_RIGHT_OF_CENTER => to(M::FRONT_RIGHT, 1.0),
        M::BACK_LEFT | M::BACK_RIGHT | M::SIDE_LEFT | M::SIDE_RIGHT => {
            let left = matches!(position, M::BACK_LEFT | M::SIDE_LEFT);
            let back = matches!(position, M::BACK_LEFT | M::BACK_RIGHT);
            let (side, rear, front) = if left {
                (M::SIDE_LEFT, M::BACK_LEFT, M::FRONT_LEFT)
            } else {
                (M::SIDE_RIGHT, M::BACK_RIGHT, M::FRONT_RIGHT)
            };
            let partner = if back { side } else { rear };
            if target.contains(partner) {
                to(partner, merge(partner));
            } else {
                to(front, gains.surround);
            }
        }
        M::BACK_CENTER => {
            let pair = [(M::BACK_LEFT, M::BACK_RIGHT), (M::SIDE_LEFT, M::SIDE_RIGHT)]
                .into_iter()
                .find(|&(l, r)| target.contains(l | r));
            if let Some((l, r)) = pair {
                to(l, FRAC_1_SQRT_2);
                to(r, FRAC_1_SQRT_2);
            } else {
                to(M::FRONT_LEFT, gains.surround * FRAC_1_SQRT_2);
                to(M::FRONT_RIGHT, gains.surround * FRAC_1_SQRT_2);
            }
        }
        M::TOP_FRONT_LEFT => to(M::FRONT_LEFT, HEIGHT),
        M::TOP_FRONT_RIGHT => to(M::FRONT_RIGHT, HEIGHT),
        M::TOP_FRONT_CENTER => to(M::FRONT_CENTER, HEIGHT),
        M::TOP_BACK_LEFT => to(M::BACK_LEFT, HEIGHT),
        M::TOP_BACK_RIGHT => to(M::BACK_RIGHT, HEIGHT),
        M::TOP_BACK_CENTER => to(M::BACK_CENTER, HEIGHT),
        // 正上方均分到前后四个水平声道，合计功率 -3 dB。
        M::TOP_CENTER => {
            for next in [M::FRONT_LEFT, M::FRONT_RIGHT, M::BACK_LEFT, M::BACK_RIGHT] {
                to(next, 0.5 * HEIGHT);
            }
        }
        _ => unreachable!("single defined position: {position:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn format(channels: usize, mask: ChannelMask) -> StreamFormat {
        StreamFormat::new(48_000, channels, mask).unwrap()
    }

    fn response(m: &ChannelMatrix, output: usize, input: usize) -> f32 {
        let mut frame = vec![0.0; m.inputs];
        frame[input] = 1.0;
        let mut out = vec![0.0; m.outputs()];
        m.apply(&frame, &mut out, 1);
        out[output]
    }

    fn matrix(channels: usize, mask: ChannelMask, target: OutputLayout) -> ChannelMatrix {
        ChannelMatrix::new(format(channels, mask), target, &MixGains::default())
    }

    #[test]
    fn same_layout_is_exact_identity() {
        for layout in [
            OutputLayout::Stereo,
            OutputLayout::Surround51,
            OutputLayout::Surround71,
        ] {
            let m = matrix(layout.channels(), layout.mask(), layout);
            let n = layout.channels();
            let input: Vec<f32> = (0..n * 3).map(|i| 0.1 + i as f32 * 0.013_7).collect();
            let mut output = vec![0.0; n * 3];
            m.apply(&input, &mut output, 3);
            for j in 0..3 {
                for c in 0..n {
                    assert_eq!(output[c * 3 + j].to_bits(), input[j * n + c].to_bits());
                }
            }
        }
    }

    #[test]
    fn surround_to_stereo_uses_itu_defaults() {
        let m = matrix(8, ChannelMask::SURROUND_7_1, OutputLayout::Stereo);
        let h = FRAC_1_SQRT_2;
        // FL FR FC LFE BL BR SL SR
        let left = [1.0, 0.0, h, 0.0, h, 0.0, h, 0.0];
        let right = [0.0, 1.0, h, 0.0, 0.0, h, 0.0, h];
        for i in 0..8 {
            assert_eq!(response(&m, 0, i), left[i], "L <- {i}");
            assert_eq!(response(&m, 1, i), right[i], "R <- {i}");
        }
    }

    #[test]
    fn back_and_side_merge_into_51_side() {
        let h = FRAC_1_SQRT_2;
        let m = matrix(8, ChannelMask::SURROUND_7_1, OutputLayout::Surround51);
        assert_eq!(response(&m, 4, 4), h);
        assert_eq!(response(&m, 4, 6), 1.0);
        assert_eq!(response(&m, 5, 5), h);
        assert_eq!(response(&m, 5, 7), 1.0);
        assert_eq!(response(&m, 3, 3), 1.0, "LFE 直通");
        let m = matrix(6, ChannelMask::SURROUND_5_1, OutputLayout::Surround51);
        assert_eq!(response(&m, 4, 4), 1.0);
        assert_eq!(response(&m, 5, 5), 1.0);
        let m = matrix(6, ChannelMask::SURROUND_5_1_SIDE, OutputLayout::Surround71);
        assert_eq!(response(&m, 6, 4), 1.0);
        assert_eq!(response(&m, 4, 4), 0.0);
    }

    #[test]
    fn mono_folds_to_both_sides() {
        let m = matrix(1, ChannelMask::EMPTY, OutputLayout::Stereo);
        assert_eq!(response(&m, 0, 0), FRAC_1_SQRT_2);
        assert_eq!(response(&m, 1, 0), FRAC_1_SQRT_2);
        let m = matrix(1, ChannelMask::EMPTY, OutputLayout::Surround51);
        assert_eq!(response(&m, 2, 0), 1.0);
    }

    #[test]
    fn heights_and_back_center_fold() {
        let mask = ChannelMask::STEREO
            | ChannelMask::BACK_CENTER
            | ChannelMask::TOP_FRONT_LEFT
            | ChannelMask::TOP_CENTER;
        let m = matrix(5, mask, OutputLayout::Stereo);
        let h = FRAC_1_SQRT_2;
        assert_eq!(response(&m, 0, 2), h * h, "BC");
        assert_eq!(response(&m, 0, 4), h, "TFL");
        assert_eq!(response(&m, 1, 4), 0.0);
        // TC：前左 0.5h，后左经环绕再 -3 dB。
        assert!((response(&m, 0, 3) - (0.5 * h + 0.5 * h * h)).abs() < 1e-7);
        let m = matrix(5, mask, OutputLayout::Surround71);
        assert_eq!(response(&m, 4, 2), h, "BC → BL");
    }

    #[test]
    fn gains_scale_folds_and_lfe_is_optional() {
        let gains = MixGains {
            center: 0.5,
            surround: 0.25,
            lfe: 0.3,
        };
        let m = ChannelMatrix::new(
            format(6, ChannelMask::SURROUND_5_1),
            OutputLayout::Stereo,
            &gains,
        );
        assert_eq!(response(&m, 0, 2), 0.5);
        assert_eq!(response(&m, 0, 3), 0.3);
        assert_eq!(response(&m, 0, 4), 0.25);
        let m = matrix(6, ChannelMask::SURROUND_5_1, OutputLayout::Stereo);
        assert_eq!(response(&m, 0, 3), 0.0, "LFE 默认不混入");
    }

    #[test]
    fn unpositioned_channels_and_non_finite_input_are_silent() {
        let m = matrix(4, ChannelMask::STEREO, OutputLayout::Stereo);
        let input = [0.5, f32::NAN, 1.0, 1.0];
        let mut output = [9.0; 2];
        m.apply(&input, &mut output, 1);
        assert_eq!(output, [0.5, 0.0]);
    }

    #[test]
    fn ramp_interpolates_coefficients_per_frame() {
        let from = matrix(6, ChannelMask::SURROUND_5_1, OutputLayout::Stereo);
        let to = ChannelMatrix::new(
            format(6, ChannelMask::SURROUND_5_1),
            OutputLayout::Stereo,
            &MixGains {
                center: 0.0,
                ..MixGains::default()
            },
        );
        let frame = [0.0, 0.0, 1.0, 0.0, 0.0, 0.0];
        let input = frame.repeat(3);
        let mut output = [0.0; 6];
        to.apply_ramp(&from, &input, &mut output, 3, (0.0, 0.5));
        assert_eq!(&output[..3], &[FRAC_1_SQRT_2, FRAC_1_SQRT_2 / 2.0, 0.0]);
        assert_eq!(&output[..3], &output[3..]);

        let mut current = to;
        current.interpolate_from(&from, 1.0);
        let mut output = [0.0; 2];
        current.apply(&frame, &mut output, 1);
        assert_eq!(output, [0.0; 2]);
    }

    #[test]
    fn interpolating_toward_identity_applies_the_intermediate_coefficients() {
        let from = matrix(2, ChannelMask::MONO, OutputLayout::Stereo);
        let mut current = matrix(2, ChannelMask::STEREO, OutputLayout::Stereo);
        current.interpolate_from(&from, 0.5);
        let mut output = [0.0; 2];
        current.apply(&[0.0, 1.0], &mut output, 1);
        assert_eq!(output, [0.0, 0.5]);
    }
}
