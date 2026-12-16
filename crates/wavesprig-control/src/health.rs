//! 健康状态归并：由端点状态、部署评估、Hub 观察与端点峰值得出一个结论与可用的部署操作。

use std::time::{Duration, Instant};

use wavesprig_core::EndpointState;
use wavesprig_deploy::ports::PortError;
use wavesprig_transport::FailureCode;

use crate::model::{Action, ApoFailure, Deployment, HubView};

const BYPASS_AFTER: Duration = Duration::from_secs(3);
const QUIET_RESET: Duration = Duration::from_secs(3);
/// 低于约 -100 dBFS 视为无声，滤掉抖动与非规格化数。
const AUDIBLE_PEAK: f32 = 1e-5;
pub(crate) const FAILURE_RECENT: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Health {
    Unavailable {
        state: Option<EndpointState>,
        deployed: bool,
    },
    Pending,
    Overridden,
    /// 端点的音效被停用，系统不加载任何效果。
    EffectsDisabled,
    NotEnabled {
        deployment: Deployment,
    },
    Unrecorded,
    /// 已启用，但音频保护处于开启状态：音频服务下次重启后 WaveSprig 会加载失败。
    ProtectionRestored,
    Waiting,
    Receiving {
        streams: usize,
    },
    Bypassed {
        hub_present: bool,
    },
    ApoFailure {
        code: FailureCode,
        hresult: i32,
    },
    Unknown {
        error: PortError,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Neutral,
    Good,
    Info,
    Warning,
    Error,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Inputs<'a> {
    pub(crate) state: Option<EndpointState>,
    pub(crate) deployment: &'a Deployment,
    pub(crate) effects_disabled: bool,
    pub(crate) pending: bool,
    pub(crate) protected: bool,
    pub(crate) hub: Option<&'a HubView>,
    pub(crate) bypassing: bool,
    pub(crate) recent_failure: Option<ApoFailure>,
}

pub(crate) fn classify(input: &Inputs<'_>) -> Health {
    if input.pending {
        return Health::Pending;
    }
    if input.state != Some(EndpointState::Active) {
        return Health::Unavailable {
            state: input.state,
            deployed: input.deployment.deployed(),
        };
    }
    match input.deployment {
        Deployment::Unknown { error } => {
            return Health::Unknown {
                error: error.clone(),
            };
        }
        Deployment::Ready | Deployment::Unsupported { .. } => {
            return Health::NotEnabled {
                deployment: input.deployment.clone(),
            };
        }
        Deployment::Overridden => return Health::Overridden,
        Deployment::Unrecorded => return Health::Unrecorded,
        Deployment::Enabled | Deployment::Modified { .. } => {}
    }
    if input.protected {
        return Health::ProtectionRestored;
    }
    if input.effects_disabled {
        return Health::EffectsDisabled;
    }
    let streams = input.hub.map_or(0, |h| h.receiving);
    if streams > 0 {
        return Health::Receiving { streams };
    }
    if let Some(failure) = input.recent_failure {
        return Health::ApoFailure {
            code: failure.code,
            hresult: failure.hresult,
        };
    }
    if input.bypassing {
        return Health::Bypassed {
            hub_present: input.hub.is_some(),
        };
    }
    Health::Waiting
}

/// 追踪“端点有声音却没有流”持续了多久；短暂的停顿不打断计时。
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct BypassTracker {
    since: Option<Instant>,
    last_audible: Option<Instant>,
}

impl BypassTracker {
    /// 记录一次观察，返回是否已持续 [`BYPASS_AFTER`]。只有打开而没有数据的流不算有流经过。
    pub(crate) fn observe(
        &mut self,
        now: Instant,
        peak: Option<f32>,
        hub: Option<&HubView>,
    ) -> bool {
        let audible = peak.is_some_and(|p| p > AUDIBLE_PEAK);
        if hub.is_some_and(|h| h.receiving > 0) {
            *self = Self::default();
            return false;
        }
        if audible {
            self.since.get_or_insert(now);
            self.last_audible = Some(now);
        } else if self
            .last_audible
            .is_none_or(|t| now.duration_since(t) > QUIET_RESET)
        {
            *self = Self::default();
        }
        self.since
            .is_some_and(|since| now.duration_since(since) >= BYPASS_AFTER)
    }
}

impl Health {
    pub fn tone(&self) -> Tone {
        match self {
            Self::Receiving { .. } => Tone::Good,
            Self::Waiting => Tone::Info,
            Self::NotEnabled {
                deployment: Deployment::Unsupported { .. },
            }
            | Self::Unavailable { .. } => Tone::Neutral,
            Self::NotEnabled { .. } => Tone::Info,
            Self::Overridden | Self::EffectsDisabled | Self::Unrecorded | Self::Bypassed { .. } => {
                Tone::Warning
            }
            Self::Pending
            | Self::ProtectionRestored
            | Self::ApoFailure { .. }
            | Self::Unknown { .. } => Tone::Error,
        }
    }

    pub fn actions(&self, deployment: &Deployment) -> Vec<Action> {
        use Action::{Disable, Enable, Recover, Repair, RestartAudio, UnprotectAudio};
        let drifted = matches!(deployment, Deployment::Modified { .. });
        match self {
            Self::Pending => vec![Recover],
            Self::Unavailable { deployed: true, .. } => vec![Disable],
            Self::Unavailable {
                deployed: false, ..
            }
            | Self::Unknown { .. }
            | Self::NotEnabled {
                deployment: Deployment::Unsupported { .. },
            } => Vec::new(),
            Self::NotEnabled { .. } => vec![Enable],
            Self::Unrecorded => vec![Enable, Disable],
            Self::ProtectionRestored => vec![UnprotectAudio, Disable],
            Self::Overridden | Self::ApoFailure { .. } => vec![Repair, Disable],
            Self::Bypassed { hub_present: false } => vec![RestartAudio, Repair, Disable],
            Self::Waiting | Self::Receiving { .. } | Self::Bypassed { hub_present: true }
                if drifted =>
            {
                vec![Repair, Disable]
            }
            Self::Waiting
            | Self::Receiving { .. }
            | Self::Bypassed { hub_present: true }
            | Self::EffectsDisabled => vec![Disable],
        }
    }
}

#[cfg(test)]
mod tests {
    use wavesprig_core::Qpc;

    use super::*;

    fn hub(streams: usize, receiving: usize) -> HubView {
        HubView {
            host_pid: Some(1234),
            streams,
            receiving,
            streams_opened: 3,
            streams_rejected: 0,
            failures: 0,
            last_failure: None,
        }
    }

    const FAILURE: ApoFailure = ApoFailure {
        code: FailureCode::SlotsExhausted,
        hresult: 0,
        qpc: Qpc::from_ticks(1),
    };

    #[test]
    fn classification_table() {
        let enabled = Deployment::Enabled;
        let ready = Deployment::Ready;
        let active = Some(EndpointState::Active);
        let unknown = Deployment::Unknown {
            error: PortError::other("read FxProperties"),
        };
        let idle = hub(0, 0);
        let paused = hub(1, 0);
        let busy = hub(3, 2);
        let base = Inputs {
            state: active,
            deployment: &enabled,
            effects_disabled: false,
            pending: false,
            protected: false,
            hub: None,
            bypassing: false,
            recent_failure: None,
        };
        let bypass = Inputs {
            bypassing: true,
            ..base
        };
        let failed = Inputs {
            hub: Some(&paused),
            recent_failure: Some(FAILURE),
            ..bypass
        };
        let receiving = Inputs {
            hub: Some(&busy),
            ..failed
        };
        let disabled = Inputs {
            effects_disabled: true,
            ..receiving
        };
        let protected = Inputs {
            protected: true,
            ..disabled
        };
        for (input, expected) in [
            (base, Health::Waiting),
            (
                Inputs {
                    hub: Some(&paused),
                    ..base
                },
                Health::Waiting,
            ),
            (bypass, Health::Bypassed { hub_present: false }),
            (
                Inputs {
                    hub: Some(&idle),
                    ..bypass
                },
                Health::Bypassed { hub_present: true },
            ),
            (
                failed,
                Health::ApoFailure {
                    code: FAILURE.code,
                    hresult: FAILURE.hresult,
                },
            ),
            (receiving, Health::Receiving { streams: 2 }),
            (
                Inputs {
                    deployment: &Deployment::Modified { changes: 1 },
                    ..receiving
                },
                Health::Receiving { streams: 2 },
            ),
            (disabled, Health::EffectsDisabled),
            (protected, Health::ProtectionRestored),
            (
                Inputs {
                    deployment: &Deployment::Modified { changes: 1 },
                    ..protected
                },
                Health::ProtectionRestored,
            ),
            (
                Inputs {
                    deployment: &ready,
                    ..protected
                },
                Health::NotEnabled {
                    deployment: ready.clone(),
                },
            ),
            (
                Inputs {
                    deployment: &Deployment::Overridden,
                    ..protected
                },
                Health::Overridden,
            ),
            (
                Inputs {
                    deployment: &Deployment::Unrecorded,
                    ..protected
                },
                Health::Unrecorded,
            ),
            (
                Inputs {
                    deployment: &unknown,
                    ..protected
                },
                Health::Unknown {
                    error: PortError::other("read FxProperties"),
                },
            ),
            (
                Inputs {
                    state: Some(EndpointState::Unplugged),
                    deployment: &Deployment::Overridden,
                    ..protected
                },
                Health::Unavailable {
                    state: Some(EndpointState::Unplugged),
                    deployed: true,
                },
            ),
            (
                Inputs {
                    state: None,
                    ..protected
                },
                Health::Unavailable {
                    state: None,
                    deployed: true,
                },
            ),
            (
                Inputs {
                    pending: true,
                    state: None,
                    ..protected
                },
                Health::Pending,
            ),
        ] {
            assert_eq!(classify(&input), expected, "{input:?}");
        }
    }

    #[test]
    fn bypass_needs_sustained_sound_without_streams() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let (receiving, paused) = (hub(1, 1), hub(1, 0));
        let mut tracker = BypassTracker::default();
        assert!(!tracker.observe(at(0), Some(0.5), None));
        assert!(!tracker.observe(at(1_000), Some(0.5), None));
        assert!(!tracker.observe(at(2_000), Some(0.0), None));
        assert!(tracker.observe(at(3_000), Some(0.4), None));
        assert!(tracker.observe(at(4_000), None, None));
        assert!(!tracker.observe(at(6_500), Some(0.0), None));
        assert!(!tracker.observe(at(7_000), Some(0.5), None));
        assert!(!tracker.observe(at(9_000), Some(0.5), Some(&receiving)));
        assert!(!tracker.observe(at(10_000), Some(0.5), None));
        assert!(!tracker.observe(at(12_000), Some(0.5), None));
        assert!(tracker.observe(at(13_000), Some(0.5), None));
        // 只有打开而无数据的流（播放器暂停后保持流打开）不算有流经过。
        let mut idle = BypassTracker::default();
        for ms in (0..3_000).step_by(1_000) {
            assert!(!idle.observe(at(ms), Some(0.5), Some(&paused)));
        }
        assert!(idle.observe(at(3_000), Some(0.5), Some(&paused)));
        let mut quiet = BypassTracker::default();
        for ms in (0..10_000).step_by(500) {
            assert!(!quiet.observe(at(ms), Some(1e-7), None));
        }
    }

    #[test]
    fn repair_is_offered_only_when_needed() {
        use Action::{Disable, Enable, Recover, Repair, RestartAudio};
        let enabled = Deployment::Enabled;
        let drifted = Deployment::Modified { changes: 1 };
        let unknown = Deployment::Unknown {
            error: PortError::other("x"),
        };
        let cases: Vec<(Health, &Deployment, Vec<Action>)> = vec![
            (Health::Receiving { streams: 1 }, &enabled, vec![Disable]),
            (Health::Waiting, &enabled, vec![Disable]),
            (Health::Waiting, &drifted, vec![Repair, Disable]),
            (
                Health::Receiving { streams: 2 },
                &drifted,
                vec![Repair, Disable],
            ),
            (Health::EffectsDisabled, &drifted, vec![Disable]),
            (
                Health::Overridden,
                &Deployment::Overridden,
                vec![Repair, Disable],
            ),
            (
                Health::ApoFailure {
                    code: FailureCode::MemoryLock,
                    hresult: 0,
                },
                &enabled,
                vec![Repair, Disable],
            ),
            (
                Health::Bypassed { hub_present: false },
                &enabled,
                vec![RestartAudio, Repair, Disable],
            ),
            (
                Health::Bypassed { hub_present: true },
                &enabled,
                vec![Disable],
            ),
            (
                Health::Unrecorded,
                &Deployment::Unrecorded,
                vec![Enable, Disable],
            ),
            (Health::Pending, &enabled, vec![Recover]),
            (
                Health::ProtectionRestored,
                &drifted,
                vec![Action::UnprotectAudio, Disable],
            ),
            (
                Health::Unavailable {
                    state: None,
                    deployed: true,
                },
                &enabled,
                vec![Disable],
            ),
            (
                Health::Unavailable {
                    state: Some(EndpointState::Unplugged),
                    deployed: false,
                },
                &unknown,
                Vec::new(),
            ),
        ];
        for (health, deployment, expected) in cases {
            assert_eq!(health.actions(deployment), expected, "{health:?}");
        }
        assert_eq!(Health::ProtectionRestored.tone(), Tone::Error);
        let not_enabled = |deployment: &Deployment| {
            Health::NotEnabled {
                deployment: deployment.clone(),
            }
            .actions(deployment)
        };
        assert_eq!(not_enabled(&Deployment::Ready), [Enable]);
        assert!(
            not_enabled(&Deployment::Unsupported {
                reasons: Vec::new()
            })
            .is_empty()
        );
    }
}
