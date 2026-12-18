//! 部署领域访问外部存储与系统服务的端口。

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wavesprig_core::EndpointId;

use crate::component::{ApoRegistration, ComponentRegistration};
use crate::key::PropertyKey;
use crate::snapshot::FxSnapshot;
use crate::value::FxValue;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortError {
    pub kind: PortErrorKind,
    /// HRESULT，Win32 错误按 HRESULT_FROM_WIN32 换算。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<u32>,
    pub message: String,
}

impl fmt::Display for PortError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)?;
        match self.code {
            Some(code) => write!(f, " (0x{code:08X})"),
            None => Ok(()),
        }
    }
}

impl std::error::Error for PortError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PortErrorKind {
    AccessDenied,
    Timeout,
    Other,
}

impl PortError {
    pub fn new(kind: PortErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            code: None,
            message: message.into(),
        }
    }

    #[must_use]
    pub fn with_code(self, code: u32) -> Self {
        Self {
            code: Some(code),
            ..self
        }
    }

    pub fn other(message: impl Into<String>) -> Self {
        Self::new(PortErrorKind::Other, message)
    }
}

pub trait EffectStore {
    fn endpoints(&self) -> Result<Vec<EndpointId>, PortError>;
    /// 端点或其效果存储不存在时返回 `store_present == false` 的空快照。
    fn snapshot(&self, endpoint: EndpointId) -> Result<FxSnapshot, PortError>;
    fn read(&self, endpoint: EndpointId, key: &PropertyKey) -> Result<Option<FxValue>, PortError>;
    /// `None` 表示删除该值；删除不存在的值视为成功。
    fn write(
        &self,
        endpoint: EndpointId,
        key: &PropertyKey,
        value: Option<&FxValue>,
    ) -> Result<(), PortError>;
}

pub trait StateStore {
    fn load_state(&self) -> Result<Option<String>, PortError>;
    /// 原子替换；None 清除状态及空的读者父键，保留上次操作结果。
    fn save_state(&self, json: Option<&str>) -> Result<(), PortError>;
    fn reader(&self, endpoint: EndpointId) -> Result<Option<String>, PortError>;
    fn set_reader(&self, endpoint: EndpointId, sid: Option<&str>) -> Result<(), PortError>;
    fn readers(&self) -> Result<Vec<EndpointId>, PortError>;
    fn last_operation(&self) -> Result<Option<String>, PortError>;
    fn save_last_operation(&self, json: &str) -> Result<(), PortError>;
}

pub trait ComponentRegistry {
    /// 注册不完整时也返回已读到的部分，缺失字段取默认值，以便与目标比较。
    fn read(&self, clsid: Uuid) -> Result<Option<ComponentRegistration>, PortError>;
    fn write(
        &self,
        clsid: Uuid,
        registration: Option<&ComponentRegistration>,
    ) -> Result<(), PortError>;
    /// 常规 COM 注册的服务器不可用时，优先选 APO 设备类中驱动版本最新的可用实例。
    fn find(&self, clsid: Uuid) -> Result<Option<ApoRegistration>, PortError>;
}

pub trait ModuleProbe {
    /// 无法判断时返回错误，调用方应按“已加载”处理。
    fn is_loaded(&self, path: &str) -> Result<bool, PortError>;
}

pub trait AudioService {
    /// 承载音频服务的进程 ID；服务没有进程时为 `None`。
    fn process_id(&self) -> Result<Option<u32>, PortError>;
}

/// 保护开启时音频进程只加载带微软签名链的 APO。
pub trait AudioProtection {
    /// 只有该值为 DWORD 1 时视为关闭。
    fn protected(&self) -> Result<bool, PortError>;
    /// 关闭即写入 DWORD 1；开启即删除该值，恢复 Windows 默认。
    fn set_protected(&self, protected: bool) -> Result<(), PortError>;
}

pub trait ServiceControl {
    /// 失败时另给一个 timeout 尽力恢复原有服务。
    fn restart_audio(&self, timeout: Duration) -> Result<ServiceReport, PortError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceState {
    Running,
    Stopped,
    Pending,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceReport {
    /// 实际停止过的服务，按停止顺序（依赖服务在前）。
    pub stopped: Vec<String>,
    pub final_states: BTreeMap<String, ServiceState>,
    /// 按发生顺序的失败：首个使重启中止，其后是尽力恢复运行时的失败。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<ServiceFailure>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceFailure {
    pub service: String,
    pub step: ServiceStep,
    pub error: PortError,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceStep {
    Stop,
    Start,
    Restore,
}
