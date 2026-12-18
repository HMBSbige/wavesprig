use wavesprig_deploy::ports::{AudioProtection, PortError};
use windows::Win32::System::Registry::{KEY_QUERY_VALUE, KEY_SET_VALUE};
use windows_registry::Type;

use crate::error::port_error;
use crate::registry::{Hive, RegistryLayout, absent_as_none, open, open_optional};

const VALUE: &str = "DisableProtectedAudioDG";

/// 只有该值为 DWORD 1 时视为关闭；缺少键或值、其他类型或数值都按开启（Windows 默认）处理。
pub struct RegistryAudioProtection {
    hive: Hive,
    path: String,
}

impl RegistryAudioProtection {
    pub fn new(layout: &RegistryLayout) -> Self {
        Self {
            hive: layout.hive,
            path: layout.audio_policy.clone(),
        }
    }
}

impl AudioProtection for RegistryAudioProtection {
    fn protected(&self) -> Result<bool, PortError> {
        let context = || format!(r"read {}\{VALUE}", self.path);
        let Some(key) = open_optional(self.hive, &self.path, KEY_QUERY_VALUE)
            .map_err(|e| port_error(context(), &e))?
        else {
            return Ok(true);
        };
        let value = absent_as_none(key.get_value(VALUE)).map_err(|e| port_error(context(), &e))?;
        Ok(!value.is_some_and(|v| v.ty() == Type::U32 && v[..] == 1u32.to_le_bytes()))
    }

    fn set_protected(&self, protected: bool) -> Result<(), PortError> {
        let write = || -> windows_registry::Result<()> {
            let key = open(self.hive, &self.path, KEY_SET_VALUE)?;
            if protected {
                absent_as_none(key.remove_value(VALUE)).map(drop)
            } else {
                key.set_u32(VALUE, 1)
            }
        };
        write().map_err(|e| {
            let verb = if protected { "delete" } else { "write" };
            port_error(format_args!(r"{verb} {}\{VALUE}", self.path), &e)
        })
    }
}
