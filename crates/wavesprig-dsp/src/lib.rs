#![forbid(unsafe_code)]

//! 多声道块按声道连续存放：block[c * frames + j]。处理阶段不分配。

mod gain;
mod limiter;
mod matrix;
mod meter;
mod resample;

pub use gain::SmoothedGain;
pub use limiter::Limiter;
pub use matrix::{ChannelMatrix, MixGains};
pub use meter::{ChannelLevel, LevelMeter};
pub use resample::{Interpolator, Planar, PlanarMut, SincKernel};

// 视图可能从块中间开始，最后一个声道不足一个 stride。
fn planar_capacity(len: usize, channels: usize, stride: usize) -> usize {
    if channels == 1 {
        return len;
    }
    let last = (channels - 1).strict_mul(stride);
    len.saturating_sub(last).min(stride)
}

// 非有限采样只在混音链的入口（ChannelMatrix）和出口（Limiter）清零，中间各级不检查。
#[inline]
fn finite_or_zero(x: f32) -> f32 {
    if x.is_finite() { x } else { 0.0 }
}

pub fn db_to_gain(db: f32) -> f32 {
    10.0_f32.powf(db / 20.0)
}
