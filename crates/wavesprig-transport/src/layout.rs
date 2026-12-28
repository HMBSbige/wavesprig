use std::{ops::Range, sync::atomic::Ordering};

use crate::{
    memory::{LayoutError, Write},
    sync::{AtomicU32, AtomicU64},
};

#[cfg(not(loom))]
mod capacity {
    pub const STREAM_SLOTS: usize = 64;
    pub const BLOCKS_PER_STREAM: usize = 1024;
    pub(crate) const SAMPLES_PER_STREAM: usize = 2 * 1024 * 1024 / size_of::<f32>();
}

// loom 逐个原子位置建模，只能用极小的容量。
#[cfg(loom)]
mod capacity {
    pub const STREAM_SLOTS: usize = 2;
    pub const BLOCKS_PER_STREAM: usize = 2;
    pub(crate) const SAMPLES_PER_STREAM: usize = 4;
}

pub use capacity::*;

pub(crate) const VERSION: u32 = 2;
pub(crate) const MAGIC: u64 = u64::from_le_bytes(*b"WaveSprg");

pub const METADATA_SIZE: usize = size_of::<Metadata>();
const RING_STRIDE: usize = SAMPLES_PER_STREAM * size_of::<Word32>();
pub const HUB_SIZE: usize = METADATA_SIZE + STREAM_SLOTS * RING_STRIDE;

pub(crate) fn ring_range(slot: usize, samples: usize) -> Range<usize> {
    let start = METADATA_SIZE + slot * RING_STRIDE;
    start..start + samples * size_of::<Word32>()
}

macro_rules! word {
    ($name:ident, $atomic:ident, $int:ty) => {
        // 只有写者持有 Write，读操作一律 Relaxed。
        #[repr(transparent)]
        #[cfg_attr(loom, derive(Default))]
        pub(crate) struct $name($atomic);

        impl $name {
            #[inline]
            pub(crate) fn load(&self) -> $int {
                self.0.load(Ordering::Relaxed)
            }

            #[inline]
            pub(crate) fn store(&self, _: Write, value: $int, order: Ordering) {
                self.0.store(value, order);
            }

            #[inline]
            pub(crate) fn compare_exchange(
                &self,
                _: Write,
                current: $int,
                new: $int,
                success: Ordering,
            ) -> bool {
                self.0
                    .compare_exchange(current, new, success, Ordering::Relaxed)
                    .is_ok()
            }
        }
    };
}

word!(Word32, AtomicU32, u32);
word!(Word64, AtomicU64, u64);

impl Word64 {
    #[inline]
    pub(crate) fn increment(&self, _: Write) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

// 按页隔开头部和各槽，允许分别锁定。
#[repr(C, align(4096))]
#[cfg_attr(loom, derive(Default))]
pub(crate) struct Metadata {
    pub header: Header,
    pub slots: [Slot; STREAM_SLOTS],
}

impl Metadata {
    #[expect(
        clippy::indexing_slicing,
        reason = "流内的槽号来自 pick_slot 的枚举或 attach 通过 stream 校验的索引"
    )]
    pub(crate) fn slot(&self, index: usize) -> &Slot {
        &self.slots[index]
    }
}

#[repr(C, align(4096))]
#[cfg_attr(loom, derive(Default))]
pub(crate) struct Header {
    pub magic: Word64,
    pub version: Word32,
    /// 非零表示上面的常量与容量字段已写好。由 `Release` 发布。
    pub ready: Word32,
    pub hub_size: Word64,
    pub stream_slots: Word32,
    pub blocks_per_stream: Word32,
    pub samples_per_stream: Word32,
    _reserved: Word32,
    pub host: SeqRecord,
    pub streams_opened: Word64,
    pub streams_rejected: Word64,
    pub failures: Word64,
    pub last_failure: SeqRecord,
}

