//! 多声道块按声道连续存放：block[c * frames + j]。处理阶段不分配。

mod gain;
mod limiter;
mod matrix;
mod meter;
mod resample;

pub use gain::SmoothedGain;
pub use limiter::{DEFAULT_CEILING_DB, Limiter};
pub use matrix::{ChannelMatrix, MixGains};
pub use meter::{ChannelLevel, LevelMeter};
pub use resample::{Interpolator, Planar, PlanarMut, SincKernel};

#[inline]
fn finite_or_zero(x: f32) -> f32 {
    if x.is_finite() { x } else { 0.0 }
}

pub fn db_to_gain(db: f32) -> f32 {
    10.0_f32.powf(db / 20.0)
}
