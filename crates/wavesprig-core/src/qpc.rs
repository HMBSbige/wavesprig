use std::{num::NonZeroU64, time::Duration};

/// `QueryPerformanceCounter` 的刻度值，可表示时刻或间隔。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Qpc(u64);

/// `QueryPerformanceFrequency`：每秒刻度数，开机后不变。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct QpcFrequency(NonZeroU64);

const NANOS_PER_SECOND: u64 = 1_000_000_000;

impl Qpc {
    pub const fn from_ticks(ticks: u64) -> Self {
        Self(ticks)
    }

    pub const fn ticks(self) -> u64 {
        self.0
    }

    #[must_use]
    pub const fn saturating_sub(self, earlier: Self) -> Self {
        Self(self.0.saturating_sub(earlier.0))
    }

    /// 换算向下取整，溢出时饱和。
    pub fn from_rate(count: u64, frequency: QpcFrequency, per_second: u64) -> Self {
        Self(mul_div(count, frequency.hz(), per_second))
    }

    pub fn as_nanos(self, frequency: QpcFrequency) -> u64 {
        mul_div(self.0, NANOS_PER_SECOND, frequency.hz())
    }

    pub fn from_duration(duration: Duration, frequency: QpcFrequency) -> Self {
        Self::from_rate(duration.as_nanos() as u64, frequency, NANOS_PER_SECOND)
    }

    pub fn as_duration(self, frequency: QpcFrequency) -> Duration {
        Duration::from_nanos(self.as_nanos(frequency))
    }
}

impl QpcFrequency {
    pub const fn new(hz: u64) -> Option<Self> {
        match NonZeroU64::new(hz) {
            Some(hz) => Some(Self(hz)),
            None => None,
        }
    }

    pub const fn hz(self) -> u64 {
        self.0.get()
    }
}

fn mul_div(a: u64, b: u64, d: u64) -> u64 {
    u64::try_from(u128::from(a) * u128::from(b) / u128::from(d)).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEN_MHZ: QpcFrequency = QpcFrequency::new(10_000_000).unwrap();

    #[test]
    fn converts_without_intermediate_overflow() {
        let t = Qpc::from_ticks(1_000_000_000_000);
        assert_eq!(t.as_nanos(TEN_MHZ), 100_000_000_000_000);
        assert_eq!(Qpc::from_ticks(u64::MAX).as_nanos(TEN_MHZ), u64::MAX);
        assert_eq!(
            Qpc::from_duration(Duration::from_nanos(1_234_599), TEN_MHZ),
            Qpc::from_ticks(12_345)
        );
        assert_eq!(
            Qpc::from_ticks(15_000_000).as_duration(TEN_MHZ),
            Duration::from_millis(1500)
        );
    }

    #[test]
    fn converts_frames() {
        let odd = QpcFrequency::new(3_579_545).unwrap();
        let second = Qpc::from_ticks(odd.hz());
        assert_eq!(Qpc::from_rate(48_000, odd, 48_000), second);
    }
}
