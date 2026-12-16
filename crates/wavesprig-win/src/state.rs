use wavesprig_core::EndpointId;
use wavesprig_core::apo::{READER_SID, READERS_SUBKEY};
use wavesprig_deploy::ports::{PortError, StateStore};
use windows::Win32::System::Registry::{KEY_ENUMERATE_SUB_KEYS, KEY_QUERY_VALUE, KEY_SET_VALUE};

use crate::error::port_error;
use crate::registry::{
    DELETE, Hive, RegistryLayout, RegistryView, absent_as_none, create, open_optional,
    read_registry_string,
};

const STATE: &str = "State";
const LAST_OPERATION: &str = "LastOperation";

/// 状态与结果各为单个 `REG_SZ`，写入即原子替换。
pub struct RegistryStateStore {
    hive: Hive,
    root: String,
}

impl RegistryStateStore {
    pub fn new(layout: &RegistryLayout) -> Self {
        Self {
            hive: layout.hive,
            root: layout.state.clone(),
        }
    }

    fn endpoints_path(&self) -> String {
        format!(r"{}\{READERS_SUBKEY}", self.root)
    }

    fn read_string(&self, path: &str, name: &str) -> Result<Option<String>, PortError> {
        read_registry_string(self.hive, RegistryView::Native, path, name)
            .map_err(|e| port_error(format_args!(r"read {path}\{name}"), e))
    }

    fn clear_state(&self) -> Result<(), PortError> {
        let context = || format!(r"clear state under {}", self.root);
        let clear = || -> windows_registry::Result<()> {
            let Some(root) = open_optional(
                self.hive,
                &self.root,
                DELETE | KEY_ENUMERATE_SUB_KEYS | KEY_QUERY_VALUE | KEY_SET_VALUE,
            )?
            else {
                return Ok(());
            };
            absent_as_none(root.remove_value(STATE))?;
            if let Some(endpoints) = open_optional(
                self.hive,
                &self.endpoints_path(),
                KEY_ENUMERATE_SUB_KEYS | KEY_QUERY_VALUE,
            )? && endpoints.keys()?.next().is_none()
            {
                absent_as_none(root.remove_tree(READERS_SUBKEY))?;
            }
            Ok(())
        };
        clear().map_err(|e| port_error(context(), e))
    }

    fn write_string(&self, path: &str, name: &str, value: &str) -> Result<(), PortError> {
        let context = || format!(r"write {path}\{name}");
        create(self.hive, path, KEY_SET_VALUE)
            .and_then(|key| key.set_string(name, value))
            .map_err(|e| port_error(context(), e))
    }
}

impl StateStore for RegistryStateStore {
    fn load_state(&self) -> Result<Option<String>, PortError> {
        self.read_string(&self.root, STATE)
    }

    fn save_state(&self, json: Option<&str>) -> Result<(), PortError> {
        let Some(json) = json else {
            return self.clear_state();
        };
        self.write_string(&self.root, STATE, json)
    }

    fn reader(&self, endpoint: EndpointId) -> Result<Option<String>, PortError> {
        self.read_string(
            &format!(r"{}\{endpoint}", self.endpoints_path()),
            READER_SID,
        )
    }

    fn set_reader(&self, endpoint: EndpointId, sid: Option<&str>) -> Result<(), PortError> {
        let parent = self.endpoints_path();
        match sid {
            Some(sid) => self.write_string(&format!(r"{parent}\{endpoint}"), READER_SID, sid),
            None => {
                let context = || format!(r"delete {parent}\{endpoint}");
                let Some(key) = open_optional(
                    self.hive,
                    &parent,
                    DELETE | KEY_ENUMERATE_SUB_KEYS | KEY_QUERY_VALUE,
                )
                .map_err(|e| port_error(context(), e))?
                else {
                    return Ok(());
                };
                absent_as_none(key.remove_tree(endpoint.to_string()))
                    .map(drop)
                    .map_err(|e| port_error(context(), e))
            }
        }
    }

    fn readers(&self) -> Result<Vec<EndpointId>, PortError> {
        let path = self.endpoints_path();
        let context = || format!("enumerate {path}");
        let Some(key) = open_optional(self.hive, &path, KEY_ENUMERATE_SUB_KEYS | KEY_QUERY_VALUE)
            .map_err(|e| port_error(context(), e))?
        else {
            return Ok(Vec::new());
        };
        let mut readers = Vec::new();
        for name in key.keys().map_err(|e| port_error(context(), e))? {
            if let Ok(endpoint) = name.parse::<EndpointId>()
                && self.reader(endpoint)?.is_some()
            {
                readers.push(endpoint);
            }
        }
        Ok(readers)
    }

    fn last_operation(&self) -> Result<Option<String>, PortError> {
        self.read_string(&self.root, LAST_OPERATION)
    }

    fn save_last_operation(&self, json: &str) -> Result<(), PortError> {
        self.write_string(&self.root, LAST_OPERATION, json)
    }
}
