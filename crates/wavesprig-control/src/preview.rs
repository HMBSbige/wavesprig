//! 只试听选中的一条流，以 RAW 模式送回同一端点。

use std::collections::BTreeSet;
use std::sync::Arc;

use wavesprig_core::{EndpointId, StreamKey};
use wavesprig_deploy::ports::PortError;
use wavesprig_identify::{CaptureMode, CaptureRule};
use wavesprig_session::{
    CaptureScope, EndpointChoice, Phase, Session, SessionConfig, SettingsSource,
};
use wavesprig_settings::RouteSettings;
use wavesprig_win::{Endpoints, Player, PlayerError, port_error, raw_supported};

const SESSION_NAME: &str = "WaveSprig";

pub(crate) trait PreviewPort: Send + Sync {
    fn supports_raw(&self, endpoint: EndpointId) -> Result<bool, PortError>;
    /// 开始试听，返回时已在播放。释放返回值即停止。
    fn start(
        &self,
        endpoint: EndpointId,
        stream: StreamKey,
    ) -> Result<Box<dyn Previewing>, PreviewError>;
}

pub(crate) trait Previewing: Send {
    fn failure(&self) -> Option<PortError>;
}

#[derive(Debug)]
pub(crate) enum PreviewError {
    RawUnsupported,
    Failed(PortError),
}

pub(crate) fn system_preview() -> Arc<dyn PreviewPort> {
    Arc::new(SystemPreview)
}

struct SystemPreview;

impl PreviewPort for SystemPreview {
    fn supports_raw(&self, endpoint: EndpointId) -> Result<bool, PortError> {
        let endpoints = Endpoints::new().map_err(|e| port_error("access audio endpoints", &e))?;
        raw_supported(&endpoints, endpoint).map_err(|e| port_error("check raw playback", &e))
    }

    fn start(
        &self,
        endpoint: EndpointId,
        stream: StreamKey,
    ) -> Result<Box<dyn Previewing>, PreviewError> {
        let player = Player::start(endpoint, SESSION_NAME).map_err(|e| match e {
            PlayerError::RawUnsupported => PreviewError::RawUnsupported,
            PlayerError::Os(e) => PreviewError::Failed(port_error("start playback", &e)),
            other => PreviewError::Failed(PortError::other(other.to_string())),
        })?;
        let feed = player.feed();
        let session = Session::start(
            SessionConfig {
                endpoint: EndpointChoice::Fixed(endpoint),
                sample_rate: player.sample_rate(),
                settings: SettingsSource::Fixed(RouteSettings::default()),
                scope: CaptureScope {
                    rule: CaptureRule {
                        mode: CaptureMode::PerStream,
                        ..CaptureRule::default()
                    },
                    streams: BTreeSet::from([stream]),
                },
            },
            move |block| {
                let mut stereo = vec![0.0; block.frames * block.channels()];
                block.write_interleaved(&mut stereo);
                feed.push(stereo);
                Ok(())
            },
        )
        .map_err(|e| PreviewError::Failed(crate::start_error(e)))?;
        Ok(Box::new(Playing { session, player }))
    }
}

// 先释放会话，停止投递后再释放播放器。
struct Playing {
    session: Session,
    player: Player,
}

impl Previewing for Playing {
    fn failure(&self) -> Option<PortError> {
        if let Some(error) = self.player.failure() {
            return Some(port_error("play", &error));
        }
        match self.session.status().phase() {
            Phase::Error(error) => Some(PortError::other(error.to_string())),
            _ => None,
        }
    }
}
