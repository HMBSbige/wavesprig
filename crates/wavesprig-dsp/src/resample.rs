//! Kaiser 窗 sinc 多相插值。核对准输入的小数位置，前后各需 half_len 帧。

use std::f64::consts::PI;
use std::sync::Arc;

use crate::planar_capacity;

const PASSBAND_HZ: f64 = 20_000.0;
/// 过渡带半宽的下限（占较低采样率的比例）；采样率低于约 44 kHz 时通带随之收窄。
const MIN_HALF_TRANSITION: f64 = 0.04;
const STOPBAND_DB: f64 = 140.0;
/// 截止频率为输入奈奎斯特频率时每输入样本的相位数；截止更低时核更平滑，按比例减少。
const PHASES_AT_NYQUIST: f64 = 512.0;
const MAX_HALF_LEN: usize = 1024;

/// 以较低采样率的奈奎斯特频率为截止频率，相邻相位线性插值。
#[derive(Debug)]
pub struct SincKernel {
    half: usize,
    phases: usize,
    // 第 p 行对应相位 p / phases，首个系数作用于 floor(x) - half + 1。
    table: Box<[f32]>,
}

impl SincKernel {
    pub fn new(input_rate: u32, output_rate: u32) -> Self {
        assert!(
            input_rate > 0 && output_rate > 0,
            "sample rates must be positive"
        );
        let input = f64::from(input_rate);
        let low = input.min(f64::from(output_rate));
        let cutoff = 0.5 * low / input;
        let half_transition_hz = (low / 2.0 - PASSBAND_HZ).max(MIN_HALF_TRANSITION * low);
        let transition = 2.0 * PI * 2.0 * half_transition_hz / input;
        // Kaiser 估算：阶数约为 (A - 7.95) / (2.285 Δω)。
        let order = (STOPBAND_DB - 7.95) / (2.285 * transition);
        let half = (order.ceil() as usize / 2 + 1).min(MAX_HALF_LEN);
        let phases = (PHASES_AT_NYQUIST * 2.0 * cutoff).ceil().max(1.0) as usize;
        let beta = 0.1102 * (STOPBAND_DB - 8.7);
        let i0_beta = bessel_i0(beta);
        let taps = 2 * half;
        let half_f = half as f64;

        let mut table = vec![0.0_f32; (phases + 1) * taps].into_boxed_slice();
        for (p, row) in table.chunks_exact_mut(taps).enumerate() {
            let frac = p as f64 / phases as f64;
            for (j, c) in row.iter_mut().enumerate() {
                let t = frac + half_f - 1.0 - j as f64;
                let r = t / half_f;
                let window = if r.abs() >= 1.0 {
                    0.0
                } else {
                    bessel_i0(beta * (1.0 - r * r).sqrt()) / i0_beta
                };
                *c = (2.0 * cutoff * sinc(2.0 * cutoff * t) * window) as f32;
            }
        }
        Self {
            half,
            phases,
            table,
        }
    }

    pub fn half_len(&self) -> usize {
        self.half
    }
}

/// 以 [`SincKernel`] 渲染的插值器，持有逐帧系数的暂存，渲染时不分配。
#[derive(Debug)]
pub struct Interpolator {
    kernel: Arc<SincKernel>,
    coefs: Box<[f32]>,
}

impl Interpolator {
    pub fn new(kernel: Arc<SincKernel>) -> Self {
        let coefs = vec![0.0; 2 * kernel.half].into_boxed_slice();
        Self { kernel, coefs }
    }

    /// 输出第 j 帧对应输入位置 start + j * step。
    pub fn render(
        &mut self,
        input: Planar<'_>,
        start: f64,
        step: f64,
        output: PlanarMut<'_>,
        frames: usize,
    ) {
        if frames == 0 || input.channels == 0 {
            return;
        }
        let PlanarMut { data, stride } = output;
        assert!(frames <= planar_capacity(data.len(), input.channels, stride));
        let kernel = &self.kernel;
        let taps = 2 * kernel.half;
        let phases = kernel.phases as f64;
        let available = planar_capacity(input.data.len(), input.channels, input.stride);
        let centers = kernel.half - 1..available.saturating_sub(kernel.half);
        #[expect(
            clippy::indexing_slicing,
            reason = "核表末尾有额外一行，输入窗口中心和输出帧数均已检查"
        )]
        for j in 0..frames {
            let x = start + j as f64 * step;
            let whole = x.floor();
            let scaled = (x - whole) * phases;
            let p = (scaled as usize).min(kernel.phases - 1);
            let frac = (scaled - p as f64) as f32;
            let rows = &kernel.table[p * taps..(p + 2) * taps];
            let (lo, hi) = rows.split_at(taps);
            for ((c, &a), &b) in self.coefs.iter_mut().zip(lo).zip(hi) {
                *c = a + frac * (b - a);
            }
            let center = whole as usize;
            assert!(
                whole >= 0.0 && centers.contains(&center),
                "interpolation window outside input"
            );
            let first = center - centers.start;
            for ch in 0..input.channels {
                let window = &input.data[ch * input.stride + first..][..taps];
                data[ch * stride + j] = dot(&self.coefs, window);
            }
        }
    }
}

