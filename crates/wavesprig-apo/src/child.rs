//! 子 APO 由中继聚合。创建和释放缓存接口时中继吸收 AddRef/Release，避免触碰可能为零的外层计数。
//! 中继恢复转发后才释放非委托 IUnknown，让子 APO 析构期间对控制者的调用到达外层。

use std::{
    ffi::c_void,
    fmt,
    path::{Path, PathBuf},
    ptr,
    sync::{Mutex, MutexGuard, PoisonError},
};

use windows::{
    Win32::{
        Foundation::{HMODULE, REGDB_E_CLASSNOTREG, S_OK},
        Media::Audio::Apo::{
            IAudioProcessingObject, IAudioProcessingObjectConfiguration, IAudioProcessingObjectRT,
        },
        System::{
            Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IClassFactory},
            LibraryLoader::{GetProcAddress, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW},
        },
    },
    core::{Error, GUID, HRESULT, HSTRING, IUnknown, Interface, Owned, s},
};

use crate::lookup::Machine;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Origin {
    Registered,
    DeviceClass(PathBuf),
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Registered => f.write_str("COM registration"),
            Self::DeviceClass(path) => {
                write!(f, "APO device class registration {}", path.display())
            }
        }
    }
}

#[derive(Debug)]
pub(crate) struct Unavailable {
    pub hresult: HRESULT,
    pub detail: String,
}

impl Unavailable {
    fn new(hresult: HRESULT, detail: impl Into<String>) -> Self {
        Self {
            hresult,
            detail: detail.into(),
        }
    }
}

pub(crate) struct Child {
    pub clsid: GUID,
    pub origin: Origin,
    pub apo: IAudioProcessingObject,
    pub config: IAudioProcessingObjectConfiguration,
    pub rt: IAudioProcessingObjectRT,
    // 按声明顺序释放：非委托 IUnknown 必须先于模块引用。
    pub inner: IUnknown,
    _module: Option<ModuleUse>,
}

impl Child {
    /// # Safety
    /// `controller` 在子 APO 存活期间有效且创建时吸收 AddRef/Release。
    pub(crate) unsafe fn create(
        machine: &Machine,
        clsid: GUID,
        controller: &IUnknown,
    ) -> Result<Self, Unavailable> {
        // SAFETY: 聚合时只请求 IUnknown。
        let registered: windows::core::Result<IUnknown> =
            unsafe { CoCreateInstance(&raw const clsid, controller, CLSCTX_INPROC_SERVER) };
        match registered {
            Ok(inner) => Self::adopt(clsid, inner, Origin::Registered, None),
            // SAFETY: 由调用方保证。
            Err(e) if e.code() == REGDB_E_CLASSNOTREG => unsafe {
                Self::load(machine, clsid, controller)
            },
            Err(e) => Err(Unavailable::new(
                e.code(),
                format!("CoCreateInstance failed: {e}"),
            )),
        }
    }

    /// # Safety
    /// 同 [`Child::create`]。
    pub(crate) unsafe fn load(
        machine: &Machine,
        clsid: GUID,
        controller: &IUnknown,
    ) -> Result<Self, Unavailable> {
        let path = machine.device_class_server(clsid).ok_or_else(|| {
            Unavailable::new(
                REGDB_E_CLASSNOTREG,
                "no COM registration and no usable APO device class registration",
            )
        })?;
        let module = ModuleUse::load(&path)
            .map_err(|e| Unavailable::new(e.code(), format!("load {}: {e}", path.display())))?;
        // SAFETY: 由调用方保证。
        let inner = unsafe { module.create(clsid, controller) }.map_err(|e| {
            Unavailable::new(
                e.code(),
                format!("create instance from {}: {e}", path.display()),
            )
        })?;
        Self::adopt(clsid, inner, Origin::DeviceClass(path), Some(module))
    }

