//! 部署用例：启用、停用、恢复、卸载、更新组件、开关音频保护与只读评估。

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wavesprig_core::EndpointId;

use crate::catalog::Catalog;
use crate::component::{APO_CLSID, ComponentRegistration};
use crate::plan::{self, Assessment, EffectChange, Environment, Merge, Reason};
use crate::ports::{
    AudioProtection, AudioService, ComponentRegistry, EffectStore, ModuleProbe, PortError,
    StateStore,
};
use crate::protection::{ProtectionBlock, protection_blocks};
use crate::snapshot::FxSnapshot;
use crate::state::{AudioProcess, DeploymentState, EndpointRecord, Journal, Operation, Step};
use crate::txn::{self, Conflict, Direction, Failure, Ports, Rollback};

pub struct Deployer<'a> {
    ports: Ports<'a>,
    audio: &'a dyn AudioService,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub operation: Command,
    pub endpoint: Option<EndpointId>,
    pub recovered: Option<Recovery>,
    #[serde(flatten)]
    pub result: Status,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Command {
    Enable,
    Disable,
    Recover,
    Uninstall,
    Update,
    AudioProtection,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Status {
    Succeeded { outcome: Outcome, changed: bool },
    Failed { error: DeployError },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recovery {
    pub operation: Operation,
    pub conflicts: Vec<Conflict>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Outcome {
    Enabled,
    Disabled {
        merge: Merge,
    },
    Recovered,
    Uninstalled {
        /// 实际改动过效果链的端点。
        endpoints: Vec<EndpointId>,
        #[serde(skip_serializing_if = "Option::is_none")]
        retained: Option<Retained>,
    },
    Updated {
        registered: bool,
    },
    AudioProtection {
        protected: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Retained {
    pub server_paths: Vec<String>,
    /// 至少一项。
    pub reasons: Vec<RetainReason>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RetainReason {
    #[error("APO DLL is still loaded")]
    Loaded,
    #[error("cannot tell whether the APO DLL is loaded: {error}")]
    LoadUnknown { error: PortError },
    #[error("audio service has not restarted since the chain references were removed")]
    NotRestarted,
    #[error("cannot tell whether the audio service has restarted: {error}")]
    RestartUnknown { error: PortError },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum DeployError {
    #[error("endpoint cannot be enabled: {}", join(reasons))]
    Refused { reasons: Vec<Reason> },
    #[error(
        "external change found during execution; rolled back{}",
        rollback_note(rollback)
    )]
    Conflict {
        conflict: Box<Conflict>,
        rollback: Rollback,
    },
    #[error("storage access failed: {error}{}", rollback.as_ref().map(rollback_note).unwrap_or_default())]
    Store {
        error: PortError,
        rollback: Option<Rollback>,
    },
    #[error("audio protection cannot be turned on: {}", join(reasons))]
    ProtectionRefused { reasons: Vec<ProtectionBlock> },
    #[error("cannot read deployment state: {message}")]
    State { message: String },
    #[error("interrupted operation could not be fully rolled back; journal kept: {error}")]
    RecoveryIncomplete {
        error: PortError,
        conflicts: Vec<Conflict>,
    },
}

fn join(reasons: &[impl ToString]) -> String {
    reasons
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("; ")
}

fn rollback_note(rollback: &Rollback) -> String {
    match &rollback.error {
        Some(error) => format!("; rollback incomplete, journal kept: {error}"),
        None if rollback.conflicts.is_empty() => String::new(),
        None => format!("; {} external changes kept", rollback.conflicts.len()),
    }
}

impl From<PortError> for DeployError {
    fn from(error: PortError) -> Self {
        Self::Store {
            error,
            rollback: None,
        }
    }
}

impl From<DeployError> for PortError {
    fn from(error: DeployError) -> Self {
        match error {
            DeployError::Store { error, .. } => error,
            other => PortError::other(other.to_string()),
        }
    }
}

impl<'a> Deployer<'a> {
    pub fn new(
        effects: &'a dyn EffectStore,
        state: &'a dyn StateStore,
        components: &'a dyn ComponentRegistry,
        audio: &'a dyn AudioService,
    ) -> Self {
        Self {
            ports: Ports {
                effects,
                state,
                components,
            },
            audio,
        }
    }

    pub fn state(&self) -> Result<DeploymentState, DeployError> {
        match self.ports.state.load_state()? {
            Some(json) => DeploymentState::from_json(&json).map_err(|e| DeployError::State {
                message: e.to_string(),
            }),
            None => Ok(DeploymentState::default()),
        }
    }

    fn catalog<'s>(
        &self,
        state: &'s DeploymentState,
        snapshots: impl IntoIterator<Item = &'s FxSnapshot>,
    ) -> Result<Catalog, PortError> {
        Catalog::read(state.components.values(), snapshots, self.ports.components)
    }

    fn snapshots(
        &self,
        state: &DeploymentState,
    ) -> Result<Vec<(EndpointId, FxSnapshot)>, PortError> {
        let endpoints: BTreeSet<EndpointId> = self
            .ports
            .effects
            .endpoints()?
            .into_iter()
            .chain(state.endpoints.keys().copied())
            .collect();
        endpoints
            .into_iter()
            .map(|endpoint| Ok((endpoint, self.ports.effects.snapshot(endpoint)?)))
            .collect()
    }

    pub fn registrations(&self) -> Result<BTreeMap<Uuid, ComponentRegistration>, DeployError> {
        let state = self.state()?;
        let snapshots = self.snapshots(&state)?;
        let catalog = self.catalog(&state, snapshots.iter().map(|(_, s)| s))?;
        Ok(registrations(&state, &catalog, self.ports.components)?)
    }

    /// 只读评估单个端点；有未完成的事务时按事务前的记录评估。
    pub fn assess(
        &self,
        endpoint: EndpointId,
        env: &Environment,
    ) -> Result<Assessment, DeployError> {
        let state = self.state()?;
        let snapshot = self.ports.effects.snapshot(endpoint)?;
        let catalog = self.catalog(&state, [&snapshot])?;
        Ok(plan::assess(
            &snapshot,
            state.endpoints.get(&endpoint),
            env,
            &catalog,
        ))
    }

    pub fn enable(
        &self,
        endpoint: EndpointId,
        reader_sid: &str,
        env: &Environment,
        server_path: &str,
    ) -> Report {
        self.run(Command::Enable, Some(endpoint), |state| {
            self.enable_steps(state, endpoint, reader_sid, env, server_path)
        })
    }

    pub fn disable(&self, endpoint: EndpointId) -> Report {
        self.run(Command::Disable, Some(endpoint), |state| {
            self.disable_steps(state, endpoint)
        })
    }

    pub fn recover(&self) -> Report {
        self.run(Command::Recover, None, |state| {
            // 没有步骤，不会写日志，操作类别无关紧要。
            Ok(Change::new(
                Operation::Disable,
                Vec::new(),
                state.clone(),
                Outcome::Recovered,
            ))
        })
    }

    pub fn uninstall(&self, modules: &dyn ModuleProbe) -> Report {
        self.run(Command::Uninstall, None, |state| {
            self.uninstall_steps(state, modules)
        })
    }

    /// 更新已有注册，不改动效果链。
    pub fn update(&self, env: &Environment, server_path: &str) -> Report {
        self.run(Command::Update, None, |state| {
            check_environment(env)?;
            let mut catalog = Catalog::default();
            let mut next = state.clone();
            let mut steps = Vec::new();
            let mut registered = false;
            for clsid in known_components(state) {
                let Some(current) = self.ports.components.read(clsid)? else {
                    continue;
                };
                registered = true;
                catalog.look_up(current.hosts, self.ports.components)?;
                let desired = registration(current.hosts, server_path, &catalog, Some(&current))?;
                replace_component(&mut steps, &mut next, clsid, Some(current), desired);
            }
            Ok(Change::new(
                Operation::Update,
                steps,
                next,
                Outcome::Updated { registered },
            ))
        })
    }

    pub fn protection_blocks(&self) -> Result<Vec<ProtectionBlock>, DeployError> {
        let state = self.state()?;
        let snapshots = self.snapshots(&state)?;
        let catalog = self.catalog(&state, snapshots.iter().map(|(_, s)| s))?;
        Ok(protection_blocks(&state, &snapshots, &catalog, self.audio))
    }

    /// 保护开关独立于部署事务，不能借此回滚部署；仅开启时检查前提。
    pub fn set_audio_protection(&self, protected: bool, policy: &dyn AudioProtection) -> Report {
        let result = (|| {
            if policy.protected()? == protected {
                return Ok(false);
            }
            if protected {
                let reasons = self.protection_blocks()?;
                if !reasons.is_empty() {
                    return Err(DeployError::ProtectionRefused { reasons });
                }
            }
            policy.set_protected(protected)?;
            if policy.protected()? != protected {
                return Err(PortError::other(
                    "DisableProtectedAudioDG still reads as before after writing it",
                )
                .into());
            }
            Ok(true)
        })();
        Report {
            operation: Command::AudioProtection,
            endpoint: None,
            recovered: None,
            result: match result {
                Ok(changed) => Status::Succeeded {
                    outcome: Outcome::AudioProtection { protected },
                    changed,
                },
                Err(error) => Status::Failed { error },
            },
        }
    }

    fn run(
        &self,
        operation: Command,
        endpoint: Option<EndpointId>,
        prepare: impl FnOnce(&DeploymentState) -> Result<Change, DeployError>,
    ) -> Report {
        let mut recovered = None;
        let result = self.recover_pending(&mut recovered).and_then(|state| {
            let change = prepare(&state)?;
            let changed = !change.steps.is_empty();
            self.commit(state, change)
                .map(|outcome| Status::Succeeded { outcome, changed })
        });
        Report {
            operation,
            endpoint,
            recovered,
            result: result.unwrap_or_else(|error| Status::Failed { error }),
        }
    }

    fn recover_pending(
        &self,
        recovered: &mut Option<Recovery>,
    ) -> Result<DeploymentState, DeployError> {
        let mut state = self.state()?;
        let Some(journal) = state.journal.take() else {
            return Ok(state);
        };
        // 注册尚在，回滚前先识别已写入、即将被移除的条目。
        let mut catalog = Catalog::read(state.components.values(), [], self.ports.components)?;
        catalog.look_up(
            journal.steps.iter().flat_map(Step::effect_clsids),
            self.ports.components,
        )?;
        let ours = our_clsids(catalog.ours(), [&state], &journal.steps);
        let drops = self.applied_entry(&journal.steps, &ours)?;
        let rollback = txn::rollback(self.ports, &journal.steps);
        if let Some(error) = rollback.error {
            return Err(DeployError::RecoveryIncomplete {
                error,
                conflicts: rollback.conflicts,
            });
        }
        if drops {
            self.mark_removed(&mut state);
        }
        self.save(&state)?;
        *recovered = Some(Recovery {
            operation: journal.operation,
            conflicts: rollback.conflicts,
        });
        Ok(state)
    }

    /// 日志先于任何写入落盘；提交时一次替换为无日志的新状态。
    fn commit(&self, mut state: DeploymentState, change: Change) -> Result<Outcome, DeployError> {
        let Change {
            operation,
            steps,
            mut next,
            outcome,
            ours,
        } = change;
        if steps.is_empty() {
            if next != state {
                self.save(&next)?;
            }
            return Ok(outcome);
        }
        let ours = our_clsids(ours, [&state, &next], &steps);
        state.journal = Some(Journal { operation, steps });
        self.save(&state)?;
        let Journal { steps, .. } = state.journal.take().unwrap();

        // 回滚也可能移除刚加入的条目。清除日志失败时下次可重复回滚。
        let mut restore = |attempted: &[Step], rollback: &Rollback| {
            if rollback.complete() {
                if drops_entry(attempted, Direction::Revert, &ours) {
                    self.mark_removed(&mut state);
                }
                _ = self.save(&state);
            }
        };
        if let Err((failure, rollback, attempted)) = txn::execute(self.ports, &steps) {
            restore(&steps[..attempted], &rollback);
            return Err(match failure {
                Failure::Conflict(conflict) => DeployError::Conflict { conflict, rollback },
                Failure::Port(error) => DeployError::Store {
                    error,
                    rollback: Some(rollback),
                },
            });
        }
        // 进程取在执行之后：执行期间新启动的音频服务进程也可能见过旧链。
        if drops_entry(&steps, Direction::Apply, &ours) {
            self.mark_removed(&mut next);
        }
        if let Err(error) = self.save(&next) {
            let rollback = txn::rollback(self.ports, &steps);
            restore(&steps, &rollback);
            return Err(DeployError::Store {
                error,
                rollback: Some(rollback),
            });
        }
        Ok(outcome)
    }

    fn save(&self, state: &DeploymentState) -> Result<(), PortError> {
        let json = (*state != DeploymentState::default()).then(|| state.to_json());
        self.ports.state.save_state(json.as_deref())
    }

    fn applied_entry(&self, steps: &[Step], ours: &BTreeSet<Uuid>) -> Result<bool, PortError> {
        for step in steps {
            if let Step::Effect {
                endpoint, key, new, ..
            } = step
                && drops_entry(std::slice::from_ref(step), Direction::Revert, ours)
                && self.ports.effects.read(*endpoint, key)? == *new
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// 查询失败仍允许停用或回滚，但不能据此注销组件。
    fn mark_removed(&self, state: &mut DeploymentState) {
        state.audio_process_at_removal = match self.audio.process_id() {
            Ok(pid) => pid.map(AudioProcess::Pid),
            Err(_) => Some(AudioProcess::Unknown),
        };
    }

    fn enable_steps(
        &self,
        state: &DeploymentState,
        endpoint: EndpointId,
        reader_sid: &str,
        env: &Environment,
        server_path: &str,
    ) -> Result<Change, DeployError> {
        check_environment(env)?;
        let snapshot = self.ports.effects.snapshot(endpoint)?;
        let mut catalog = self.catalog(state, [&snapshot])?;
        catalog.look_up_hosted(self.ports.components)?;
        let existing = state.endpoints.get(&endpoint);
        let refused = |reasons| DeployError::Refused { reasons };
        let (record, changes, entries) =
            match (existing, plan::assess(&snapshot, existing, env, &catalog)) {
                (Some(record), Assessment::Enabled) => (
                    EndpointRecord {
                        reader_sid: reader_sid.to_owned(),
                        ..record.clone()
                    },
                    Vec::new(),
                    plan::entries(&snapshot, &catalog),
                ),
                (Some(record), _) => {
                    let (plan, changes) =
                        plan::plan_repair(&snapshot, record, env, &catalog).map_err(refused)?;
                    (plan.record(reader_sid), changes, plan.entries)
                }
                (None, Assessment::Ready { plan }) => {
                    (plan.record(reader_sid), plan.changes, plan.entries)
                }
                (None, Assessment::Unsupported { reasons }) => return Err(refused(reasons)),
                (None, _) => (
                    plan::adopt(&snapshot, &catalog, reader_sid),
                    Vec::new(),
                    plan::entries(&snapshot, &catalog),
                ),
            };

        // 先注册、再登记读者、最后引用。
        let mut steps = Vec::new();
        let mut next = state.clone();
        for (clsid, hosted) in entries {
            let current = self.ports.components.read(clsid)?;
            let desired = registration(hosted, server_path, &catalog, current.as_ref())?;
            replace_component(&mut steps, &mut next, clsid, current, desired);
        }
        let reader = self.ports.state.reader(endpoint)?;
        if reader.as_deref() != Some(reader_sid) {
            steps.push(Step::Reader {
                endpoint,
                old: reader,
                new: Some(reader_sid.to_owned()),
            });
        }
        steps.extend(effect_steps(endpoint, changes));

        next.endpoints.insert(endpoint, record);
        Ok(Change {
            ours: catalog.ours(),
            ..Change::new(Operation::Enable, steps, next, Outcome::Enabled)
        })
    }

    fn disable_steps(
        &self,
        state: &DeploymentState,
        endpoint: EndpointId,
    ) -> Result<Change, DeployError> {
        let snapshot = self.ports.effects.snapshot(endpoint)?;
        let catalog = self.catalog(state, [&snapshot])?;
        let plan = plan::plan_disable(&snapshot, state.endpoints.get(&endpoint), &catalog);

        // 先移除引用再撤销读者；缓存的旧链仍会创建实例，注册必须保留到卸载。
        let mut steps: Vec<Step> = effect_steps(endpoint, plan.changes).collect();
        if let Some(reader) = self.ports.state.reader(endpoint)? {
            steps.push(Step::Reader {
                endpoint,
                old: Some(reader),
                new: None,
            });
        }
        let mut next = state.clone();
        next.endpoints.remove(&endpoint);
        Ok(Change {
            ours: catalog.ours(),
            ..Change::new(
                Operation::Disable,
                steps,
                next,
                Outcome::Disabled { merge: plan.merge },
            )
        })
    }

    fn uninstall_steps(
        &self,
        state: &DeploymentState,
        modules: &dyn ModuleProbe,
    ) -> Result<Change, DeployError> {
        let snapshots = self.snapshots(state)?;
        let catalog = self.catalog(state, snapshots.iter().map(|(_, s)| s))?;
        let mut steps = Vec::new();
        let mut touched = Vec::new();
        for (endpoint, snapshot) in &snapshots {
            let plan = plan::plan_disable(snapshot, state.endpoints.get(endpoint), &catalog);
            if !plan.changes.is_empty() {
                touched.push(*endpoint);
            }
            steps.extend(effect_steps(*endpoint, plan.changes));
        }
        for endpoint in self.ports.state.readers()? {
            let reader = self.ports.state.reader(endpoint)?;
            if reader.is_some() {
                steps.push(Step::Reader {
                    endpoint,
                    old: reader,
                    new: None,
                });
            }
        }
        // 即使 DLL 已卸载，音频服务重启前仍可能按缓存的旧链创建实例。
        let ours = catalog.ours();
        let registered = registrations(state, &catalog, self.ports.components)?;
        let mut next = DeploymentState::default();
        let mut retained = None;
        if !registered.is_empty() {
            let server_paths: BTreeSet<&str> = registered
                .values()
                .map(|r| r.server_path.as_str())
                .collect();
            let mut reasons = Vec::new();
            for path in &server_paths {
                let reason = match modules.is_loaded(path) {
                    Ok(false) => continue,
                    Ok(true) => RetainReason::Loaded,
                    Err(error) => RetainReason::LoadUnknown { error },
                };
                if !reasons.contains(&reason) {
                    reasons.push(reason);
                }
            }
            let removing = drops_entry(&steps, Direction::Apply, &ours);
            let (restarted, removal) =
                restarted_since_removal(self.audio, state.audio_process_at_removal, removing);
            match restarted {
                Ok(true) => {}
                Ok(false) => reasons.push(RetainReason::NotRestarted),
                Err(error) => reasons.push(RetainReason::RestartUnknown { error }),
            }
            if reasons.is_empty() {
                steps.extend(
                    registered
                        .into_iter()
                        .map(|(clsid, current)| Step::Component {
                            clsid,
                            old: Some(Box::new(current)),
                            new: None,
                        }),
                );
            } else {
                retained = Some(Retained {
                    server_paths: server_paths.into_iter().map(str::to_owned).collect(),
                    reasons,
                });
                next.components = registered;
                next.audio_process_at_removal = removal;
            }
        }
        let outcome = Outcome::Uninstalled {
            endpoints: touched,
            retained,
        };
        Ok(Change {
            ours,
            ..Change::new(Operation::Uninstall, steps, next, outcome)
        })
    }
}

/// PID 相同即使可能复用也按未重启处理。查询恢复后用当前 PID 替换 Unknown，
/// 最多多等一次重启，避免永久无法确认。
pub(crate) fn restarted_since_removal(
    audio: &dyn AudioService,
    removal: Option<AudioProcess>,
    removing: bool,
) -> (Result<bool, PortError>, Option<AudioProcess>) {
    if !removing && removal.is_none() {
        return (Ok(true), None);
    }
    match audio.process_id() {
        Ok(None) => (Ok(true), None),
        Ok(Some(current)) => {
            let restarted =
                !removing && matches!(removal, Some(AudioProcess::Pid(pid)) if pid != current);
            let removal = match removal {
                Some(AudioProcess::Unknown) => Some(AudioProcess::Pid(current)),
                other => other,
            };
            (Ok(restarted), removal)
        }
        Err(error) => (Err(error), removal),
    }
}

pub fn registrations(
    state: &DeploymentState,
    catalog: &Catalog,
    registry: &dyn ComponentRegistry,
) -> Result<BTreeMap<Uuid, ComponentRegistration>, PortError> {
    let mut registered = BTreeMap::new();
    for clsid in known_components(state).chain(catalog.ours()) {
        if !registered.contains_key(&clsid)
            && let Some(current) = registry.read(clsid)?
        {
            registered.insert(clsid, current);
        }
    }
    Ok(registered)
}

fn known_components(state: &DeploymentState) -> impl Iterator<Item = Uuid> + '_ {
    std::iter::once(APO_CLSID).chain(
        state
            .components
            .keys()
            .copied()
            .filter(|clsid| *clsid != APO_CLSID),
    )
}

fn our_clsids<'s>(
    mut known: BTreeSet<Uuid>,
    states: impl IntoIterator<Item = &'s DeploymentState>,
    steps: &[Step],
) -> BTreeSet<Uuid> {
    let registered = steps.iter().filter_map(|step| match step {
        Step::Component { clsid, .. } => Some(*clsid),
        _ => None,
    });
    known.extend(
        states
            .into_iter()
            .flat_map(|s| s.components.keys().copied())
            .chain(registered),
    );
    known
}

fn check_environment(env: &Environment) -> Result<(), DeployError> {
    let reasons = plan::environment_reasons(env);
    if reasons.is_empty() {
        Ok(())
    } else {
        Err(DeployError::Refused { reasons })
    }
}

fn registration(
    hosted: Option<Uuid>,
    server_path: &str,
    catalog: &Catalog,
    current: Option<&ComponentRegistration>,
) -> Result<ComponentRegistration, DeployError> {
    let Some(hosted) = hosted else {
        return Ok(ComponentRegistration::wavesprig(server_path));
    };
    if let Some(properties) = catalog.hostable(hosted) {
        return Ok(ComponentRegistration::proxy(
            server_path,
            hosted,
            properties,
        ));
    }
    current
        .filter(|c| c.hosts == Some(hosted))
        .map(|c| ComponentRegistration {
            server_path: server_path.to_owned(),
            ..c.clone()
        })
        .ok_or_else(|| DeployError::Refused {
            reasons: vec![Reason::HostedEffectMissing { clsid: hosted }],
        })
}

fn drops_entry(steps: &[Step], direction: Direction, ours: &BTreeSet<Uuid>) -> bool {
    steps.iter().any(|step| {
        let Step::Effect { key, old, new, .. } = step else {
            return false;
        };
        let (before, after) = direction.values(old, new);
        let has = |value: &Option<_>| plan::has_entry(key, value.as_ref(), |id| ours.contains(&id));
        has(before) && !has(after)
    })
}

struct Change {
    operation: Operation,
    steps: Vec<Step>,
    next: DeploymentState,
    outcome: Outcome,
    ours: BTreeSet<Uuid>,
}

impl Change {
    fn new(
        operation: Operation,
        steps: Vec<Step>,
        next: DeploymentState,
        outcome: Outcome,
    ) -> Self {
        Self {
            operation,
            steps,
            next,
            outcome,
            ours: BTreeSet::from([APO_CLSID]),
        }
    }
}

fn replace_component(
    steps: &mut Vec<Step>,
    next: &mut DeploymentState,
    clsid: Uuid,
    current: Option<ComponentRegistration>,
    desired: ComponentRegistration,
) {
    if current.as_ref() != Some(&desired) {
        steps.push(Step::Component {
            clsid,
            old: current.map(Box::new),
            new: Some(Box::new(desired.clone())),
        });
    }
    next.components.insert(clsid, desired);
}

fn effect_steps(endpoint: EndpointId, changes: Vec<EffectChange>) -> impl Iterator<Item = Step> {
    changes.into_iter().map(move |c| Step::Effect {
        endpoint,
        key: c.key,
        old: c.old,
        new: c.new,
    })
}
