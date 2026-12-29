//! 状态与结果各为单个 `REG_SZ`，写入即原子替换。

use wavesprig_core::EndpointId;
use wavesprig_core::apo::{READER_SID, READERS_SUBKEY};
use wavesprig_deploy::ports::{PortError, StateStore};
use windows::Win32::System::Registry::{KEY_ENUMERATE_SUB_KEYS, KEY_QUERY_VALUE, KEY_SET_VALUE};

use crate::error::port_error;
use crate::registry::{
    DELETE, RegistryStore, RegistryView, absent_as_none, create, open, open_optional,
    read_registry_string,
};

const STATE: &str = "State";
const LAST_OPERATION: &str = "LastOperation";

impl RegistryStore {
    fn endpoints_path(&self) -> String {
        format!(r"{}\{READERS_SUBKEY}", self.state)
    }

    fn read_string(&self, path: &str, name: &str) -> Result<Option<String>, PortError> {
        read_registry_string(self.hive, RegistryView::Native, path, name)
            .map_err(|e| port_error(format_args!(r"read {path}\{name}"), &e))
    }

    fn clear_state(&self) -> Result<(), PortError> {
        let clear = || -> windows_registry::Result<()> {
            let Some(root) = open_optional(
                self.hive,
                &self.state,
                DELETE | KEY_ENUMERATE_SUB_KEYS | KEY_QUERY_VALUE | KEY_SET_VALUE,
            )?
            else {
                return Ok(());
            };
            if let Some(endpoints) = open_optional(
                self.hive,
                &self.endpoints_path(),
                KEY_ENUMERATE_SUB_KEYS | KEY_QUERY_VALUE,
            )? && endpoints.keys()?.next().is_none()
            {
                absent_as_none(root.remove_tree(READERS_SUBKEY))?;
            }
            // State 包含回滚日志，删除它是最后的提交点。
            absent_as_none(root.remove_value(STATE))?;
            Ok(())
        };
        clear().map_err(|e| port_error(format_args!("clear state under {}", self.state), &e))
    }

    fn write_string(&self, path: &str, name: &str, value: &str) -> Result<(), PortError> {
        create(self.hive, path, KEY_SET_VALUE)
            .and_then(|key| key.set_string(name, value))
            .map_err(|e| port_error(format_args!(r"write {path}\{name}"), &e))
    }
}

impl StateStore for RegistryStore {
    fn load_state(&self) -> Result<Option<String>, PortError> {
        self.read_string(&self.state, STATE)
    }

    fn save_state(&self, json: Option<&str>) -> Result<(), PortError> {
        let Some(json) = json else {
            return self.clear_state();
        };
        self.write_string(&self.state, STATE, json)
    }

    fn reader(&self, endpoint: EndpointId) -> Result<Option<String>, PortError> {
        self.read_string(
            &format!(r"{}\{endpoint}", self.endpoints_path()),
            READER_SID,
        )
    }

    fn set_reader(&self, endpoint: EndpointId, sid: Option<&str>) -> Result<(), PortError> {
        let parent = self.endpoints_path();
        if let Some(sid) = sid {
            return self.write_string(&format!(r"{parent}\{endpoint}"), READER_SID, sid);
        }
        let removed = open(
            self.hive,
            &parent,
            DELETE | KEY_ENUMERATE_SUB_KEYS | KEY_QUERY_VALUE,
        )
        .and_then(|key| key.remove_tree(endpoint.to_string()));
        absent_as_none(removed)
            .map(drop)
            .map_err(|e| port_error(format_args!(r"delete {parent}\{endpoint}"), &e))
    }

    fn readers(&self) -> Result<Vec<EndpointId>, PortError> {
        let path = self.endpoints_path();
        let context = || format!("enumerate {path}");
        let Some(key) = open_optional(self.hive, &path, KEY_ENUMERATE_SUB_KEYS | KEY_QUERY_VALUE)
            .map_err(|e| port_error(context(), &e))?
        else {
            return Ok(Vec::new());
        };
        let mut readers = Vec::new();
        for name in key.keys().map_err(|e| port_error(context(), &e))? {
            if let Ok(endpoint) = name.parse::<EndpointId>()
                && self.reader(endpoint)?.is_some()
            {
                readers.push(endpoint);
            }
        }
        Ok(readers)
    }

    fn last_operation(&self) -> Result<Option<String>, PortError> {
        self.read_string(&self.state, LAST_OPERATION)
    }

    fn save_last_operation(&self, json: &str) -> Result<(), PortError> {
        self.write_string(&self.state, LAST_OPERATION, json)
    }
}
