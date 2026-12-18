#![forbid(unsafe_code)]

//! 按端点识别流来源。排除法和启动对照只收窄候选；电平匹配只给推测，须显式允许才参与采集。
//! 多进程或无法识别的会话合算一个未知候选。用户确认优先，只对当前流代次有效。

mod attribution;
mod identifier;
mod matching;
mod rule;
mod snapshot;
mod start;

pub use attribution::{Attribution, Candidates, ConfirmedBy, Status};
pub use identifier::{AUDIBLE_PEAK, Identifier};
pub use rule::{CaptureMode, CaptureRule, Decision, decide};
pub use snapshot::{Session, SessionActivated, SessionId, SessionState, Snapshot};
