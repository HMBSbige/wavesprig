//! 同一用户的各接收端按完整流身份共享手动更正。每条流独立写入，不做整表读改写。

use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};

use wavesprig_core::{App, EndpointId, StreamKey};
use windows::Win32::Foundation::{
    ERROR_INVALID_DATA, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, HANDLE,
};
use windows::Win32::System::Registry::{
    HKEY, KEY_NOTIFY, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_NOTIFY_CHANGE_LAST_SET, REG_SAM_FLAGS,
    RegEnumValueW, RegNotifyChangeKeyValue,
};
use windows::Win32::System::Threading::CreateEventW;
use windows::core::{PWSTR, Result};
use windows_registry::{CURRENT_USER, Key};

use crate::registry::absent_as_none;

fn path(endpoint: EndpointId) -> String {
    format!(r"Software\WaveSprig.Confirmations\{endpoint}")
}

fn open(endpoint: EndpointId, access: REG_SAM_FLAGS) -> Result<Key> {
    CURRENT_USER
        .options()
        .volatile()
        .create()
        .access(access.0)
        .open(path(endpoint))
}

pub struct StreamConfirmations {
    key: Key,
    changed: OwnedHandle,
}

impl StreamConfirmations {
    pub fn watch(endpoint: EndpointId) -> Result<Self> {
        let key = open(endpoint, KEY_QUERY_VALUE | KEY_NOTIFY)?;
        // SAFETY: 新建的自动重置事件归观察者所有，关闭键后再释放事件。
        let changed =
            unsafe { OwnedHandle::from_raw_handle(CreateEventW(None, false, false, None)?.0) };
        let watcher = Self { key, changed };
        watcher.rearm()?;
        Ok(watcher)
    }

    /// 通知只触发一次；收到信号后先重新登记，再读取当前值，避免漏掉并发写入。
    pub fn rearm(&self) -> Result<()> {
        // SAFETY: 键和事件由 self 持有，登记和等待均在观察线程上执行。
        unsafe {
            RegNotifyChangeKeyValue(
                HKEY(self.key.as_raw()),
                false,
                REG_NOTIFY_CHANGE_LAST_SET,
                Some(HANDLE(self.changed.as_raw_handle())),
                true,
            )
            .ok()
        }
    }

    pub fn get(&self, stream: StreamKey) -> Result<Option<App>> {
        read(&self.key, stream)
    }

    pub fn current(endpoint: EndpointId, stream: StreamKey) -> Result<Option<App>> {
        read(&open(endpoint, KEY_QUERY_VALUE)?, stream)
    }

    pub fn set(endpoint: EndpointId, stream: StreamKey, app: Option<&App>) -> Result<()> {
        let key = open(endpoint, KEY_SET_VALUE)?;
        let name = stream.to_string();
        match app {
            Some(app) => key.set_string(name, app.to_string()),
            None => absent_as_none(key.remove_value(name)).map(drop),
        }
    }

    /// 只用于清理，不能把并发枚举的结果当成一致快照。只取值名，避免值变长打断枚举。
    pub fn streams(&self) -> Result<Vec<StreamKey>> {
        let mut keys = Vec::new();
        // 五个最多 20 位的十进制整数、四个分隔符和终止符。
        let mut name = [0; 5 * 20 + 5];
        for index in 0..u32::MAX {
            let mut len = name.len() as u32;
            // SAFETY: 键由 self 持有，len 是 name 的 UTF-16 容量，不读取值数据。
            let result = unsafe {
                RegEnumValueW(
                    HKEY(self.key.as_raw()),
                    index,
                    Some(PWSTR(name.as_mut_ptr())),
                    &raw mut len,
                    None,
                    None,
                    None,
                    None,
                )
            };
            match result {
                ERROR_NO_MORE_ITEMS => break,
                ERROR_MORE_DATA => continue,
                _ => result.ok()?,
            }
            if let Some(text) = name.get(..len as usize)
                && let Ok(key) = String::from_utf16_lossy(text).parse::<StreamKey>()
            {
                keys.push(key);
            }
        }
        Ok(keys)
    }
}

fn read(key: &Key, stream: StreamKey) -> Result<Option<App>> {
    let name = stream.to_string();
    // get_string 先查询长度再读数据；两次调用之间名称可能变长。
    let value = match key.get_string(&name) {
        Err(e) if e.code() == ERROR_MORE_DATA.to_hresult() => key.get_string(name),
        other => other,
    };
    absent_as_none(value)?
        .map(|s| s.parse().map_err(|_| ERROR_INVALID_DATA.into()))
        .transpose()
}

impl AsHandle for StreamConfirmations {
    fn as_handle(&self) -> BorrowedHandle<'_> {
        self.changed.as_handle()
    }
}

#[cfg(any(test, feature = "testing"))]
pub(super) mod testing {
    use super::{
        CURRENT_USER, EndpointId, KEY_SET_VALUE, Result, StreamKey, absent_as_none, open, path,
    };

    pub struct TestEndpoint(EndpointId);

    impl TestEndpoint {
        pub fn random() -> Result<Self> {
            let guid = windows::core::GUID::new()?;
            Ok(Self(EndpointId::from_u128(guid.to_u128())))
        }

        pub fn id(&self) -> EndpointId {
            self.0
        }

        pub fn corrupt_confirmation(&self, key: StreamKey) -> Result<()> {
            open(self.0, KEY_SET_VALUE)?.set_u32(key.to_string(), 0)
        }
    }

    impl Drop for TestEndpoint {
        fn drop(&mut self) {
            let removed = absent_as_none(CURRENT_USER.remove_tree(path(self.0)));
            assert!(removed.is_ok() || std::thread::panicking(), "{removed:?}");
        }
    }
}

#[cfg(test)]
mod tests;
