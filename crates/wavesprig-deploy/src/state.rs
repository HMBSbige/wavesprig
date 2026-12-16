use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wavesprig_core::EndpointId;

use crate::component::ComponentRegistration;
use crate::key::{PropertyKey, parse_clsid};
use crate::value::FxValue;

const STATE_FORMAT: u32 = 1;

/// 日志非空时，端点与组件仍为事务前的记录；提交时整体替换并清空日志。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeploymentState {
    pub format: u32,
    pub endpoints: BTreeMap<EndpointId, EndpointRecord>,
    pub components: BTreeMap<Uuid, ComponentRegistration>,
    // 允许显式 null，但缺少日志字段的记录不能视为已提交。
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub journal: Option<Journal>,
    /// 最近移除引用时可能仍缓存旧链的音频服务进程。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_process_at_removal: Option<AudioProcess>,
}

impl Default for DeploymentState {
    fn default() -> Self {
        Self {
            format: STATE_FORMAT,
            endpoints: BTreeMap::new(),
            components: BTreeMap::new(),
            journal: None,
            audio_process_at_removal: None,
        }
    }
}

impl DeploymentState {
    pub(crate) fn to_json(&self) -> String {
        serde_json::to_string(self).expect("deployment state is serializable")
    }

    pub fn from_json(text: &str) -> Result<Self, StateFormatError> {
        #[derive(Deserialize)]
        struct Header {
            format: u32,
        }
        let Header { format } = serde_json::from_str(text)?;
        if format != STATE_FORMAT {
            return Err(StateFormatError::Version(format));
        }
        Ok(serde_json::from_str(text)?)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioProcess {
    Pid(u32),
    Unknown,
}

#[derive(Debug, thiserror::Error)]
pub enum StateFormatError {
    #[error("unsupported deployment state format {0}")]
    Version(u32),
    #[error("cannot parse deployment state: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndpointRecord {
    pub reader_sid: String,
    /// 含未写入但规划依赖的键，None 表示原本不存在。
    pub original: BTreeMap<PropertyKey, Option<FxValue>>,
    /// 启用后的值，键集合与 `original` 相同。
    pub applied: BTreeMap<PropertyKey, Option<FxValue>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Enable,
    Disable,
    Uninstall,
    Update,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Journal {
    pub operation: Operation,
    pub steps: Vec<Step>,
}

/// 一次比较并交换：当前值等于 `old` 时写入 `new`，`None` 表示不存在。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "target", rename_all = "snake_case")]
pub enum Step {
    Effect {
        endpoint: EndpointId,
        key: PropertyKey,
        old: Option<FxValue>,
        new: Option<FxValue>,
    },
    Reader {
        endpoint: EndpointId,
        old: Option<String>,
        new: Option<String>,
    },
    // 组件注册跨多个值，且只涉及自有 CLSID；覆盖写入才能恢复中断的半成品。
    Component {
        clsid: Uuid,
        old: Option<Box<ComponentRegistration>>,
        new: Option<Box<ComponentRegistration>>,
    },
}

impl Step {
    pub(crate) fn effect_clsids(&self) -> impl Iterator<Item = Uuid> + '_ {
        let values = match self {
            Self::Effect { old, new, .. } => [old.as_ref(), new.as_ref()],
            _ => [None, None],
        };
        values
            .into_iter()
            .flatten()
            .flat_map(|value| match value {
                FxValue::String(text) => std::slice::from_ref(text),
                FxValue::MultiString(list) => list.as_slice(),
                _ => &[],
            })
            .filter_map(|text| parse_clsid(text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_complete_transaction_state() {
        let json = r#"{"format":1,"endpoints":{},"components":{},"journal":null}"#;
        let state = DeploymentState::from_json(json).unwrap();
        assert_eq!(state.to_json(), json);
        for field in ["endpoints", "components", "journal"] {
            let mut value: serde_json::Value = serde_json::from_str(json).unwrap();
            value.as_object_mut().unwrap().remove(field);
            assert!(
                DeploymentState::from_json(&value.to_string()).is_err(),
                "{field}"
            );
        }
    }
}