    fn adopt(
        clsid: GUID,
        unknown: IUnknown,
        origin: Origin,
        module: Option<ModuleUse>,
    ) -> Result<Self, Unavailable> {
        let unavailable =
            |e: Error| Unavailable::new(e.code(), format!("not a complete APO ({origin}): {e}"));
        // 提前返回也先释放接口，再归还模块。
        let inner = unknown;
        Ok(Self {
            clsid,
            apo: inner.cast().map_err(unavailable)?,
            config: inner.cast().map_err(unavailable)?,
            rt: inner.cast().map_err(unavailable)?,
            origin,
            inner,
            _module: module,
        })
    }
}

type GetClassObject =
    unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT;
type CanUnloadNow = unsafe extern "system" fn() -> HRESULT;
type Proc = unsafe extern "system" fn() -> isize;

/// 本 DLL 以全路径加载的子 APO 模块。表中每项持有一次 `LoadLibraryEx` 的引用。
struct Module {
    handle: Owned<HMODULE>,
    get_class_object: GetClassObject,
    can_unload_now: Option<CanUnloadNow>,
    users: usize,
}

// SAFETY: 模块句柄与导出函数在进程内通用。
unsafe impl Send for Module {}

static MODULES: Mutex<Vec<Module>> = Mutex::new(Vec::new());

fn modules() -> MutexGuard<'static, Vec<Module>> {
    MODULES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 一个子 APO 对其模块的使用；释放后模块才可能在 [`unload_unused_modules`] 中卸载。
struct ModuleUse {
    handle: HMODULE,
    get_class_object: GetClassObject,
}

impl ModuleUse {
    fn load(path: &Path) -> windows::core::Result<Self> {
        // SAFETY: 绝对路径；DllMain 由该 DLL 负责。
        let handle =
            unsafe { LoadLibraryExW(&HSTRING::from(path), None, LOAD_WITH_ALTERED_SEARCH_PATH) }?;
        // SAFETY: 接管本次 LoadLibraryExW 的引用；已有表项或解析失败时自动归还。
        let owned = unsafe { Owned::new(handle) };
        let mut modules = modules();
        let module = if let Some(m) = modules.iter_mut().find(|m| *m.handle == handle) {
            m
        } else {
            // SAFETY: 模块已加载，两个 COM 导出名称和签名固定。
            let (get_class_object, can_unload_now) = unsafe {
                let get = GetProcAddress(handle, s!("DllGetClassObject"))
                    .ok_or_else(Error::from_thread)?;
                let can = GetProcAddress(handle, s!("DllCanUnloadNow"));
                (
                    std::mem::transmute::<Proc, GetClassObject>(get),
                    can.map(|p| std::mem::transmute::<Proc, CanUnloadNow>(p)),
                )
            };
            modules.push_mut(Module {
                handle: owned,
                get_class_object,
                can_unload_now,
                users: 0,
            })
        };
        module.users += 1;
        Ok(Self {
            handle,
            get_class_object: module.get_class_object,
        })
    }

    /// # Safety
    /// 同 [`Child::create`]。
    unsafe fn create(&self, clsid: GUID, controller: &IUnknown) -> windows::core::Result<IUnknown> {
        let mut factory = ptr::null_mut();
        // SAFETY: 参数有效；成功时得到一个引用。
        let factory = unsafe {
            (self.get_class_object)(&raw const clsid, &IClassFactory::IID, &raw mut factory)
                .ok()?;
            IClassFactory::from_raw(factory)
        };
        // SAFETY: 聚合时只请求 IUnknown。
        unsafe { factory.CreateInstance(controller) }
    }
}

impl Drop for ModuleUse {
    fn drop(&mut self) {
        if let Some(module) = modules().iter_mut().find(|m| *m.handle == self.handle) {
            module.users -= 1;
        }
    }
}

/// 只在宿主查询 DllCanUnloadNow 时尝试卸载；没有该导出或仍有对象的模块必须保留。
pub(crate) fn unload_unused_modules() -> bool {
    let mut modules = modules();
    modules.retain(|module| {
        // SAFETY: 模块仍加载，导出函数有效。
        module.users != 0
            || module
                .can_unload_now
                .is_none_or(|can| unsafe { can() } != S_OK)
    });
    modules.is_empty()
}
