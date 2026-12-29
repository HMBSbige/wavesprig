//! 部署用例：启用、停用、恢复、卸载、更新组件、开关音频保护与只读评估。

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::iter;

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wavesprig_core::EndpointId;

use crate::catalog::{Catalog, Role, chain_clsids, entry_clsids};
use crate::component::ComponentRegistration;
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

/// 只读诊断保留逐端点的读取结果。涉及全部效果链的操作必须使用完整扫描。
pub struct DeploymentScan {
    pub snapshots: BTreeMap<EndpointId, Result<FxSnapshot, PortError>>,
    pub catalog: Result<Catalog, PortError>,
    pub errors: Vec<PortError>,
    pub registrations: Vec<ComponentRegistration>,
    pub protection_blocks: Vec<ProtectionBlock>,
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
    #[error("storage access failed: {error}{}", rollback.as_ref().map_or_default(rollback_note))]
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

    fn scan(
        &self,
        state: &DeploymentState,
        requested: impl IntoIterator<Item = EndpointId>,
        errors: &mut Vec<PortError>,
    ) -> (
        BTreeMap<EndpointId, Result<FxSnapshot, PortError>>,
        Result<Catalog, PortError>,
    ) {
        let mut snapshots = BTreeMap::new();
        for id in state.endpoints.keys().copied().chain(requested) {
            snapshots
                .entry(id)
                .or_insert_with(|| self.ports.effects.snapshot(id));
        }
        // 先解析展示端点；隐藏端点的错误不应遮蔽已读到的效果链。
        let mut catalog = self.catalog(state, snapshots.values().flatten());
        let others = self.ports.effects.endpoints().unwrap_or_else(|error| {
            errors.push(error);
            Vec::new()
        });
        for id in others {
            if let Entry::Vacant(entry) = snapshots.entry(id) {
                let snapshot = entry.insert(self.ports.effects.snapshot(id));
                if let (Ok(catalog), Ok(snapshot)) = (&mut catalog, snapshot)
                    && let Err(error) =
                        catalog.look_up(chain_clsids(snapshot), self.ports.components)
                {
                    errors.push(error);
                }
            }
        }
        (snapshots, catalog)
    }

    fn complete_scan(
        &self,
        state: &DeploymentState,
        requested: impl IntoIterator<Item = EndpointId>,
    ) -> Result<(Vec<(EndpointId, FxSnapshot)>, Catalog), PortError> {
        let mut errors = Vec::new();
        let (snapshots, catalog) = self.scan(state, requested, &mut errors);
        if let Some(error) = errors.into_iter().next() {
            return Err(error);
        }
        let snapshots = snapshots
            .into_iter()
            .map(|(id, result)| Ok((id, result?)))
            .collect::<Result<_, PortError>>()?;
        Ok((snapshots, catalog?))
    }

    pub fn inspect(
        &self,
        state: &DeploymentState,
        requested: impl IntoIterator<Item = EndpointId>,
        env: &Environment,
    ) -> DeploymentScan {
        let mut errors = Vec::new();
        let (snapshots, catalog) = self.scan(state, requested, &mut errors);
        let mut components = Vec::new();
        let mut blocks = Vec::new();
        errors.extend(snapshots.values().filter_map(|s| s.as_ref().err().cloned()));
        match &catalog {
            Err(error) => errors.push(error.clone()),
            Ok(catalog) => {
                if !env.audio_process_protected && errors.is_empty() {
                    let entries = snapshots
                        .iter()
                        .filter_map(|(&id, s)| Some((id, s.as_ref().ok()?)));
                    blocks = protection_blocks(state, entries, catalog, self.audio).0;
                }
                match registrations(state, catalog, self.ports.components) {
                    Ok(registered) => components = registered.into_values().collect(),
                    Err(error) => errors.push(error),
                }
            }
        }
        DeploymentScan {
            snapshots,
            catalog,
            errors,
            registrations: components,
            protection_blocks: blocks,
        }
    }

    pub fn registrations(
        &self,
        state: &DeploymentState,
    ) -> Result<BTreeMap<Uuid, ComponentRegistration>, DeployError> {
        let (_, catalog) = self.complete_scan(state, [])?;
        Ok(registrations(state, &catalog, self.ports.components)?)
    }

