//! 只有该值为 DWORD 1 时视为关闭；缺少键或值、其他类型或数值都按开启（Windows 默认）处理。

use wavesprig_deploy::ports::{AudioProtection, PortError};
use windows::Win32::System::Registry::{KEY_QUERY_VALUE, KEY_SET_VALUE};
use windows_registry::Value;

use crate::error::port_error;
use crate::registry::{RegistryStore, absent_as_none, open};

const VALUE: &str = "DisableProtectedAudioDG";

impl AudioProtection for RegistryStore {
    fn protected(&self) -> Result<bool, PortError> {
        let value = open(self.hive, &self.audio_policy, KEY_QUERY_VALUE)
            .and_then(|key| key.get_value(VALUE));
        absent_as_none(value)
            .map(|value| value != Some(Value::from(1u32)))
            .map_err(|e| port_error(format_args!(r"read {}\{VALUE}", self.audio_policy), &e))
    }

    fn set_protected(&self, protected: bool) -> Result<(), PortError> {
        let write = || -> windows_registry::Result<()> {
            let key = open(self.hive, &self.audio_policy, KEY_SET_VALUE)?;
            if protected {
                absent_as_none(key.remove_value(VALUE)).map(drop)
            } else {
                key.set_u32(VALUE, 1)
            }
        };
        write().map_err(|e| {
            let verb = if protected { "delete" } else { "write" };
            port_error(format_args!(r"{verb} {}\{VALUE}", self.audio_policy), &e)
        })
    }
}
