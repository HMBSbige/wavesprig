//! 每格为观察线程的一步，覆盖最近 80–100 ms，以免界面漏掉两次刷新之间的短音。
const BUCKETS: u64 = 5;

#[derive(Default)]
pub(super) struct RecentPeak([(u64, f32); BUCKETS as usize]);

impl RecentPeak {
    pub(super) fn add(&mut self, bucket: u64, peak: f32) {
        #[expect(clippy::indexing_slicing, reason = "桶号按固定数组长度 BUCKETS 取余")]
        let slot = &mut self.0[(bucket % BUCKETS) as usize];
        if slot.0 != bucket {
            *slot = (bucket, 0.0);
        }
        slot.1 = slot.1.max(peak);
    }

    pub(super) fn get(&self, now: u64) -> f32 {
        self.0
            .iter()
            .filter(|&&(bucket, _)| now.saturating_sub(bucket) < BUCKETS)
            .fold(0.0, |max, &(_, peak)| max.max(peak))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_loudest_block_of_the_window() {
        let mut peak = RecentPeak::default();
        peak.add(100, 0.2);
        peak.add(100, 0.6);
        peak.add(101, 0.1);
        for now in 101..=103 {
            peak.add(now, 0.0);
        }
        assert_eq!(peak.get(103), 0.6);
        assert_eq!(peak.get(104), 0.6);
        assert_eq!(peak.get(105), 0.1);
        assert_eq!(peak.get(106), 0.0);
        peak.add(110, 0.3);
        assert_eq!(peak.get(110), 0.3);
    }
}
