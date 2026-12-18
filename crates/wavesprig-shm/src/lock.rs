use std::{
    ops::Range,
    sync::{Arc, Mutex, PoisonError},
};

use wavesprig_transport::HUB_SIZE;
use windows::{
    Win32::{
        Foundation::E_INVALIDARG,
        System::{
            Memory::{VirtualLock, VirtualUnlock},
            Threading::{GetCurrentProcess, GetProcessWorkingSetSize, SetProcessWorkingSetSize},
        },
    },
    core::{Error, Result},
};

use crate::SharedHub;

pub const PAGE_SIZE: usize = 4096;

static WORKING_SET: Mutex<()> = Mutex::new(());

/// VirtualLock 共用进程最小工作集配额，扩容与锁定须串行，失败或解锁时归还。
/// VirtualUnlock 不计嵌套次数，锁定范围不能共用页。
pub struct PageLock {
    start: usize,
    len: usize,
}

impl PageLock {
    /// # Safety
    /// 锁定成功后，调用方须保持范围可访问且覆盖的页不被其他锁同时持有。
    pub unsafe fn new(start: *const u8, len: usize) -> Result<Self> {
        if len != 0 {
            let _guard = WORKING_SET.lock().unwrap_or_else(PoisonError::into_inner);
            let bytes = covered_bytes(start.addr(), len);
            adjust_working_set(bytes, true)?;
            // SAFETY: 调用方保持范围有效；未提交的页由 VirtualLock 拒绝。
            unsafe { VirtualLock(start.cast(), len) }.inspect_err(|_| {
                let _ = adjust_working_set(bytes, false);
            })?;
        }
        Ok(Self {
            start: start.addr(),
            len,
        })
    }
}

impl Drop for PageLock {
    fn drop(&mut self) {
        if self.len != 0 {
            let _guard = WORKING_SET.lock().unwrap_or_else(PoisonError::into_inner);
            let start = std::ptr::without_provenance::<core::ffi::c_void>(self.start);
            // SAFETY: 范围仍有效（见 `new` 的约定）。
            let _ = unsafe { VirtualUnlock(start, self.len) };
            let _ = adjust_working_set(covered_bytes(self.start, self.len), false);
        }
    }
}

/// `start..start + len` 覆盖的整页字节数。
fn covered_bytes(start: usize, len: usize) -> usize {
    (start + len).next_multiple_of(PAGE_SIZE) - start / PAGE_SIZE * PAGE_SIZE
}

/// 头部、槽元数据与采样环各自页对齐；APO 必须在结束流、允许复用槽前解锁。
pub struct MemoryLock {
    // 字段按声明顺序释放：先解锁，再释放映射。
    _pages: PageLock,
    _hub: Arc<SharedHub>,
}

impl MemoryLock {
    pub(crate) fn new(hub: Arc<SharedHub>, range: Range<usize>) -> Result<Self> {
        if range.start > range.end || range.end > HUB_SIZE {
            return Err(Error::from_hresult(E_INVALIDARG));
        }
        let start = hub.base().as_ptr().wrapping_add(range.start);
        // SAFETY: hub 保活到解锁后；锁定成功即已提交，提交不可撤销。各页互斥见类型约定。
        let pages = unsafe { PageLock::new(start, range.len()) }?;
        Ok(Self {
            _pages: pages,
            _hub: hub,
        })
    }
}

/// 调用方须持有 [`WORKING_SET`]。
fn adjust_working_set(bytes: usize, grow: bool) -> Result<()> {
    // SAFETY: 当前进程伪句柄始终有效。
    let process = unsafe { GetCurrentProcess() };
    let (mut min, mut max) = (0, 0);
    // SAFETY: 输出指针有效。
    unsafe { GetProcessWorkingSetSize(process, &raw mut min, &raw mut max) }?;
    let apply = |size: usize| {
        if grow {
            size.saturating_add(bytes)
        } else {
            size.saturating_sub(bytes)
        }
    };
    // SAFETY: 当前进程伪句柄拥有 PROCESS_SET_QUOTA 权限。
    unsafe { SetProcessWorkingSetSize(process, apply(min), apply(max)) }
}
