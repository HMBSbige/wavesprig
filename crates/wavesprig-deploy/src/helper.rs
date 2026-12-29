//! 提权助手与调用方共用的 JSON 结果及退出码。

use serde::{Deserialize, Serialize};
use wavesprig_core::{EndpointId, EndpointState};

use crate::component::ComponentRegistration;
use crate::plan::{Assessment, Environment, SignatureStatus};
use crate::ports::{PortError, ServiceReport, StateStore};
use crate::service::{DeployError, Outcome, Report, Status};
use crate::state::Operation;

pub const SETUP_ARG: &str = "--setup";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Enable,
    Disable,
    Recover,
    Uninstall,
    RestartAudio,
    Update,
    AudioProtection,
}

/// 结果类别，与进程退出码一一对应。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum Exit {
    Success = 0,
    Failed = 1,
    /// 命令行用法错误，由参数解析器直接输出，没有 JSON 结果。
    Usage = 2,
    NotElevated = 3,
    Refused = 4,
    Conflict = 6,
    Store = 7,
    Busy = 8,
    InvalidArgument = 9,
    InvalidDll = 10,
    ServiceFailed = 11,
    /// 注销或清理未完成，重启音频服务后须再次卸载。
    RestartRequired = 12,
}

impl Exit {
    pub const ALL: [Self; 12] = [
        Self::Success,
        Self::Failed,
        Self::Usage,
        Self::NotElevated,
        Self::Refused,
        Self::Conflict,
        Self::Store,
        Self::Busy,
        Self::InvalidArgument,
        Self::InvalidDll,
        Self::ServiceFailed,
        Self::RestartRequired,
    ];

    pub const fn code(self) -> u8 {
        self as u8
    }

    pub fn from_code(code: u32) -> Option<Self> {
        Self::ALL.into_iter().find(|e| u32::from(e.code()) == code)
    }