/// 按声道分块的只读采样：声道 `c` 的第 `i` 帧位于 `data[c * stride + i]`。
#[derive(Clone, Copy, Debug)]
pub struct Planar<'a> {
    pub data: &'a [f32],
    pub stride: usize,
    pub channels: usize,
}

#[derive(Debug)]
pub struct PlanarMut<'a> {
    pub data: &'a mut [f32],
    pub stride: usize,
}

/// 8 路部分和便于向量化，同时减小 f32 累加误差。
fn dot(a: &[f32], b: &[f32]) -> f32 {
    let mut acc = [0.0_f32; 8];
    let (a8, a_rest) = a.as_chunks::<8>();
    let (b8, b_rest) = b.as_chunks::<8>();
    for (x, y) in a8.iter().zip(b8) {
        for ((sum, x), y) in acc.iter_mut().zip(x).zip(y) {
            *sum += x * y;
        }
    }
    let tail: f32 = a_rest.iter().zip(b_rest).map(|(x, y)| x * y).sum();
    acc.iter().sum::<f32>() + tail
}

/// 整数处精确为 0 或 1，使零相位行成为精确的单位冲激。
fn sinc(x: f64) -> f64 {
    if x == 0.0 {
        1.0
    } else if x.fract() == 0.0 {
        0.0
    } else {
        (PI * x).sin() / (PI * x)
    }
}