impl Header {
    pub(crate) fn validate(&self) -> Result<(), LayoutError> {
        let compatible = self.magic.load() == MAGIC
            && self.version.load() == VERSION
            && self.hub_size.load() == HUB_SIZE as u64
            && self.stream_slots.load() == STREAM_SLOTS as u32
            && self.blocks_per_stream.load() == BLOCKS_PER_STREAM as u32
            && self.samples_per_stream.load() == SAMPLES_PER_STREAM as u32;
        compatible.then_some(()).ok_or(LayoutError::Incompatible)
    }
}

// 序号锁：写者以 CAS 争用奇数序号，失败即放弃。
#[repr(C)]
#[cfg_attr(loom, derive(Default))]
pub(crate) struct SeqRecord {
    pub seq: Word32,
    _reserved: Word32,
    pub words: [Word64; 2],
}

#[repr(C, align(4096))]
#[cfg_attr(loom, derive(Default))]
pub(crate) struct Slot {
    pub control: Control,
    pub cursor: Cursor,
    blocks: [Descriptor; BLOCKS_PER_STREAM],
}

impl Slot {
    #[expect(clippy::indexing_slicing, reason = "块号按描述环长度取模")]
    pub(crate) fn descriptor(&self, block: u64) -> &Descriptor {
        &self.blocks[(block % BLOCKS_PER_STREAM as u64) as usize]
    }
}

#[repr(C, align(64))]
#[cfg_attr(loom, derive(Default))]
pub(crate) struct Control {
    /// 见 [`State`]。
    pub state: Word64,
    pub owner_created: Word64,
    pub opened: Word64,
    pub sample_rate: Word32,
    pub channels: Word32,
    pub channel_mask: Word32,
    pub ring_frames: Word32,
    /// 只在 ENDED 有效，取打开、末次回调、结束的最晚 QPC。
    pub last_active: Word64,
    pub dropped_blocks: Word64,
}

// 高频写入的游标单占一个缓存行。
#[repr(C, align(64))]
#[cfg_attr(loom, derive(Default))]
pub(crate) struct Cursor {
    pub block_reserve: Word64,
    pub block_commit: Word64,
    pub ring_reserve: Word64,
    /// 最近拒写后的帧末端，只在拒写时以 Release 发布；成功块仍由描述环定位。
    pub rejected_frame: Word64,
    /// 占槽时登记的 State::key；旧写者复用槽时不会更新，读者须忽略不匹配的进度。
    pub rejected_state: Word64,
}

#[repr(C)]
#[cfg_attr(loom, derive(Default))]
pub(crate) struct Descriptor {
    pub frame_position: Word64,
    pub ring_position: Word64,
    pub qpc: Word64,
    pub engine_time: Word64,
    /// 低 32 位帧数，高 32 位 [`flags`]。
    pub frames_flags: Word64,
}

pub(crate) mod flags {
    pub(crate) const SILENT: u32 = 1;
    pub(crate) const DISCONTINUITY: u32 = 2;
    pub(crate) const ENGINE_TIME: u32 = 4;
}

/// 槽状态字：低 2 位状态，接着 30 位世代号，高 32 位所有者 PID。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct State(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    Free = 0,
    Claiming = 1,
    Active = 2,
    Ended = 3,
}

impl State {
    const STATUS_MASK: u64 = 0b11;
    const GENERATION_MASK: u32 = (1 << 30) - 1;

    pub(crate) fn new(status: Status, generation: u32, pid: u32) -> Self {
        Self(
            status as u64
                | u64::from(generation & Self::GENERATION_MASK) << 2
                | u64::from(pid) << 32,
        )
    }

    pub(crate) fn status(self) -> Status {
        match self.0 & Self::STATUS_MASK {
            0 => Status::Free,
            1 => Status::Claiming,
            2 => Status::Active,
            _ => Status::Ended,
        }
    }

    pub(crate) fn generation(self) -> u32 {
        (self.0 >> 2) as u32 & Self::GENERATION_MASK
    }

    pub(crate) fn next_generation(self) -> u32 {
        self.generation().wrapping_add(1) & Self::GENERATION_MASK
    }

    pub(crate) fn pid(self) -> u32 {
        (self.0 >> 32) as u32
    }

    /// 世代号与所有者，不含状态：同一代流从 ACTIVE 变为 ENDED 时保持不变。
    pub(crate) fn key(self) -> u64 {
        self.0 & !Self::STATUS_MASK
    }

