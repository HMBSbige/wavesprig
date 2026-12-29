//! 混音和原始读取共用的 Hub 附着、健康检查与流发现。

use std::collections::BTreeSet;
use std::time::Duration;

use wavesprig_core::{ProcessIdentity, Qpc, QpcFrequency, StreamKey};
use wavesprig_transport::STREAM_SLOTS;

use crate::source::{Source, SourceError, Start, StreamInfo};

// 重试间隔应短于延迟预算，才能保住首次发声时的开头。
const WAIT_INTERVAL: Duration = Duration::from_millis(20);
const CHECK_INTERVAL: Duration = Duration::from_millis(500);

/// 静音块也算接收；暂停后流可能仍打开，却没有新块。
pub const RECEIVING_WINDOW: Duration = Duration::from_secs(1);

pub fn receiving(last_block: Option<Qpc>, now: Qpc, frequency: QpcFrequency) -> bool {
    last_block.is_some_and(|t| now.saturating_sub(t).as_duration(frequency) <= RECEIVING_WINDOW)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Selection {
    #[default]
    All,
    /// 只匹配指定代次。
    Streams(BTreeSet<StreamKey>),
}

impl Selection {
    pub fn contains(&self, key: &StreamKey) -> bool {
        match self {
            Self::All => true,
            Self::Streams(keys) => keys.contains(key),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HubState {
    WaitingForHub {
        reason: SourceError,
    },
    /// 已附着，可能有打开但没有数据的流。
    Idle,
    Receiving,
    Failed {
        reason: SourceError,
    },
}

pub(crate) struct HubLink<S> {
    pub source: S,
    connection: Result<ProcessIdentity, SourceError>,
    wait_interval: u64,
    check_interval: u64,
    next_check: u64,
    // 首次打开跳过历史；等待期间或后续新出现的短音应从头读。
    start: Start,
    // 已结束的流在槽复用前仍可枚举，须避免重复附着。
    seen: [Option<(StreamKey, Mark)>; STREAM_SLOTS],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mark {
    Attached,
    /// 旧宿主的流或附着前已结束的残留。同一键再次出现时不能重播历史。
    Detached,
    Skipped,
}

pub(crate) struct Scan {
    slots: std::ops::Range<usize>,
    start: Start,
}

impl<S: Source> HubLink<S> {
    pub(crate) fn new(source: S, frequency: QpcFrequency) -> Self {
        let ticks = |d: Duration| Qpc::from_duration(d, frequency).ticks();
        Self {
            source,
            connection: Err(SourceError::Missing),
            wait_interval: ticks(WAIT_INTERVAL),
            check_interval: ticks(CHECK_INTERVAL),
            next_check: 0,
            start: Start::Latest,
            seen: [None; STREAM_SLOTS],
        }
    }

    pub(crate) fn host(&self) -> Option<ProcessIdentity> {
        self.connection.as_ref().ok().copied()
    }

    pub(crate) fn owns(&self, key: StreamKey) -> bool {
        self.host() == Some(key.owner)
    }

    pub(crate) fn state(&self, receiving: bool) -> HubState {
        match &self.connection {
            Ok(_) if receiving => HubState::Receiving,
            Ok(_) => HubState::Idle,
            Err(e) if e.is_transient() => HubState::WaitingForHub { reason: e.clone() },
            Err(e) => HubState::Failed { reason: e.clone() },
        }
    }

    pub(crate) fn scan(&mut self, now: u64) -> Scan {
        let current = self.host();
        let changed = current.is_some() && self.source.host().is_some_and(|h| Some(h) != current);
        if changed || now >= self.next_check {
            self.connection = self.source.check(current);
            if current.is_some() && self.host() != current {
                for (_, mark) in self.seen.iter_mut().flatten() {
                    if *mark == Mark::Attached {
                        *mark = Mark::Detached;
                    }
                }
            }
            let interval = match &self.connection {
                Ok(_) if self.source.host().is_some() => self.check_interval,
                // 登记不可读时及时复核流所有者。
                Ok(_) => self.wait_interval,
                Err(error) => {
                    if error.is_transient() {
                        self.start = Start::Earliest;
                        self.wait_interval
                    } else {
                        self.start = Start::Latest;
                        self.check_interval
                    }
                }
            };
            self.next_check = now.saturating_add(interval);
        }
        let start = self.start;
        let slots = if self.connection.is_ok() {
            self.start = Start::Earliest;
            STREAM_SLOTS
        } else {
            0
        };
        Scan {
            slots: 0..slots,
            start,
        }
    }

    // 跳过的流再次入选时由调用方决定读取起点。
    pub(crate) fn next_stream(
        &mut self,
        scan: &mut Scan,
        selection: &Selection,
        revive: impl Fn(&StreamInfo) -> Option<Start>,
    ) -> Option<(StreamInfo, S::Stream)> {
        for slot in scan.slots.by_ref() {
            let Some(info) = self.source.stream(slot) else {
                continue;
            };
            let key = info.key;
            if !self.owns(key) {
                continue;
            }
            #[expect(
                clippy::indexing_slicing,
                reason = "scan 的槽位范围不超过 seen 的长度 STREAM_SLOTS"
            )]
            let seen = &mut self.seen[slot];
            let start = match seen.filter(|(k, _)| *k == key) {
                Some((_, Mark::Attached)) => continue,
                Some((_, Mark::Skipped)) => revive(&info),
                Some((_, Mark::Detached)) => Some(Start::Latest),
                None => Some(scan.start),
            };
            let Some(start) = start else { continue };
            if start == Start::Latest && info.ended {
                *seen = Some((key, Mark::Detached));
            } else if !selection.contains(&key) {
                *seen = Some((key, Mark::Skipped));
            } else if let Some(stream) = self.source.attach(&info, start) {
                *seen = Some((key, Mark::Attached));
                return Some((info, stream));
            }
        }
        None
    }

    pub(crate) fn release(&mut self, key: StreamKey) {
        if let Some(seen) = self.seen.get_mut(key.slot)
            && *seen == Some((key, Mark::Attached))
        {
            *seen = Some((key, Mark::Skipped));
        }
    }

    pub(crate) fn skipped_receiving(&self, now: Qpc, frequency: QpcFrequency) -> usize {
        self.seen
            .iter()
            .flatten()
            .filter(|(key, mark)| *mark == Mark::Skipped && self.owns(*key))
            .filter_map(|(key, _)| self.source.stream(key.slot).filter(|i| i.key == *key))
            .filter(|info| !info.ended && receiving(info.last_block, now, frequency))
            .count()
    }
}
