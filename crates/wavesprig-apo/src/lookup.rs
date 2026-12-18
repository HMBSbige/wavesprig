//! 从 HKLM 查找托管效果；测试可注入 HKCU 下的临时根。

use std::path::PathBuf;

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
        let hosted =
            parse_guid(&text).ok_or_else(|| format!("{HOSTS_VALUE} is not a GUID: {text}"))?;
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

    pub(crate) fn device_class_server(&self, clsid: GUID) -> Option<PathBuf> {
        let class = self.open(APO_DEVICE_CLASS_KEY).ok()?;
        let server = wavesprig_registration::device_class_server(&class, &format!("{{{clsid:?}}}"))
            .ok()??;
        Some(server.path.into())
    }
}

fn class_key(clsid: GUID) -> String {
    format!(r"{CLSID_KEY}\{{{clsid:?}}}")
}

fn parse_guid(text: &str) -> Option<GUID> {
    let text = text.trim();
    let bare = text
        .strip_prefix('{')
        .and_then(|t| t.strip_suffix('}'))
        .unwrap_or(text);
    GUID::try_from(bare).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_guid_text() {
        let clsid = GUID::from_u128(0x12345678_9abc_4def_8123_456789abcdef);
        for text in [
            "{12345678-9ABC-4DEF-8123-456789ABCDEF}",
            "12345678-9abc-4def-8123-456789abcdef",
            " {12345678-9abc-4def-8123-456789abcdef} ",
        ] {
            assert_eq!(parse_guid(text), Some(clsid), "{text}");
        }
        for text in ["", "{}", "{12345678-9abc-4def-8123-456789abcde}", "x"] {
            assert_eq!(parse_guid(text), None, "{text}");
        }
    }
}
