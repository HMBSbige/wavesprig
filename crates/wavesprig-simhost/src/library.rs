//! 像 COM 那样加载 APO DLL：`LoadLibrary` + `DllGetClassObject`，不注册、不写注册表。

use std::{
    env,
    ffi::c_void,
    io,
    path::{Path, PathBuf},
    ptr,
};

use windows::{
    Win32::{
        Foundation::{HMODULE, S_OK},
        System::{
            Com::IClassFactory,
            LibraryLoader::{GetProcAddress, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW},
        },
    },
    core::{Error, GUID, HRESULT, HSTRING, Interface, Owned, Result, s},
};

type GetClassObject =
    unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT;
type CanUnloadNow = unsafe extern "system" fn() -> HRESULT;
type Proc = unsafe extern "system" fn() -> isize;

/// 仅在 `DllCanUnloadNow` 允许时卸载。
pub struct ApoLibrary {
    module: Option<Owned<HMODULE>>,
    get_class_object: GetClassObject,
    can_unload_now: CanUnloadNow,
}

impl ApoLibrary {
    pub fn load(path: &Path) -> Result<Self> {
        let path = path.canonicalize()?;
        // SAFETY: 路径有效。与 COM 加载进程内服务器相同，依赖从 DLL 所在目录解析。
        let module = unsafe {
            LoadLibraryExW(
                &HSTRING::from(path.as_path()),
                None,
                LOAD_WITH_ALTERED_SEARCH_PATH,
            )
        }?;
        // SAFETY: 接管本次 LoadLibraryExW 的引用。
        let module = unsafe { Owned::new(module) };
        let library = |name| {
            // SAFETY: 模块句柄有效，名称以 NUL 结尾。
            unsafe { GetProcAddress(*module, name) }.ok_or_else(Error::from_thread)
        };
        let get = library(s!("DllGetClassObject"))?;
        let can = library(s!("DllCanUnloadNow"))?;
        Ok(Self {
            module: Some(module),
            // SAFETY: COM 规定的导出签名。
            get_class_object: unsafe { std::mem::transmute::<Proc, GetClassObject>(get) },
            // SAFETY: DllCanUnloadNow 使用 COM 约定的无参数签名。
            can_unload_now: unsafe { std::mem::transmute::<Proc, CanUnloadNow>(can) },
        })
    }

    pub fn factory(&self, clsid: GUID) -> Result<IClassFactory> {
        class_factory(self.get_class_object, clsid)
    }

    pub fn can_unload_now(&self) -> bool {
        // SAFETY: 导出函数在模块加载期间有效。
        (unsafe { (self.can_unload_now)() }) == S_OK
    }
}

impl Drop for ApoLibrary {
    fn drop(&mut self) {
        if !self.can_unload_now() {
            std::mem::forget(self.module.take());
        }
    }
}

pub fn class_factory(get_class_object: GetClassObject, clsid: GUID) -> Result<IClassFactory> {
    let mut factory = ptr::null_mut();
    // SAFETY: 参数有效；成功时得到一个引用。
    unsafe {
        get_class_object(&raw const clsid, &IClassFactory::IID, &raw mut factory).ok()?;
        Ok(IClassFactory::from_raw(factory))
    }
}

pub const APO_DLL_ENV: &str = "WAVESPRIG_APO_DLL";

pub fn test_dll() -> io::Result<PathBuf> {
    env::var_os(APO_DLL_ENV)
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "WAVESPRIG_APO_DLL 未指向构建产物，请使用 cargo xtask check",
            )
        })
}