    pub fn of(report: &Report) -> Self {
        match &report.result {
            Status::Succeeded {
                outcome:
                    Outcome::Uninstalled {
                        retained: Some(_), ..
                    },
                ..
            } => Self::RestartRequired,
            Status::Succeeded { .. } => Self::Success,
            Status::Failed { error } => match error {
                DeployError::Refused { .. } | DeployError::ProtectionRefused { .. } => {
                    Self::Refused
                }
                DeployError::Conflict { .. } => Self::Conflict,
                DeployError::Store { .. }
                | DeployError::State { .. }
                | DeployError::RecoveryIncomplete { .. } => Self::Store,
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Output {
    pub command: Action,
    pub exit: Exit,
    /// 用于匹配本次部署的结果。
    pub pid: u32,
    /// 完成时刻，Unix 秒。
    pub finished_at: u64,
    /// 没有部署报告时的错误详情。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<PortError>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report: Option<Report>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub install: Option<InstallInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service: Option<ServiceReport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<Note>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Note {
    StaleVersionKept {
        path: String,
        error: PortError,
    },
    /// 未完成的事务可能仍引用旧版本。
    CleanupDeferred,
    CleanupFailed {
        error: PortError,
    },
    RestartBaselineUnknown {
        error: PortError,
    },
    NotSaved {
        error: PortError,
    },
}

impl Output {
    pub fn from_json(text: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(text)
    }

    pub fn load(store: &dyn StateStore) -> Result<Option<Self>, PortError> {
        store
            .last_operation()?
            .map(|json| {
                Self::from_json(&json)
                    .map_err(|e| PortError::other(format!("cannot parse the last operation: {e}")))
            })
            .transpose()
    }

    pub fn save(&self, store: &dyn StateStore) -> Result<(), PortError> {
        let json = serde_json::to_string(self)
            .map_err(|e| PortError::other(format!("cannot serialize the last operation: {e}")))?;
        store.save_last_operation(&json)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallInfo {
    pub path: String,
    pub hash: String,
    pub reused: bool,
    pub signature: SignatureStatus,
    pub audio_process_protected: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DllView {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature: Option<SignatureStatus>,
    /// 静态检查或签名校验发现的问题。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<PortError>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusView {
    pub elevated: bool,
    pub audio_process_protected: bool,
    pub dll: DllView,
    pub components: Vec<ComponentRegistration>,
    pub pending: Option<Operation>,
    pub last_operation: Option<Output>,
    /// 活动端点与有部署记录的端点。
    pub endpoints: Vec<EndpointView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndpointView {
    pub id: EndpointId,
    pub name: String,
    pub device: String,
    pub state: Option<EndpointState>,
    pub is_default: bool,
    pub recorded: bool,
    pub assessment: Assessment,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanView {
    pub endpoint: EndpointId,
    pub name: Option<String>,
    pub environment: Environment,
    pub dll: DllView,
    pub assessment: Assessment,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::MemorySystem;
    use serde_json::json;

    #[test]
    fn helper_exit_codes_match_cli() {
        for (exit, code) in Exit::ALL
            .into_iter()
            .zip([0, 1, 2, 3, 4, 6, 7, 8, 9, 10, 11, 12])
        {
            assert_eq!(Exit::from_code(code), Some(exit));
            assert_eq!(u32::from(exit.code()), code);
        }
        assert_eq!(Exit::from_code(5), None);
        assert_eq!(Exit::from_code(13), None);
        assert_eq!(Exit::from_code(0xC000_0005), None);
    }

    #[test]
    fn output_json_is_compact_and_stable() {
        let simple = json!({"command": "restart_audio", "exit": "success", "pid": 4242, "finished_at": 1_765_000_000});
        let uninstall = json!({
            "command": "uninstall",
            "exit": "restart_required",
            "pid": 4242,
            "finished_at": 1_765_000_000,
            "report": {
                "operation": "uninstall",
                "endpoint": null,
                "recovered": {"operation": "enable", "conflicts": []},
                "status": "succeeded",
                "outcome": {
                    "kind": "uninstalled",
                    "endpoints": ["{0a000000-0000-4000-8000-000000000001}"],
                    "retained": {
                        "server_paths": [r"C:\x\wavesprig_apo.dll"],
                        "reasons": [{"kind": "loaded"}, {"kind": "not_restarted"}]
                    }
                },
                "changed": true
            }
        });
        let failure = json!({
            "command": "enable", "exit": "store", "pid": 4242, "finished_at": 1_765_000_000,
            "report": {
                "operation": "enable", "endpoint": "{0a000000-0000-4000-8000-000000000001}",
                "recovered": null, "status": "failed",
                "error": {
                    "code": "store",
                    "error": {"kind":"access_denied", "message":"write State", "code":0x8007_0005u32},
                    "rollback": {"conflicts":[], "error":null}
                }
            }
        });
        let install = json!({
            "command": "update", "exit": "success", "pid": 4242, "finished_at": 1_765_000_000,
            "install": {
                "path": r"C:\x\wavesprig_apo.dll", "hash": "ab12", "reused": true,
                "signature": "unsigned", "audio_process_protected": false
            }
        });
        let service = json!({
            "command": "restart_audio", "exit": "service_failed", "pid": 4242, "finished_at": 1_765_000_000,
            "service": {
                "stopped": ["AudioSrv"],
                "final_states": {"AudioSrv": "stopped"},
                "failures": [{
                    "service": "AudioSrv", "step": "start",
                    "error": {"kind": "other", "message": "start AudioSrv", "code": 0x8007_041du32}
                }]
            }
        });
        for (expected, exit) in [
            (simple, Exit::Success),
            (install, Exit::Success),
            (service, Exit::ServiceFailed),
            (uninstall, Exit::RestartRequired),
            (failure, Exit::Store),
        ] {
            let out: Output = serde_json::from_value(expected.clone()).unwrap();
            assert_eq!(out.exit, exit);
            if let Some(report) = &out.report {
                assert_eq!(Exit::of(report), exit);
            }
            assert_eq!(serde_json::to_value(out).unwrap(), expected);
        }
    }

    #[test]
    fn last_operation_is_saved_and_loaded() {
        let system = MemorySystem::default();
        assert_eq!(Output::load(&system).unwrap(), None);
        let out =
            Output::from_json(r#"{"command":"disable","exit":"success","pid":42,"finished_at":1}"#)
                .unwrap();
        out.save(&system).unwrap();
        assert_eq!(Output::load(&system).unwrap(), Some(out));
        system.save_last_operation("{}").unwrap();
        assert!(Output::load(&system).is_err());
    }
}
