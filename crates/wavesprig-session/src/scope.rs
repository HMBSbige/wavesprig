//! 全部和逐流模式直接选流；按应用过滤只录入已判定的流，识别失败也不扩大范围。
//! 换规则时持有范围锁再读观察快照。观察者先发布、解锁再通知，避免旧快照覆盖新选择。

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use wavesprig_capture::Selection;
use wavesprig_core::{EndpointId, StreamKey};
use wavesprig_identify::{CaptureMode, CaptureRule, Decision, decide};

use crate::lock;
use crate::watch::{IdentifyError, Observation, Observer, Subscriber};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CaptureScope {
    pub rule: CaptureRule,
    pub streams: BTreeSet<StreamKey>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScopeStatus {
    /// 仅统计仍打开、出过声且来源未定的流。
    pub undecided: usize,
    pub errors: Vec<IdentifyError>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Posted {
    All,
    /// 观察结果只对相应端点有效；手动勾选的流不限端点。
    Streams {
        endpoint: Option<EndpointId>,
        keys: BTreeSet<StreamKey>,
    },
}

impl Posted {
    pub(crate) const NOTHING: Self = Self::Streams {
        endpoint: None,
        keys: BTreeSet::new(),
    };

    fn initial(scope: &CaptureScope) -> Self {
        match scope.rule.mode {
            CaptureMode::All => Self::All,
            CaptureMode::PerStream => Self::Streams {
                endpoint: None,
                keys: scope.streams.clone(),
            },
            CaptureMode::Include | CaptureMode::Exclude => Self::NOTHING,
        }
    }

    pub(crate) fn selection(&self, endpoint: Option<EndpointId>) -> Selection {
        match self {
            Self::All => Selection::All,
            Self::Streams {
                endpoint: only,
                keys,
            } if only.is_none() || *only == endpoint => Selection::Streams(keys.clone()),
            Self::Streams { .. } => Selection::Streams(BTreeSet::new()),
        }
    }
}

pub(crate) struct Scope {
    /// 待采集线程取走的最新代次与选择。
    mailbox: Mutex<Option<(u64, Posted)>>,
    state: Mutex<ScopeState>,
}

struct ScopeState {
    rule: Option<(EndpointId, CaptureRule)>,
    posted: (u64, Posted),
    status: ScopeStatus,
}

impl Scope {
    pub(crate) fn new(scope: &CaptureScope) -> Arc<Self> {
        let posted = (0, Posted::initial(scope));
        Arc::new(Self {
            mailbox: Mutex::new(Some(posted.clone())),
            state: Mutex::new(ScopeState {
                rule: None,
                posted,
                status: ScopeStatus::default(),
            }),
        })
    }

    pub(crate) fn try_take(&self) -> Option<(u64, Posted)> {
        self.mailbox.try_lock().ok()?.take()
    }

    pub(crate) fn set(
        &self,
        scope: &CaptureScope,
        generation: u64,
        endpoint: Option<EndpointId>,
        observer: Option<&Observer>,
    ) {
        #[cfg(test)]
        if let Some(hook) = tests::BEFORE_SET.take() {
            hook();
        }
        let mut state = lock(&self.state);
        state.status = ScopeStatus::default();
        state.rule = match (scope.rule.mode, endpoint) {
            (CaptureMode::Include | CaptureMode::Exclude, Some(id)) => {
                Some((id, scope.rule.clone()))
            }
            _ => None,
        };
        if state.rule.is_some() {
            let observation = observer.map(Observer::snapshot);
            self.apply(&mut state, generation, observation.as_deref());
        } else {
            self.post(&mut state, generation, Posted::initial(scope));
        }
    }

    pub(crate) fn selection(&self, endpoint: Option<EndpointId>) -> Selection {
        lock(&self.state).posted.1.selection(endpoint)
    }

    pub(crate) fn status(&self) -> ScopeStatus {
        lock(&self.state).status.clone()
    }

    fn apply(&self, state: &mut ScopeState, generation: u64, observation: Option<&Observation>) {
        let Some((endpoint, rule)) = &state.rule else {
            return;
        };
        let endpoint = *endpoint;
        let mut keys = BTreeSet::new();
        state.status.undecided = 0;
        state.status.errors.clear();
        if let Some(observation) = observation.filter(|o| o.endpoint == endpoint) {
            for stream in &observation.streams {
                match decide(rule, &stream.attribution) {
                    Some(Decision::Include) => _ = keys.insert(stream.key),
                    Some(Decision::Undecided) if stream.open && stream.audible => {
                        state.status.undecided += 1;
                    }
                    _ => {}
                }
            }
            state.status.errors.extend_from_slice(&observation.errors);
        }
        self.post(
            state,
            generation,
            Posted::Streams {
                endpoint: Some(endpoint),
                keys,
            },
        );
    }

    fn post(&self, state: &mut ScopeState, generation: u64, posted: Posted) {
        // 即使选择没变，采集线程也得确认新代次。
        let posted = (generation, posted);
        if state.posted != posted {
            state.posted = posted.clone();
            *lock(&self.mailbox) = Some(posted);
        }
    }
}

impl Subscriber for Scope {
    fn observe(&self, observation: &Observation) {
        let mut state = lock(&self.state);
        if state
            .rule
            .as_ref()
            .is_some_and(|(endpoint, _)| *endpoint == observation.endpoint)
        {
            let generation = state.posted.0;
            self.apply(&mut state, generation, Some(observation));
        }
    }
}

#[cfg(test)]
mod tests;
