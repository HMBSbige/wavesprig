//! 从 HKLM 查找托管效果；测试可注入 HKCU 下的临时根。

use wavesprig_core::apo::{APO_DEVICE_CLASS_KEY, CLSID_KEY, HOSTS_VALUE};
use windows::core::GUID;
use windows_registry::{CURRENT_USER, Key, LOCAL_MACHINE};

#[derive(Clone)]
pub(crate) struct Machine(Option<String>);

impl Machine {
    pub(crate) const SYSTEM: Self = Self(None);

    #[cfg(test)]
    pub(crate) fn under(root: &str) -> Self {
        Self(Some(root.to_owned()))
    }

    fn open(&self, path: &str) -> windows_registry::Result<Key> {
        match &self.0 {
            None => LOCAL_MACHINE.open(path),
            Some(root) => CURRENT_USER.open(format!(r"{root}\{path}")),
        }
    }

    /// 拒绝自身和其他代理，防止循环托管或重复分流。
    pub(crate) fn hosted(&self, proxy: GUID) -> Result<GUID, String> {
        let text = self
            .open(&class_key(proxy))
            .and_then(|key| key.get_string(HOSTS_VALUE))
            .map_err(|e| format!("no {HOSTS_VALUE}: {e}"))?;
        let hosted = text
            .strip_circumfix('{', '}')
            .and_then(|text| GUID::try_from(text).ok())
            .ok_or_else(|| format!("{HOSTS_VALUE} is not a GUID: {text}"))?;
        if hosted == crate::com::CLSID || hosted == proxy {
            return Err(format!("{HOSTS_VALUE} points to WaveSprig itself: {text}"));
        }
        if self
            .open(&class_key(hosted))
            .and_then(|key| key.get_type(HOSTS_VALUE))
            .is_ok()
        {
            return Err(format!("{HOSTS_VALUE} points to another proxy: {text}"));
        }
        Ok(hosted)
    }

    pub(crate) fn device_class_server(&self, clsid: GUID) -> Option<String> {
        let class = self.open(APO_DEVICE_CLASS_KEY).ok()?;
        let server = wavesprig_registration::device_class_server(&class, &format!("{{{clsid:?}}}"))
            .ok()??;
        Some(server.path)
    }
}

fn class_key(clsid: GUID) -> String {
    format!(r"{CLSID_KEY}\{{{clsid:?}}}")
}
