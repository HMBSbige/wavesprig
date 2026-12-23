use std::{fmt, ops::Range, ptr::NonNull, sync::Arc};

use crate::layout::{
    HUB_SIZE, METADATA_SIZE, Metadata, SAMPLES_PER_STREAM, STREAM_SLOTS, Word32, ring_range,
};

/// # Safety
/// 映射地址和长度在对象存活期间不变，只允许原子访问。
/// committed 确认过的范围须始终可读。
pub unsafe trait SharedMemory: Send + Sync {
    fn region(&self) -> NonNull<[u8]>;

    /// 只查询，不访问页内容，不在实时路径调用。
    fn committed(&self, range: Range<usize>) -> bool;
}

/// 可写的共享内存。只读视图无法用来构造写者：
///
/// ```compile_fail
/// # use std::sync::Arc;
/// # use wavesprig_core::{ProcessIdentity, QpcFrequency};
/// # use wavesprig_transport::{HubWriter, SharedMemory};
/// fn writer(view: Arc<dyn SharedMemory>) {
///     let host = ProcessIdentity { pid: 1, created: 1 };
///     let _ = HubWriter::new(view, host, QpcFrequency::new(10_000_000).unwrap());
/// }
/// ```
///
/// # Safety
///
/// `commit` 成功后整个范围已提交且可读写，对同一段的全部视图可见，直到段销毁。
pub unsafe trait WritableMemory: SharedMemory {
    /// 重复提交不改变已有内容。不在实时路径调用。
    fn commit(&self, range: Range<usize>) -> Result<(), CommitError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommitError {
    pub hresult: i32,
}

impl fmt::Display for CommitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "committing memory failed: 0x{:08X}",
            self.hresult.cast_unsigned()
        )
    }
}

impl std::error::Error for CommitError {}

/// 只有可写映射能签发写凭证。
#[derive(Clone, Copy)]
pub(crate) struct Write(());

impl Write {
    pub(crate) fn of(_: &dyn WritableMemory) -> Self {
        Self(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutError {
    TooSmall { len: usize },
    Misaligned,
    NotReady,
    Incompatible,
}

impl fmt::Display for LayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooSmall { len } => {
                write!(f, "shared section is {len} bytes, expected {HUB_SIZE}")
            }
            Self::Misaligned => f.write_str("shared section is not page-aligned"),
            Self::NotReady => f.write_str("shared section is not initialized"),
            Self::Incompatible => f.write_str("shared section layout is incompatible"),
        }
    }
}

impl std::error::Error for LayoutError {}

pub(crate) struct Mapped<M: ?Sized> {
    metadata: NonNull<Metadata>,
    memory: Arc<M>,
}

impl<M: ?Sized + SharedMemory> Mapped<M> {
    pub(crate) fn new(memory: Arc<M>) -> Result<Self, LayoutError> {
        let region = memory.region();
        if region.len() < HUB_SIZE {
            return Err(LayoutError::TooSmall { len: region.len() });
        }
        let metadata = region.cast::<Metadata>();
        if !metadata.is_aligned() {
            return Err(LayoutError::Misaligned);
        }
        if !memory.committed(0..METADATA_SIZE) {
            return Err(LayoutError::NotReady);
        }
        Ok(Self { metadata, memory })
    }

    pub(crate) fn hub(&self) -> &Metadata {
        // SAFETY: new 已确认长度、对齐和提交；memory 保活，元数据仅含原子整数。
        unsafe { self.metadata.as_ref() }
    }

    /// # Safety
    /// 该槽的前 `samples` 个采样须已提交。
    pub(crate) unsafe fn ring(&self, slot: usize, samples: usize) -> &[Word32] {
        assert!(slot < STREAM_SLOTS && samples <= SAMPLES_PER_STREAM);
        let range = ring_range(slot, samples);
        // SAFETY: 断言保证范围位于长度不小于 HUB_SIZE 的映射内，调用方保证已提交；
        // memory 保活，只做原子访问。
        unsafe {
            let start = self.metadata.cast::<u8>().add(range.start);
            NonNull::slice_from_raw_parts(start.cast(), samples).as_ref()
        }
    }

    pub(crate) fn memory(&self) -> &M {
        &self.memory
    }
}

impl<M: ?Sized> Clone for Mapped<M> {
    fn clone(&self) -> Self {
        Self {
            metadata: self.metadata,
            memory: Arc::clone(&self.memory),
        }
    }
}

// SAFETY: 指针指向由 `memory`（Send + Sync）保活的映射，其中只有原子整数。
unsafe impl<M: ?Sized + Send + Sync> Send for Mapped<M> {}
// SAFETY: 映射由共享所有权保活，所有并发访问均为原子操作。
unsafe impl<M: ?Sized + Send + Sync> Sync for Mapped<M> {}
