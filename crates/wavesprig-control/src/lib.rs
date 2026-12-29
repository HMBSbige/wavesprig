#![cfg_attr(not(test), forbid(unsafe_code))]

//! 界面只发命令、读取快照；控制线程负责系统访问和后台会话。

mod controller;
mod diagnostics;
mod elevate;
mod health;
mod instance;
mod inventory;
mod model;
mod monitor;
mod obs;
mod preferences;
mod preview;
mod record;
mod settings;
#[cfg(test)]
mod testing;
mod update;

use std::io;
use std::path::{Path, PathBuf};

pub use controller::{Config, Controller};
pub use health::{Health, Tone};
pub use instance::{Instance, WINDOW_TITLE};
pub use model::*;
pub use wavesprig_core::{
    App, AppName, ChannelMask, EndpointId, EndpointState, OutputLayout, StreamFormat, StreamKey,
};
pub use wavesprig_deploy::helper::{Exit, Output};
pub use wavesprig_deploy::ports::{PortError, PortErrorKind};
pub use wavesprig_deploy::{Operation, ProtectionBlock, Reason, SignatureStatus};
pub use wavesprig_identify::{CaptureMode, CaptureRule};
pub use wavesprig_session::{AttributionStatus, ConfirmedBy, RunningApp, StreamState};
pub use wavesprig_settings::{
    CEILING_DB_RANGE, FOLD_GAIN_DB_RANGE, LATENCY_MS_RANGE, LFE_FOLD_DEFAULT_DB,
    OUTPUT_GAIN_DB_RANGE, RouteSettings, Settings, VolumeFollow,
};
pub use wavesprig_transport::FailureCode;
/// 界面按当前缩放直接调用：只读系统图标资源，每种尺寸只取一次。
pub use wavesprig_win::shield_icon;

pub fn system_languages() -> Vec<String> {
    wavesprig_win::ui_languages().unwrap_or_default()
}

fn start_error(error: wavesprig_session::StartError) -> PortError {
    match error {
        wavesprig_session::StartError::Os(error) => error,
        wavesprig_session::StartError::SampleRate(_) => PortError::other(error.to_string()),
    }
}

fn create_output_dir(parent: &Path) -> io::Result<PathBuf> {
    std::fs::create_dir_all(parent)?;
    let name = wavesprig_win::local_timestamp();
    let mut dir = parent.join(&name);
    let mut n = 1;
    while let Err(e) = std::fs::create_dir(&dir) {
        if e.kind() != io::ErrorKind::AlreadyExists {
            return Err(e);
        }
        n += 1;
        dir = parent.join(format!("{name}-{n}"));
    }
    Ok(dir)
}
