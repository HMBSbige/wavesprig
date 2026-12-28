use std::{ops::Range, ptr::NonNull};

use crate::layout::{HUB_SIZE, METADATA_SIZE, Metadata, SAMPLES_PER_STREAM, STREAM_SLOTS, Word32};
use crate::memory::{CommitError, SharedMemory, WritableMemory};

pub struct HeapMemory(Box<HeapHub>);

#[repr(C)]
#[cfg_attr(loom, derive(Default))]
struct HeapHub {
    metadata: Metadata,
    samples: [[Word32; SAMPLES_PER_STREAM]; STREAM_SLOTS],
}

const _: () = {
    assert!(std::mem::offset_of!(HeapHub, samples) == METADATA_SIZE);
    assert!(size_of::<HeapHub>() >= HUB_SIZE);
};

impl HeapMemory {
    pub fn new() -> Self {
        #[cfg(not(loom))]
        // SAFETY: 只含原子整数，全零是合法值，也是协议的初始状态。
        let hub = unsafe { Box::<HeapHub>::new_zeroed().assume_init() };
        #[cfg(loom)]
        let hub = Box::default();
        Self(hub)
    }

    /// 模拟写者登记宿主时退出，留下奇数序号。
    pub fn interrupt_registration(&self) {
        let seq = &self.0.metadata.header.host.seq;
        seq.store(
            crate::memory::Write::of(self),
            seq.load() | 1,
            std::sync::atomic::Ordering::Relaxed,
        );
    }
}

impl Default for HeapMemory {
    fn default() -> Self {
        Self::new()
    }
}

// SAFETY: Box 固定地址并保活，整段已提交，只做原子访问。
unsafe impl SharedMemory for HeapMemory {
    fn region(&self) -> NonNull<[u8]> {
        NonNull::slice_from_raw_parts(NonNull::from(&*self.0).cast(), HUB_SIZE)
    }

    fn committed(&self, _: Range<usize>) -> bool {
        true
    }
}

// SAFETY: 堆内存始终可写，无需提交。
unsafe impl WritableMemory for HeapMemory {
    fn commit(&self, _: Range<usize>) -> Result<(), CommitError> {
        Ok(())
    }
}