fn bessel_i0(x: f64) -> f64 {
    let quarter_sq = x * x / 4.0;
    let mut term = 1.0;
    let mut sum = 1.0;
    for k in 1..200 {
        term *= quarter_sq / f64::from(k * k);
        sum += term;
        if term < sum * 1e-17 {
            break;
        }
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 最小二乘拟合 `a·sin + b·cos + c` 后的（幅度，残差相对拟合信号的 dB）。
    fn fit(y: &[f32], w: f64) -> (f64, f64) {
        let mut m = [[0.0_f64; 3]; 3];
        let mut v = [0.0_f64; 3];
        let basis = |j: usize| [(w * j as f64).sin(), (w * j as f64).cos(), 1.0];
        for (j, &s) in y.iter().enumerate() {
            let b = basis(j);
            for r in 0..3 {
                for c in 0..3 {
                    m[r][c] += b[r] * b[c];
                }
                v[r] += b[r] * f64::from(s);
            }
        }
        let det = |m: &[[f64; 3]; 3]| {
            m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
                - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
                + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
        };
        let d = det(&m);
        let sol: [f64; 3] = std::array::from_fn(|k| {
            let mut mk = m;
            for r in 0..3 {
                mk[r][k] = v[r];
            }
            det(&mk) / d
        });
        let (mut err, mut sig) = (0.0, 0.0);
        for (j, &s) in y.iter().enumerate() {
            let b = basis(j);
            let model = sol[0] * b[0] + sol[1] * b[1] + sol[2];
            err += (f64::from(s) - model).powi(2);
            sig += model * model;
        }
        (sol[0].hypot(sol[1]), 10.0 * (err / sig).log10())
    }

    /// 以 `ppm` 偏离标称比率重采样 `tone` Hz 正弦，返回（增益 dB，THD+N dB）。
    fn measure(input_rate: u32, output_rate: u32, ppm: f64, tone: f64) -> (f64, f64) {
        let kernel = Arc::new(SincKernel::new(input_rate, output_rate));
        let half = kernel.half_len();
        let mut interpolator = Interpolator::new(kernel);
        let amplitude = 0.5;
        let w_in = 2.0 * PI * tone / f64::from(input_rate);
        let len = 120_000;
        let input: Vec<f32> = (0..len)
            .map(|k| (amplitude * (w_in * k as f64).sin()) as f32)
            .collect();
        let step = f64::from(input_rate) / f64::from(output_rate) * (1.0 + ppm * 1e-6);
        let frames = 9600;
        let mut output = vec![0.0; frames];
        interpolator.render(
            Planar {
                data: &input,
                stride: len,
                channels: 1,
            },
            half as f64 + 1234.567,
            step,
            PlanarMut {
                data: &mut output,
                stride: frames,
            },
            frames,
        );
        let (a, thdn) = fit(&output, w_in * step);
        (20.0 * (a / amplitude).log10(), thdn)
    }

    #[test]
    fn fine_ratio_at_48k_has_low_thd_n() {
        for ppm in [0.0, 100.0, -371.3, 1000.0, PI * 10.0] {
            let (gain, thdn) = measure(48_000, 48_000, ppm, 1000.0);
            assert!(thdn < -130.0, "{ppm} ppm: THD+N {thdn:.1} dB");
            assert!(gain.abs() < 1e-4, "{ppm} ppm: {gain} dB");
        }
    }

    #[test]
    fn passband_is_flat_to_20k_for_all_supported_rates() {
        let pairs = [
            (48_000, 48_000),
            (44_100, 48_000),
            (96_000, 48_000),
            (192_000, 48_000),
            (48_000, 44_100),
            (44_100, 96_000),
        ];
        for (input, output) in pairs {
            for tone in [20.0, 1000.0, 10_000.0, 20_000.0] {
                let (gain, thdn) = measure(input, output, 37.0, tone);
                assert!(gain.abs() < 0.001, "{input}->{output} {tone} Hz: {gain} dB");
                assert!(thdn < -115.0, "{input}->{output} {tone} Hz: {thdn:.1} dB");
            }
        }
    }

    #[test]
    fn rejects_out_of_band_input_when_downsampling() {
        // 96 kHz 中的 30 kHz 会混叠到 48 kHz 输出的 18 kHz。
        let kernel = Arc::new(SincKernel::new(96_000, 48_000));
        let half = kernel.half_len();
        let mut interpolator = Interpolator::new(kernel);
        let input: Vec<f32> = (0..40_000)
            .map(|k| (2.0 * PI * 30_000.0 * f64::from(k) / 96_000.0).sin() as f32)
            .collect();
        let mut output = vec![0.0; 4800];
        interpolator.render(
            Planar {
                data: &input,
                stride: input.len(),
                channels: 1,
            },
            half as f64 + 0.25,
            2.000_1,
            PlanarMut {
                data: &mut output,
                stride: 4800,
            },
            4800,
        );
        let peak = output.iter().fold(0.0_f32, |m, x| m.max(x.abs()));
        assert!(peak < 1e-6, "{peak}");
    }

    #[test]
    fn unit_step_on_integer_positions_is_bit_exact_copy() {
        let kernel = Arc::new(SincKernel::new(48_000, 48_000));
        let half = kernel.half_len();
        let mut interpolator = Interpolator::new(kernel);
        let input: Vec<f32> = (0..1000)
            .map(|k| ((k * 7919) % 1000) as f32 / 1000.0 - 0.5)
            .collect();
        let mut output = vec![0.0; 2 * 100];
        interpolator.render(
            Planar {
                data: &input,
                stride: 500,
                channels: 2,
            },
            half as f64 + 10.0,
            1.0,
            PlanarMut {
                data: &mut output,
                stride: 100,
            },
            100,
        );
        for j in 0..100 {
            assert_eq!(output[j].to_bits(), input[half + 10 + j].to_bits());
            assert_eq!(
                output[100 + j].to_bits(),
                input[500 + half + 10 + j].to_bits()
            );
        }
    }

    #[test]
    fn render_with_no_extra_padding() {
        let kernel = Arc::new(SincKernel::new(44_100, 48_000));
        let half = kernel.half_len();
        let mut interpolator = Interpolator::new(kernel);
        let len = 2 * half + (0.75_f64 + 479.0 * 0.918_75).floor() as usize;
        let input = vec![0.25; len];
        let mut output = vec![0.0; 480];
        interpolator.render(
            Planar {
                data: &input,
                stride: len,
                channels: 1,
            },
            half as f64 - 0.25,
            0.918_75,
            PlanarMut {
                data: &mut output,
                stride: 480,
            },
            480,
        );
        assert!(output.iter().all(|&x| (x - 0.25).abs() < 1e-6));
    }
}
