use std::{hint, sync::atomic::Ordering};

use wavesprig_core::Qpc;

use crate::{layout::SeqRecord, memory::Write, sync::fence};

/// 错误码数值属于共享段协议。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FailureCode {
    MemoryLock,
    SlotsExhausted,
    UnsupportedFormat,
    BlockTooLarge,
    InvalidBuffer,
    Internal,
    /// 原效果不可用，退化为直通；HRESULT 指示查找或创建失败的原因。
    HostedEffectUnavailable,
    MemoryCommit,
    Unknown(u32),
}

impl FailureCode {
    pub const fn to_raw(self) -> u32 {
        match self {
            Self::MemoryLock => 1,
            Self::SlotsExhausted => 2,
            Self::UnsupportedFormat => 3,
            Self::BlockTooLarge => 4,
            Self::InvalidBuffer => 5,
            Self::Internal => 6,
            Self::HostedEffectUnavailable => 7,
            Self::MemoryCommit => 8,
            Self::Unknown(raw) => raw,
        }
    }

    fn from_raw(raw: u32) -> Self {
        match raw {
            1 => Self::MemoryLock,
            2 => Self::SlotsExhausted,
            3 => Self::UnsupportedFormat,
            4 => Self::BlockTooLarge,
            5 => Self::InvalidBuffer,
            6 => Self::Internal,
            7 => Self::HostedEffectUnavailable,
            8 => Self::MemoryCommit,
            raw => Self::Unknown(raw),
        }
    }
}

/// 一次失败的记录。`hresult` 为 0 表示没有对应的 HRESULT。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Failure {
    pub code: FailureCode,
    pub hresult: i32,
    pub qpc: Qpc,
}

impl Failure {
    pub(crate) fn encode(self) -> [u64; 2] {
        [
            u64::from(self.code.to_raw()) | u64::from(self.hresult.cast_unsigned()) << 32,
            self.qpc.ticks(),
        ]
    }

    /// 代码 0 表示从未记录。
    pub(crate) fn decode([word, qpc]: [u64; 2]) -> Option<Self> {
        let raw = word as u32;
        (raw != 0).then(|| Self {
            code: FailureCode::from_raw(raw),
            hresult: ((word >> 32) as u32).cast_signed(),
            qpc: Qpc::from_ticks(qpc),
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HubDiagnostics {
    pub streams_opened: u64,
    pub streams_rejected: u64,
    pub failures: u64,
    /// 最近一次失败；从未失败或恰好正在被改写时为 `None`。
    pub last_failure: Option<Failure>,
}

impl SeqRecord {
    pub(crate) fn try_write(&self, write: Write, words: [u64; 2]) {
        let seq = self.seq.load();
        // Acquire 与上一写者的结束 Release 配对，使本次写入在修改序上位于其后。
        if !seq.is_multiple_of(2)
            || !self
                .seq
                .compare_exchange(write, seq, seq.wrapping_add(1), Ordering::Acquire)
        {
            return;
        }
        // 配对第二个 Acquire：读到任一新值，复查时就能看到序号变化。
        fence(Ordering::Release);
        for (word, value) in self.words.iter().zip(words) {
            word.store(write, value, Ordering::Relaxed);
        }
        // 配对第一个 Acquire：新偶数序号发布完整记录。
        self.seq
            .store(write, seq.wrapping_add(2), Ordering::Release);
    }

    pub(crate) fn read(&self) -> Option<[u64; 2]> {
        for _ in 0..64 {
            let before = self.seq.load();
            fence(Ordering::Acquire);
            if before.is_multiple_of(2) {
                let words = [self.words[0].load(), self.words[1].load()];
                fence(Ordering::Acquire);
                if self.seq.load() == before {
                    return Some(words);
                }
            }
            hint::spin_loop();
        }
        None
    }
}