    /// 评估活动端点与有部署记录的端点；查找组件注册还须覆盖其他效果链。
    pub fn assess_all(
        &self,
        state: &DeploymentState,
        active: &BTreeSet<EndpointId>,
        env: &Environment,
    ) -> Result<(BTreeMap<EndpointId, Assessment>, Vec<ComponentRegistration>), DeployError> {
        let (snapshots, catalog) = self.complete_scan(state, active.iter().copied())?;
        let mut assessments = BTreeMap::new();
        for (id, snapshot) in snapshots {
            let record = state.endpoints.get(&id);
            if record.is_some() || active.contains(&id) {
                assessments.insert(id, plan::assess(&snapshot, record, env, &catalog));
            }
        }
        let components = registrations(state, &catalog, self.ports.components)?;
        Ok((assessments, components.into_values().collect()))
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
            self.enable_steps(state, endpoint, reader_sid, *env, server_path)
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
            Ok(Change {
                operation: Operation::Disable,
                steps: Vec::new(),
                next: state.clone(),
                outcome: Outcome::Recovered,
                ours: BTreeSet::new(),
            })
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
            check_environment(*env)?;
            let (_, mut catalog) = self.complete_scan(state, [])?;
            let components = registrations(state, &catalog, self.ports.components)?;
            let registered = !components.is_empty();
            let mut next = state.clone();
            let mut steps = Vec::new();
            for (clsid, current) in components {
                // 现有注册的 Hosts 可能缺失，照抄会让代理永久丢失原效果。
                let hosted = match catalog.role(clsid) {
                    Role::Host { hosted } => Some(hosted),
                    Role::Tap | Role::Foreign => None,
                };
                catalog.look_up(hosted, self.ports.components)?;
                let known = iter::once(&current).chain(state.components.get(&clsid));
                let desired = registration(hosted, server_path, &catalog, known)?;
                replace_component(&mut steps, &mut next, clsid, Some(current), desired);
            }
            Ok(Change {
                operation: Operation::Update,
                steps,
                next,
                outcome: Outcome::Updated { registered },
                ours: catalog.ours(),
            })
        })
    }

    pub fn protection_blocks(&self) -> Result<Vec<ProtectionBlock>, DeployError> {
        let state = self.state()?;
        let (snapshots, catalog) = self.complete_scan(&state, [])?;
        Ok(protection_blocks(
            &state,
            snapshots.iter().map(|(id, s)| (*id, s)),
            &catalog,
            self.audio,
        )
        .0)
    }

    /// 移除时未能查询进程的，须在重启前补记基线，否则重启后仍无法证明旧进程已退出。
    pub fn prepare_audio_restart(&self) -> Result<(), DeployError> {
        let mut state = self.state()?;
        if state.audio_process_at_removal == Some(AudioProcess::Unknown) {
            state.audio_process_at_removal = self.audio.process_id()?.map(AudioProcess::Pid);
            self.save(&state)?;
        }
        Ok(())
    }

    /// 调用方须持有部署写锁。保护开关不回滚部署；仅开启时检查前提并保存恢复基线。
    pub fn set_audio_protection(&self, protected: bool, policy: &dyn AudioProtection) -> Report {
        let result = (|| {
            if policy.protected()? == protected {
                return Ok(false);
            }
            if protected {
                let mut state = self.state()?;
                let (snapshots, catalog) = self.complete_scan(&state, [])?;
                let (reasons, removal) = protection_blocks(
                    &state,
                    snapshots.iter().map(|(id, s)| (*id, s)),
                    &catalog,
                    self.audio,
                );
                if state.audio_process_at_removal != removal {
                    state.audio_process_at_removal = removal;
                    self.save(&state)?;
                }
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
        for step in &journal.steps {
            if let Step::Effect { key, old, new, .. } = step {
                let clsids = [old, new]
                    .into_iter()
                    .flat_map(|value| entry_clsids(key, value.as_ref()));
                catalog.look_up(clsids, self.ports.components)?;
            }
        }
        let ours = our_clsids(catalog.ours(), [&state], &journal.steps);
        let rollback = self.rollback(&mut state, &journal.steps, &journal.steps, &ours);
        if let Some(error) = rollback.error {
            return Err(DeployError::RecoveryIncomplete {
                error,
                conflicts: rollback.conflicts,
            });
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
        let ours = our_clsids(ours, [&state, &next], &steps);
        // 外部覆盖或移除存储不代表音频服务已忘记旧链，撤销部署记录同样需要基线。
        let removing = drops_entry(&steps, Direction::Apply, &ours)
            || state
                .endpoints
                .keys()
                .any(|id| !next.endpoints.contains_key(id));
        if steps.is_empty() {
            if removing {
                self.mark_removed(&mut next);
            }
            if next != state {
                self.save(&next)?;
            }
            return Ok(outcome);
        }
        state.journal = Some(Journal {
            operation,
            steps: steps.clone(),
        });
        self.save(&state)?;
        state.journal = None;

        let executed = txn::execute(self.ports, &steps).and_then(|()| {
            // 进程取在执行之后：执行期间新启动的音频服务进程也可能见过旧链。
            if removing {
                self.mark_removed(&mut next);
            }
            self.save(&next)
                .map_err(|error| (Failure::Port(error), steps.as_slice()))
        });
        let Err((failure, attempted)) = executed else {
            return Ok(outcome);
        };

        let mut rollback = self.rollback(&mut state, &steps, attempted, &ours);
        if rollback.error.is_none()
            && let Err(error) = self.save(&state)
        {
            rollback.error = Some(error);
        }
        Err(match failure {
            Failure::Conflict(conflict) => DeployError::Conflict { conflict, rollback },
            Failure::Port(error) => DeployError::Store {
                error,
                rollback: Some(rollback),
            },
        })
    }

    fn save(&self, state: &DeploymentState) -> Result<(), PortError> {
        if *state == DeploymentState::default() {
            return self.ports.state.save_state(None);
        }
        let json = serde_json::to_string(state)
            .map_err(|e| PortError::other(format!("cannot serialize deployment state: {e}")))?;
        self.ports.state.save_state(Some(&json))
    }

    /// 将当前或缓存链的依赖及原始效果信息转为部署记录，与清日志一起原子保存。
    fn rollback(
        &self,
        state: &mut DeploymentState,
        steps: &[Step],
        attempted: &[Step],
        ours: &BTreeSet<Uuid>,
    ) -> Rollback {
        let (rollback, retained) = txn::rollback(self.ports, attempted, ours);
        state.components.extend(retained.components);
        for (endpoint, reader_sid) in retained.readers {
            if let Entry::Vacant(entry) = state.endpoints.entry(endpoint) {
                // 恢复依据来自完整计划，不限于冲突前已经尝试的写入。
                let (original, applied) = steps
                    .iter()
                    .filter_map(|step| match step {
                        Step::Effect {
                            endpoint: id,
                            key,
                            old,
                            new,
                        } if *id == endpoint => Some(((*key, old.clone()), (*key, new.clone()))),
                        _ => None,
                    })
                    .unzip::<_, _, BTreeMap<_, _>, BTreeMap<_, _>>();
                if !original.is_empty() {
                    entry.insert(EndpointRecord {
                        reader_sid,
                        original,
                        applied,
                    });
                }
            }
        }
        // 上次回滚可能已撤销引用但未保存状态；每次恢复都在撤销后重新取基线。
        if rollback.error.is_none() && drops_entry(attempted, Direction::Revert, ours) {
            self.mark_removed(state);
        }
        rollback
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
        env: Environment,
        server_path: &str,
    ) -> Result<Change, DeployError> {
        check_environment(env)?;
        let snapshot = self.ports.effects.snapshot(endpoint)?;
        let mut catalog = self.catalog(state, [&snapshot])?;
        catalog.look_up_hosted(self.ports.components)?;
        let existing = state.endpoints.get(&endpoint);
        let refused = |reasons| DeployError::Refused { reasons };
        let (record, changes, entries) =
            match (existing, plan::assess(&snapshot, existing, &env, &catalog)) {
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
                        plan::plan_repair(&snapshot, record, &env, &catalog).map_err(refused)?;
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
            let known = current.iter().chain(state.components.get(&clsid));
            let desired = registration(hosted, server_path, &catalog, known)?;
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
            operation: Operation::Enable,
            steps,
            next,
            outcome: Outcome::Enabled,
            ours: catalog.ours(),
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
        // 链可能是无记录代理的最后一处引用，移除前先留存注册供清理和卸载查找。
        for clsid in chain_clsids(&snapshot).filter(|&id| catalog.is_ours(id)) {
            if let Entry::Vacant(entry) = next.components.entry(clsid)
                && let Some(current) = self.ports.components.read(clsid)?
            {
                entry.insert(current);
            }
        }
        Ok(Change {
            operation: Operation::Disable,
            steps,
            next,
            outcome: Outcome::Disabled { merge: plan.merge },
            ours: catalog.ours(),
        })
    }

    fn uninstall_steps(
        &self,
        state: &DeploymentState,
        modules: &dyn ModuleProbe,
    ) -> Result<Change, DeployError> {
        let (snapshots, catalog) = self.complete_scan(state, [])?;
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
        let removing = !state.endpoints.is_empty() || drops_entry(&steps, Direction::Apply, &ours);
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
        Ok(Change {
            operation: Operation::Uninstall,
            steps,
            next,
            outcome: Outcome::Uninstalled {
                endpoints: touched,
                retained,
            },
            ours,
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

fn registrations(
    state: &DeploymentState,
    catalog: &Catalog,
    registry: &dyn ComponentRegistry,
) -> Result<BTreeMap<Uuid, ComponentRegistration>, PortError> {
    let mut clsids = catalog.ours();
    clsids.extend(state.components.keys());
    let mut registered = BTreeMap::new();
    for clsid in clsids {
        if let Some(current) = registry.read(clsid)? {
            registered.insert(clsid, current);
        }
    }
    Ok(registered)
}

fn our_clsids<'s>(
    mut known: BTreeSet<Uuid>,
    states: impl IntoIterator<Item = &'s DeploymentState>,
    steps: &[Step],
) -> BTreeSet<Uuid> {
    known.extend(states.into_iter().flat_map(|s| s.components.keys()));
    known.extend(steps.iter().filter_map(|step| match step {
        Step::Component { clsid, .. } => Some(clsid),
        _ => None,
    }));
    known
}

fn check_environment(env: Environment) -> Result<(), DeployError> {
    let reasons = plan::environment_reasons(&env);
    if reasons.is_empty() {
        Ok(())
    } else {
        Err(DeployError::Refused { reasons })
    }
}

/// 原效果不可托管时，沿用 `known` 中首个托管它的注册的属性。
fn registration<'a>(
    hosted: Option<Uuid>,
    server_path: &str,
    catalog: &Catalog,
    known: impl IntoIterator<Item = &'a ComponentRegistration>,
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
    known
        .into_iter()
        .find(|c| c.hosts == Some(hosted))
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
        entry_clsids(key, before.as_ref()).any(|id| {
            ours.contains(&id) && !entry_clsids(key, after.as_ref()).any(|other| other == id)
        })
    })
}

struct Change {
    operation: Operation,
    steps: Vec<Step>,
    next: DeploymentState,
    outcome: Outcome,
    ours: BTreeSet<Uuid>,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::APO_CLSID;
    use crate::key::{COMPOSITE_SFX, format_clsid};
    use crate::value::FxValue;

    #[test]
    fn removing_one_own_entry_still_requires_restart_when_another_remains() {
        let proxy = uuid::uuid!("11111111-2222-4333-8444-555555555555");
        let steps = [Step::Effect {
            endpoint: EndpointId::from_u128(1),
            key: COMPOSITE_SFX,
            old: Some(FxValue::MultiString(vec![
                format_clsid(APO_CLSID),
                format_clsid(proxy),
            ])),
            new: Some(FxValue::MultiString(vec![format_clsid(APO_CLSID)])),
        }];
        let ours = [APO_CLSID, proxy].into();
        assert!(drops_entry(&steps, Direction::Apply, &ours));
        assert!(!drops_entry(&steps, Direction::Revert, &ours));
    }
}