    pub(crate) fn with_status(self, status: Status) -> Self {
        Self::new(status, self.generation(), self.pid())
    }
}

/// 取能容纳半秒的最小 2 的幂，受槽容量限制。声道数须在 1..=MAX_CHANNELS 内。
pub(crate) fn ring_frames(sample_rate: u32, channels: usize) -> u32 {
    let wanted = sample_rate.div_ceil(2).next_power_of_two();
    let fit = 1u32 << (SAMPLES_PER_STREAM / channels).ilog2();
    wanted.min(fit)
}

#[cfg(not(loom))]
const _: () = {
    use std::mem::offset_of;

    assert!(size_of::<Word32>() == 4 && align_of::<Word32>() == 4);
    assert!(size_of::<Word64>() == 8 && align_of::<Word64>() == 8);
    assert!(size_of::<SeqRecord>() == 24);
    assert!(size_of::<Descriptor>() == 40 && align_of::<Descriptor>() == 8);
    assert!(size_of::<Control>() == 64 && align_of::<Control>() == 64);
    assert!(size_of::<Cursor>() == 64 && align_of::<Cursor>() == 64);

    assert!(size_of::<Header>() == 4096);
    assert!(offset_of!(Header, version) == 8);
    assert!(offset_of!(Header, ready) == 12);
    assert!(offset_of!(Header, hub_size) == 16);
    assert!(offset_of!(Header, host) == 40);
    assert!(offset_of!(Header, streams_opened) == 64);
    assert!(offset_of!(Header, last_failure) == 88);

    assert!(offset_of!(Control, owner_created) == 8);
    assert!(offset_of!(Control, opened) == 16);
    assert!(offset_of!(Control, ring_frames) == 36);
    assert!(offset_of!(Control, last_active) == 40);
    assert!(offset_of!(Control, dropped_blocks) == 48);
    assert!(offset_of!(Cursor, block_reserve) == 0);
    assert!(offset_of!(Cursor, block_commit) == 8);
    assert!(offset_of!(Cursor, ring_reserve) == 16);
    // 拒写进度只占用旧版全零初始化的游标填充，不改变缓存行及后续描述环的布局。
    assert!(offset_of!(Cursor, rejected_frame) == 24);
    assert!(offset_of!(Cursor, rejected_state) == 32);
    assert!(offset_of!(Descriptor, frames_flags) == 32);

    assert!(offset_of!(Slot, cursor) == 64);
    assert!(offset_of!(Slot, blocks) == 128);
    assert!(size_of::<Slot>() == 11 * 4096);

    assert!(offset_of!(Metadata, slots) == 4096);
    assert!(METADATA_SIZE == 4096 + STREAM_SLOTS * 11 * 4096);
    assert!(RING_STRIDE == 2 * 1024 * 1024);
    assert!(BLOCKS_PER_STREAM.is_power_of_two());
};

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;

    #[test]
    fn ring_covers_half_a_second_within_capacity() {
        assert_eq!(ring_frames(48_000, 2), 32_768);
        assert_eq!(ring_frames(44_100, 8), 32_768);
        assert_eq!(ring_frames(11_025, 1), 8_192);
        assert_eq!(ring_frames(96_000, 2), 65_536);
        assert_eq!(ring_frames(192_000, 16), 32_768);
        assert_eq!(ring_frames(384_000, 1), 262_144);
        assert_eq!(ring_frames(u32::MAX, 1), 524_288);
        assert_eq!(ring_frames(1, 1), 1);
    }

    #[test]
    fn state_masks_generation_and_preserves_owner_at_wrap() {
        let s = State::new(Status::Active, (1 << 30) + 5, u32::MAX);
        assert_eq!(
            (s.status(), s.generation(), s.pid()),
            (Status::Active, 5, u32::MAX)
        );
        assert_eq!(s.with_status(Status::Ended).key(), s.key());
        assert_eq!(
            State::new(Status::Free, (1 << 30) - 1, 0).next_generation(),
            0
        );
    }
}
