use wavesprig_core::EndpointId;
use wavesprig_deploy::ports::{EffectStore, PortError};
use wavesprig_deploy::{DISABLE_SYSFX, FxSnapshot, FxValue, PropertyKey};
use windows::Win32::System::Registry::{
    KEY_ENUMERATE_SUB_KEYS, KEY_QUERY_VALUE, KEY_SET_VALUE, KEY_WOW64_64KEY,
};
use windows_registry::{Key, Type};

use crate::error::port_error;
use crate::registry::{Hive, RegistryLayout, absent_as_none, open, open_optional};

/// 管理员在 MMDevices 下没有创建子键的权限，只对已有 FxProperties 申请设置值权限。
pub struct RegistryEffectStore {
    hive: Hive,
    render: String,
}

impl RegistryEffectStore {
    pub fn new(layout: &RegistryLayout) -> Self {
        Self {
            hive: layout.hive,
            render: layout.render.clone(),
        }
    }

    fn path(&self, endpoint: EndpointId, sub: &str) -> String {
        format!(r"{}\{endpoint}\{sub}", self.render)
    }

    fn fx_path(&self, endpoint: EndpointId) -> String {
        self.path(endpoint, "FxProperties")
    }
}

fn to_fx(value: &windows_registry::Value) -> FxValue {
    FxValue::from_raw(value.ty().into(), value)
}

fn disable_flag(key: &Key, flags: &mut Vec<FxValue>) -> windows_registry::Result<()> {
    flags.extend(absent_as_none(key.get_value(DISABLE_SYSFX.to_string()))?.map(|v| to_fx(&v)));
    Ok(())
}

/// `FxProperties` 下的子存储（如 `{…}\User`、`{…}\Default`）里的停用标志，向下 `depth` 层。
fn sub_store_flags(
    key: &Key,
    depth: usize,
    flags: &mut Vec<FxValue>,
) -> windows_registry::Result<()> {
    if depth == 0 {
        return Ok(());
    }
    for name in key.keys()? {
        let Some(sub) = absent_as_none(
            key.options()
                .access((KEY_QUERY_VALUE | KEY_ENUMERATE_SUB_KEYS | KEY_WOW64_64KEY).0)
                .open(&name),
        )?
        else {
            continue;
        };
        disable_flag(&sub, flags)?;
        sub_store_flags(&sub, depth - 1, flags)?;
    }
    Ok(())
}

impl EffectStore for RegistryEffectStore {
    fn endpoints(&self) -> Result<Vec<EndpointId>, PortError> {
        let context = || format!("enumerate {}", self.render);
        let Some(root) = open_optional(
            self.hive,
            &self.render,
            KEY_ENUMERATE_SUB_KEYS | KEY_QUERY_VALUE,
        )
        .map_err(|e| port_error(context(), &e))?
        else {
            return Ok(Vec::new());
        };
        let mut endpoints = Vec::new();
        for name in root.keys().map_err(|e| port_error(context(), &e))? {
            let Ok(endpoint) = name.parse::<EndpointId>() else {
                continue;
            };
            let fx = open_optional(self.hive, &self.fx_path(endpoint), KEY_QUERY_VALUE)
                .map_err(|e| port_error(context(), &e))?;
            if fx.is_some() {
                endpoints.push(endpoint);
            }
        }
        Ok(endpoints)
    }

    fn snapshot(&self, endpoint: EndpointId) -> Result<FxSnapshot, PortError> {
        let path = self.fx_path(endpoint);
        let context = || format!("read {path}");
        let Some(fx) = open_optional(self.hive, &path, KEY_QUERY_VALUE | KEY_ENUMERATE_SUB_KEYS)
            .map_err(|e| port_error(context(), &e))?
        else {
            return Ok(FxSnapshot::default());
        };
        let mut flags = Vec::new();
        if let Some(properties) = open_optional(
            self.hive,
            &self.path(endpoint, "Properties"),
            KEY_QUERY_VALUE,
        )
        .map_err(|e| port_error(context(), &e))?
        {
            disable_flag(&properties, &mut flags).map_err(|e| port_error(context(), &e))?;
        }
        sub_store_flags(&fx, 2, &mut flags).map_err(|e| port_error(context(), &e))?;
        let values = fx.values().map_err(|e| port_error(context(), &e))?;
        Ok(FxSnapshot::from_raw(
            &flags,
            values.map(|(name, value)| (name, value.ty().into(), value)),
        ))
    }

    fn read(&self, endpoint: EndpointId, key: &PropertyKey) -> Result<Option<FxValue>, PortError> {
        let path = self.fx_path(endpoint);
        let context = || format!(r"read {path}\{key}");
        let Some(fx) = open_optional(self.hive, &path, KEY_QUERY_VALUE)
            .map_err(|e| port_error(context(), &e))?
        else {
            return Ok(None);
        };
        absent_as_none(fx.get_value(key.to_string()))
            .map(|value| value.as_ref().map(to_fx))
            .map_err(|e| port_error(context(), &e))
    }

    fn write(
        &self,
        endpoint: EndpointId,
        key: &PropertyKey,
        value: Option<&FxValue>,
    ) -> Result<(), PortError> {
        let path = self.fx_path(endpoint);
        let context = || format!(r"write {path}\{key}");
        let fx = open(self.hive, &path, KEY_SET_VALUE).map_err(|e| port_error(context(), &e))?;
        let name = key.to_string();
        match value {
            Some(value) => fx.set_bytes(name, Type::from(value.kind()), &value.to_raw()),
            None => absent_as_none(fx.remove_value(name)).map(drop),
        }
        .map_err(|e| port_error(context(), &e))
    }
}
