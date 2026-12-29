//! 健康状态归并：由端点状态、部署评估、Hub 观察与端点峰值得出一个结论与可用的部署操作。

use std::time::{Duration, Instant};

use wavesprig_core::{EndpointId, EndpointState, Qpc, QpcFrequency};
use wavesprig_deploy::ports::PortError;
use wavesprig_identify::AUDIBLE_PEAK;
use wavesprig_transport::FailureCode;

use crate::model::{Action, Deployment, Endpoint, HubView};

const BYPASS_AFTER: Duration = Duration::from_secs(3);
const QUIET_RESET: Duration = Duration::from_secs(3);
const FAILURE_RECENT: Duration = Duration::from_secs(60);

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
    /// 只有已部署且可用的端点参与实时判定，其他结论等清单刷新。
    pub(crate) fn observe(
        &self,
        hub: Option<&HubView>,
        bypassing: bool,
        now: Qpc,
        frequency: QpcFrequency,
    ) -> Self {
        match self {
            Self::Waiting
            | Self::Receiving { .. }
            | Self::ApoFailure { .. }
            | Self::Bypassed { .. } => {}
            _ => return self.clone(),
        }
        let streams = hub.map_or(0, |h| h.receiving);
        if streams > 0 {
            return Self::Receiving { streams };
        }
        if let Some(failure) = hub.and_then(|h| h.last_failure)
            && now.saturating_sub(failure.qpc).as_duration(frequency) < FAILURE_RECENT
        {
            return Self::ApoFailure {
                code: failure.code,
                hresult: failure.hresult,
            };
        }
        if bypassing {
            return Self::Bypassed {
                hub_present: hub.is_some(),
            };
        }
        Self::Waiting
    }

    pub fn tone(&self) -> Tone {
        match self {
            Self::Receiving { .. } => Tone::Good,
            Self::NotEnabled {
                deployment: Deployment::Unsupported { .. },
            }
            | Self::Unavailable { .. } => Tone::Neutral,
            Self::Waiting | Self::NotEnabled { .. } => Tone::Info,
            Self::Overridden | Self::EffectsDisabled | Self::Unrecorded | Self::Bypassed { .. } => {
                Tone::Warning
            }
            Self::Pending
            | Self::ProtectionRestored
            | Self::ApoFailure { .. }
            | Self::Unknown { .. } => Tone::Error,
        }
    }

    fn actions(&self, id: EndpointId, deployment: &Deployment) -> Vec<Action> {
        use Action::{Disable, Enable, Recover, Repair, RestartAudio, UnprotectAudio};
        match self {
            Self::Pending => vec![Recover],
            Self::Unavailable { deployed: true, .. } | Self::EffectsDisabled => vec![Disable(id)],
            Self::Unavailable {
                deployed: false, ..
            }
            | Self::Unknown { .. }
            | Self::NotEnabled {
                deployment: Deployment::Unsupported { .. },
            } => vec![],
            Self::NotEnabled { .. } => vec![Enable(id)],
            Self::Unrecorded => vec![Enable(id), Disable(id)],
            Self::ProtectionRestored => vec![UnprotectAudio, Disable(id)],
            Self::Overridden | Self::ApoFailure { .. } => vec![Repair(id), Disable(id)],
            Self::Bypassed { hub_present: false } => vec![RestartAudio, Repair(id), Disable(id)],
            Self::Waiting | Self::Receiving { .. } | Self::Bypassed { hub_present: true } => {
                if matches!(deployment, Deployment::Modified { .. }) {
                    vec![Repair(id), Disable(id)]
                } else {
                    vec![Disable(id)]
                }
            }
        }
    }
}

impl Endpoint {
    pub fn actions(&self) -> Vec<Action> {
        self.health.actions(self.id, &self.deployment)
    }
}

#[cfg(test)]
mod tests {
    use crate::model::ApoFailure;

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
        let base = Inputs {
            state: Some(EndpointState::Active),
            deployment: &Deployment::Enabled,
            effects_disabled: false,
            pending: false,
            protected: false,
        };
        let disabled = Inputs {
            effects_disabled: true,
            ..base
        };
        let protected = Inputs {
            protected: true,
            ..disabled
        };
        let error = PortError::other("read FxProperties");
        let unknown = Deployment::Unknown {
            error: error.clone(),
        };
        let unplugged = Some(EndpointState::Unplugged);
        let busy = hub(3, 2);
        let frequency = QpcFrequency::new(1000).unwrap();
        for (input, expected) in [
            (disabled, Health::EffectsDisabled),
            (protected, Health::ProtectionRestored),
            (
                Inputs {
                    deployment: &Deployment::Ready,
                    ..protected
                },
                Health::NotEnabled {
                    deployment: Deployment::Ready,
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
                Health::Unknown { error },
            ),
            (
                Inputs {
                    state: unplugged,
                    ..protected
                },
                Health::Unavailable {
                    state: unplugged,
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
            let health = classify(&input);
            assert_eq!(health, expected, "{input:?}");
            assert_eq!(
                health.observe(Some(&busy), false, FAILURE.qpc, frequency),
                expected
            );
        }

        for deployment in [Deployment::Enabled, Deployment::Modified { changes: 1 }] {
            let health = classify(&Inputs {
                deployment: &deployment,
                ..base
            });
            assert_eq!(health, Health::Waiting);
            assert_eq!(
                health.observe(Some(&busy), false, FAILURE.qpc, frequency),
                Health::Receiving { streams: 2 }
            );
        }
    }

    #[test]
    fn live_health_recovers_after_failure_and_bypass() {
        let frequency = QpcFrequency::new(1000).unwrap();
        let mut view = hub(1, 1);
        view.last_failure = Some(FAILURE);
        let now = FAILURE.qpc;
        let receiving = Health::Waiting.observe(Some(&view), true, now, frequency);
        assert_eq!(receiving, Health::Receiving { streams: 1 });
        view.receiving = 0;
        let failed = receiving.observe(Some(&view), true, now, frequency);
        assert_eq!(
            failed,
            Health::ApoFailure {
                code: FAILURE.code,
                hresult: 0
            }
        );
        let later = Qpc::from_ticks(60_001);
        let bypassed = failed.observe(Some(&view), true, later, frequency);
        assert_eq!(bypassed, Health::Bypassed { hub_present: true });
        assert_eq!(
            bypassed.observe(None, true, later, frequency),
            Health::Bypassed { hub_present: false }
        );
        assert_eq!(
            bypassed.observe(None, false, later, frequency),
            Health::Waiting
        );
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
    fn working_endpoints_offer_repair_only_after_drift() {
        use Action::{Disable, Repair};
        let id = EndpointId::from_u128(42);
        let drifted = Deployment::Modified { changes: 1 };
        for health in [
            Health::Waiting,
            Health::Receiving { streams: 1 },
            Health::Bypassed { hub_present: true },
        ] {
            assert_eq!(health.actions(id, &Deployment::Enabled), [Disable(id)]);
            assert_eq!(health.actions(id, &drifted), [Repair(id), Disable(id)]);
        }
        assert_eq!(Health::EffectsDisabled.actions(id, &drifted), [Disable(id)]);
    }
}
