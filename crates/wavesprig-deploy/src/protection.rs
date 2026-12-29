//! 开启音频保护的前提：音频引擎不会再加载 WaveSprig。保护开启后 WaveSprig 无法加载，
//! 引擎仍按现有或缓存的效果链创建它时会反复失败，系统可能因此关闭该端点的全部音效。

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use wavesprig_core::EndpointId;

use crate::catalog::Catalog;
use crate::plan::contains_entry;
use crate::ports::{AudioService, PortError};
use crate::service::restarted_since_removal;
use crate::snapshot::FxSnapshot;
use crate::state::{AudioProcess, DeploymentState};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProtectionBlock {
    /// 这些端点有部署记录，或效果链中有 WaveSprig 条目。
    #[error("WaveSprig is still enabled on {} playback device(s)", endpoints.len())]
    Deployed { endpoints: Vec<EndpointId> },
    #[error("an interrupted deployment operation is pending")]
    Pending,
    #[error("audio service has not restarted since the chain references were removed")]
    NotRestarted,
    #[error("cannot tell whether the audio service has restarted: {error}")]
    RestartUnknown { error: PortError },
}

/// 只计算阻断原因与候选恢复基线，是否持久化由持有写锁的调用方决定。
pub(crate) fn protection_blocks<'a>(
    state: &DeploymentState,
    snapshots: impl Iterator<Item = (EndpointId, &'a FxSnapshot)>,
    catalog: &Catalog,
    audio: &dyn AudioService,
) -> (Vec<ProtectionBlock>, Option<AudioProcess>) {
    let endpoints: BTreeSet<EndpointId> = snapshots
        .filter(|(_, snapshot)| contains_entry(snapshot, catalog))
        .map(|(id, _)| id)
        .chain(state.endpoints.keys().copied())
        .collect();
    let mut blocks = Vec::new();
    if !endpoints.is_empty() {
        blocks.push(ProtectionBlock::Deployed {
            endpoints: endpoints.into_iter().collect(),
        });
    }
    if state.journal.is_some() {
        blocks.push(ProtectionBlock::Pending);
    }
    let (restarted, removal) =
        restarted_since_removal(audio, state.audio_process_at_removal, false);
    match restarted {
        Ok(true) => {}
        Ok(false) => blocks.push(ProtectionBlock::NotRestarted),
        Err(error) => blocks.push(ProtectionBlock::RestartUnknown { error }),
    }
    (blocks, removal)
}
