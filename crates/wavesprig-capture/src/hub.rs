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

#[derive(Clone, Copy)]
pub(crate) enum LinkEvent {
    Lost,
    HostChanged(ProcessIdentity),
}

impl LinkEvent {
    pub(crate) fn ends(self, key: StreamKey) -> bool {
        match self {
            Self::Lost => true,
            Self::HostChanged(host) => key.owner != host,
        }
    }
}

pub(crate) struct HubLink<S> {
    pub source: S,
    pub host: Option<ProcessIdentity>,
    error: Option<SourceError>,
    wait_interval: u64,
    check_interval: u64,
    next_attempt: u64,
    next_check: u64,
    // 等待期间可能有短音已经结束，需从头读；首次就能打开则跳过旧数据。
    waited: bool,
    // 仅首次枚举已有流时使用。
    fresh: Option<Start>,
    // 已结束的流在槽复用前仍可枚举，须避免重复附着。
    seen: [Option<(StreamKey, Mark)>; STREAM_SLOTS],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mark {
    Attached,
    /// 打开 Hub 前就已结束的旧残留，永不附着。
    Residue,
    Skipped,
}

pub(crate) struct Scan {
    slots: std::ops::Range<usize>,
    fresh: Option<Start>,
}

impl<S: Source> HubLink<S> {
    pub(crate) fn new(source: S, frequency: QpcFrequency) -> Self {
        let ticks = |d: Duration| Qpc::from_nanos(d.as_nanos() as u64, frequency).ticks();
        Self {
            source,
            host: None,
            error: Some(SourceError::Missing),
            wait_interval: ticks(WAIT_INTERVAL),
            check_interval: ticks(CHECK_INTERVAL),
            next_attempt: 0,
            next_check: 0,
            waited: false,
            fresh: None,
            seen: [None; STREAM_SLOTS],
        }
    }

    pub(crate) fn state(&self, receiving: bool) -> HubState {
        match &self.error {
            None if receiving => HubState::Receiving,
            None => HubState::Idle,
            Some(e) if e.is_transient() => HubState::WaitingForHub { reason: e.clone() },
            Some(e) => HubState::Failed { reason: e.clone() },
        }
    }

    pub(crate) fn maintain(&mut self, now: u64) -> Option<LinkEvent> {
        if self.error.is_some() {
            if now < self.next_attempt {
                return None;
            }
            return match self.source.open() {
                Ok(()) => {
                    self.error = None;
                    self.fresh = Some(if self.waited {
                        Start::Earliest
                    } else {
                        Start::Latest
                    });
                    self.check(now)
                }
                Err(e) => {
                    self.fail(now, e);
                    None
                }
            };
        }
        // 宿主变化时立即检查；平时限制存活检查的系统调用频率。
        let replaced = self.source.host().is_some_and(|h| Some(h) != self.host);
        if now < self.next_check && !replaced {
            return None;
        }
        self.check(now)
    }

    fn check(&mut self, now: u64) -> Option<LinkEvent> {
        self.next_check = now.saturating_add(self.check_interval);
        match self.source.check() {
            Ok(host) if host == self.host => None,
            Ok(host) => {
                self.host = host;
                host.map(LinkEvent::HostChanged)
            }
            Err(e) => {
                self.source.close();
                self.seen = [None; STREAM_SLOTS];
                self.host = None;
                self.fail(now, e);
                Some(LinkEvent::Lost)
            }
        }
    }

    fn fail(&mut self, now: u64, error: SourceError) {
        self.waited = error.is_transient();
        let interval = if self.waited {
            self.wait_interval
        } else {
            self.check_interval
        };
        self.next_attempt = now.saturating_add(interval);
        self.error = Some(error);
    }

    pub(crate) fn scan(&mut self) -> Scan {
        Scan {
            slots: 0..if self.error.is_none() {
                STREAM_SLOTS
            } else {
                0
            },
            fresh: self.fresh.take(),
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
            #[expect(
                clippy::indexing_slicing,
                reason = "scan 的槽位范围不超过 seen 的长度 STREAM_SLOTS"
            )]
            let seen = &mut self.seen[slot];
            let mark = seen.filter(|(k, _)| *k == key).map(|(_, m)| m);
            if matches!(mark, Some(Mark::Attached | Mark::Residue))
                || self.host.is_some_and(|h| h != key.owner)
            {
                continue;
            }
            let start = if mark == Some(Mark::Skipped) {
                match revive(&info).filter(|_| selection.contains(&key)) {
                    Some(start) => start,
                    None => continue,
                }
            } else if scan.fresh == Some(Start::Latest) && info.ended {
                *seen = Some((key, Mark::Residue));
                continue;
            } else if !selection.contains(&key) {
                *seen = Some((key, Mark::Skipped));
                continue;
            } else {
                scan.fresh.unwrap_or(Start::Earliest)
            };
            if let Some(stream) = self.source.attach(&info, start) {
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
            .filter(|(key, mark)| {
                *mark == Mark::Skipped && self.host.is_none_or(|host| host == key.owner)
            })
            .filter_map(|(key, _)| self.source.stream(key.slot).filter(|i| i.key == *key))
            .filter(|info| !info.ended && receiving(info.last_block, now, frequency))
            .count()
    }
}
