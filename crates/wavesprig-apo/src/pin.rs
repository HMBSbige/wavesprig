//! 锁定 DLL 映像和各自独占整页的实例。共享段由 shm 锁定，连接缓冲由引擎负责。

use std::sync::{Mutex, PoisonError};

use wavesprig_shm::PageLock;
use windows::{
    Win32::{
        Foundation::{E_FAIL, HMODULE},
        System::{
            LibraryLoader::{
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
                GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleHandleExW,
            },
            ProcessStatus::{K32GetModuleInformation, MODULEINFO},
            Threading::GetCurrentProcess,
        },
    },
    core::{Error, PCWSTR, Result},
};

use crate::fault::{self, Fault};

struct Module {
    users: usize,
    lock: Option<PageLock>,
}

static MODULE: Mutex<Module> = Mutex::new(Module {
    users: 0,
    lock: None,
});

pub(crate) struct Pins {
    _instance: Option<PageLock>,
    _module: ModuleUser,
}

impl Pins {
    /// # Safety
    /// 实例范围在返回值存活期间有效，且独占它覆盖的页。
    pub(crate) unsafe fn acquire(
        instance: *const u8,
        len: usize,
    ) -> (Self, Vec<(&'static str, Error)>) {
        let mut errors = Vec::new();
        let instance = if fault::hit(Fault::InstanceLock) {
            Err(Error::from_hresult(E_FAIL))
        } else {
            // SAFETY: 由调用方保证。
            unsafe { PageLock::new(instance, len) }
        };
        let instance = instance
            .map_err(|e| errors.push(("instance memory", e)))
            .ok();
        let (module, error) = ModuleUser::acquire();
        if let Some(e) = error {
            errors.push(("DLL image", e));
        }
        (
            Self {
                _instance: instance,
                _module: module,
            },
            errors,
        )
    }
}

/// DLL 映像锁的引用：第一个使用者锁定（失败则后来者重试），最后一个释放时解锁。
struct ModuleUser;

impl ModuleUser {
    fn acquire() -> (Self, Option<Error>) {
        let mut module = MODULE.lock().unwrap_or_else(PoisonError::into_inner);
        module.users += 1;
        let error = if fault::hit(Fault::ModuleLock) {
            Some(Error::from_hresult(E_FAIL))
        } else if module.lock.is_none() {
            lock_image().map(|lock| module.lock = Some(lock)).err()
        } else {
            None
        };
        (Self, error)
    }
}

impl Drop for ModuleUser {
    fn drop(&mut self) {
        let mut module = MODULE.lock().unwrap_or_else(PoisonError::into_inner);
        module.users -= 1;
        if module.users == 0 {
            module.lock = None;
        }
    }
}

fn lock_image() -> Result<PageLock> {
    let mut module = HMODULE::default();
    // SAFETY: 以本函数地址查询所在模块，不增加引用计数。
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(lock_image as *const u16),
            &raw mut module,
        )
    }?;
    let mut info = MODULEINFO::default();
    // SAFETY: 句柄属于当前进程，输出缓冲有效。
    unsafe {
        K32GetModuleInformation(
            GetCurrentProcess(),
            module,
            &raw mut info,
            size_of::<MODULEINFO>() as u32,
        )
    }
    .ok()?;
    // SAFETY: 映像在有实例时不会卸载（DllCanUnloadNow 返回 S_FALSE），锁随最后一个实例释放；
    // 映像页不与实例或共享段重叠。
    unsafe { PageLock::new(info.lpBaseOfDll.cast(), info.SizeOfImage as usize) }
}
