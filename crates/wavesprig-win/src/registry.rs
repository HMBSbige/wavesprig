//! 注册表访问的共同部分：位置布局、按最小权限打开键。

use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::System::Registry::{
    KEY_QUERY_VALUE, KEY_WOW64_32KEY, KEY_WOW64_64KEY, REG_SAM_FLAGS,
};
use windows_registry::{CURRENT_USER, Key, LOCAL_MACHINE};

pub(crate) const DELETE: REG_SAM_FLAGS = REG_SAM_FLAGS(0x0001_0000);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hive {
    LocalMachine,
    CurrentUser,
}

impl Hive {
    fn key(self) -> &'static Key {
        match self {
            Self::LocalMachine => LOCAL_MACHINE,
            Self::CurrentUser => CURRENT_USER,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegistryLayout {
    pub(crate) hive: Hive,
    pub(crate) render: String,
    pub(crate) state: String,
    pub(crate) classes: String,
    /// APO 设备类的软件键，只读：驱动包安装的 APO 注册在其下各实例中。
    pub(crate) device_class: String,
    pub(crate) audio_policy: String,
}

impl RegistryLayout {
    pub fn system() -> Self {
        Self {
            hive: Hive::LocalMachine,
            render: r"SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Render".into(),
            state: wavesprig_core::apo::STATE_KEY.into(),
            classes: r"SOFTWARE\Classes".into(),
            device_class: wavesprig_core::apo::APO_DEVICE_CLASS_KEY.into(),
            audio_policy: r"SOFTWARE\Microsoft\Windows\CurrentVersion\Audio".into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegistryView {
    Native,
    Wow32,
}

/// 只读读取字符串值（不展开环境变量），`name` 为空表示默认值；键或值不存在时为 `None`。
pub fn read_registry_string(
    hive: Hive,
    view: RegistryView,
    path: &str,
    name: &str,
) -> windows::core::Result<Option<String>> {
    let view = match view {
        RegistryView::Native => KEY_WOW64_64KEY,
        RegistryView::Wow32 => KEY_WOW64_32KEY,
    };
    let key = absent_as_none(
        hive.key()
            .options()
            .access((KEY_QUERY_VALUE | view).0)
            .open(path),
    )?;
    match key {
        Some(key) => absent_as_none(key.get_string(name)),
        None => Ok(None),
    }
}

/// 始终使用 64 位视图，只申请 `access` 所列权限。
pub(crate) fn open(hive: Hive, path: &str, access: REG_SAM_FLAGS) -> windows_registry::Result<Key> {
    hive.key()
        .options()
        .access((access | KEY_WOW64_64KEY).0)
        .open(path)
}

pub(crate) fn open_optional(
    hive: Hive,
    path: &str,
    access: REG_SAM_FLAGS,
) -> windows_registry::Result<Option<Key>> {
    absent_as_none(open(hive, path, access))
}

pub(crate) fn create(
    hive: Hive,
    path: &str,
    access: REG_SAM_FLAGS,
) -> windows_registry::Result<Key> {
    hive.key()
        .options()
        .access((access | KEY_WOW64_64KEY).0)
        .create()
        .open(path)
}

pub(crate) fn absent_as_none<T>(
    result: windows_registry::Result<T>,
) -> windows_registry::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() => Ok(None),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests;
