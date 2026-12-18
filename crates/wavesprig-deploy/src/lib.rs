#![forbid(unsafe_code)]

//! 部署规划只依赖效果快照和注册目录；事务、恢复和音频保护经 ports 访问系统。

mod catalog;
mod component;
pub mod helper;
mod key;
#[cfg(feature = "testing")]
pub mod memory;
mod plan;
pub mod ports;
mod protection;
mod service;
mod snapshot;
mod state;
mod txn;
mod value;

pub use catalog::{Catalog, Role, chain_clsids};
pub use component::{
    APO_CLSID, ApoProperties, ApoRegistration, ComponentRegistration, IID_AUDIO_PROCESSING_OBJECT,
    proxy_clsid,
};
pub use key::{
    COMPOSITE_SFX, DISABLE_SYSFX, ENTRY_KEYS, FX_SET, InvalidPropertyKey, LFX, PropertyKey, SFX,
    SFX_MODES, format_clsid, parse_clsid, pid,
};
pub use plan::{
    Assessment, Diff, DisablePlan, EffectChange, EnablePlan, Environment, Merge, Reason,
    SignatureStatus, adopt, assess, contains_entry, environment_reasons, plan_disable, plan_enable,
    plan_repair,
};
pub use protection::ProtectionBlock;
pub use service::{
    Command, DeployError, Deployer, DeploymentScan, Outcome, Recovery, Report, RetainReason,
    Retained, Status,
};
pub use snapshot::FxSnapshot;
pub use state::{
    AudioProcess, DeploymentState, EndpointRecord, Journal, Operation, StateFormatError, Step,
};
pub use txn::{Conflict, Rollback};
pub use value::{FxValue, kind};
