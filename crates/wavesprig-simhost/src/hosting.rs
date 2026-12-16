//! 用 HKCU 临时键模拟 HKLM，随测试释放。

use wavesprig_core::apo::{APO_DEVICE_CLASS_KEY, CLSID_KEY, HOSTS_VALUE, proxy_clsid};
use windows::{
    Win32::System::Registry::{HKEY, HKEY_LOCAL_MACHINE, RegOverridePredefKey},
    core::{GUID, Result},
};
use windows_registry::{CURRENT_USER, Key};

pub struct TestMachine {
    path: String,
    key: Key,
}

impl TestMachine {
    pub fn new() -> Result<Self> {
        let path = format!(r"Software\WaveSprigTest-{:?}", GUID::new()?);
        let key = CURRENT_USER.create(&path)?;
        Ok(Self { path, key })
    }

    /// 根键相对 `HKCU` 的路径。
    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn register_proxy(&self, hosted: GUID) -> Result<GUID> {
        let id = uuid::Uuid::from_u128(hosted.to_u128());
        let proxy = GUID::from_u128(proxy_clsid(id).as_u128());
        self.set_hosts(proxy, &format!("{{{hosted:?}}}"))?;
        Ok(proxy)
    }

    pub fn set_hosts(&self, proxy: GUID, value: &str) -> Result<()> {
        self.key
            .create(format!(r"{CLSID_KEY}\{{{proxy:?}}}"))?
            .set_string(HOSTS_VALUE, value)
    }

    pub fn register_device_class_server(
        &self,
        instance: &str,
        clsid: GUID,
        path: &str,
        expand: bool,
        driver_version: &str,
    ) -> Result<()> {
        let instance = self
            .key
            .create(format!(r"{APO_DEVICE_CLASS_KEY}\{instance}"))?;
        instance.set_string("DriverVersion", driver_version)?;
        let server = instance.create(format!(r"Classes\CLSID\{{{clsid:?}}}\InprocServer32"))?;
        server.set_string("ThreadingModel", "Both")?;
        if expand {
            server.set_expand_string("", path)
        } else {
            server.set_string("", path)
        }
    }

    /// 在 `f` 期间把本进程的 `HKLM` 映射到此键。影响整个进程，调用方须保证期间没有别的线程读 `HKLM`。
    pub fn overriding<R>(&self, f: impl FnOnce() -> R) -> Result<R> {
        struct Restore;
        impl Drop for Restore {
            fn drop(&mut self) {
                // SAFETY: 撤销本进程的映射。
                let _ = unsafe { RegOverridePredefKey(HKEY_LOCAL_MACHINE, None) };
            }
        }
        // SAFETY: 句柄有效且在映射期间存活。
        unsafe { RegOverridePredefKey(HKEY_LOCAL_MACHINE, Some(HKEY(self.key.as_raw()))) }.ok()?;
        let _restore = Restore;
        Ok(f())
    }
}

impl Drop for TestMachine {
    fn drop(&mut self) {
        let _ = CURRENT_USER.remove_tree(&self.path);
    }
}
