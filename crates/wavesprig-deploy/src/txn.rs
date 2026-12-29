use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wavesprig_core::EndpointId;

use crate::catalog::{chain_clsids, entry_clsids};
use crate::component::ComponentRegistration;
use crate::key::{COMPOSITE_SFX, DEFAULT_MODE, PropertyKey, SFX_MODES, parse_clsid};
use crate::ports::{ComponentRegistry, EffectStore, PortError, StateStore};
use crate::state::Step;
use crate::value::FxValue;

#[derive(Clone, Copy)]
pub(crate) struct Ports<'a> {
    pub effects: &'a dyn EffectStore,
    pub state: &'a dyn StateStore,
    pub components: &'a dyn ComponentRegistry,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "target", rename_all = "snake_case")]
pub enum Conflict {
    Effect {
        endpoint: EndpointId,
        key: PropertyKey,
        expected: Option<FxValue>,
        actual: Option<FxValue>,
    },
    Reader {
        endpoint: EndpointId,
        expected: Option<String>,
        actual: Option<String>,
    },
}

/// 回滚结果：保留下来的外部改动，以及使回滚中止的存储错误（此时日志保留待下次恢复）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rollback {
    pub conflicts: Vec<Conflict>,
    pub error: Option<PortError>,
}

pub(crate) enum Failure {
    Conflict(Box<Conflict>),
    Port(PortError),
}

/// 失败时不自行回滚，连同原因返回需要回滚的步骤。
pub(crate) fn execute<'a>(
    ports: Ports<'_>,
    steps: &'a [Step],
) -> Result<(), (Failure, &'a [Step])> {
    for (index, step) in steps.iter().enumerate() {
        let (failure, attempted) = match apply(ports, step, Direction::Apply) {
            Ok(None) => continue,
            Ok(Some(conflict)) => (Failure::Conflict(Box::new(conflict)), index),
            // 写入是否已生效不确定，失败的这一步也参与回滚。
            Err(error) => (Failure::Port(error), index + 1),
        };
        #[expect(
            clippy::indexing_slicing,
            reason = "当前步骤来自 steps，回滚前缀最多包含当前步骤"
        )]
        return Err((failure, &steps[..attempted]));
    }
    Ok(())
}

/// 清除日志时须一并保留的依赖，包括当前链和音频服务可能缓存的链。
#[derive(Default)]
pub(crate) struct RetainedDependencies {
    pub components: BTreeMap<Uuid, ComponentRegistration>,
    pub readers: BTreeMap<EndpointId, String>,
}

pub(crate) fn rollback(
    ports: Ports<'_>,
    steps: &[Step],
    ours: &BTreeSet<Uuid>,
) -> (Rollback, RetainedDependencies) {
    let mut result = Rollback::default();
    let mut retained = RetainedDependencies::default();
    // 写入失败也可能已经生效；恢复时日志无法证明哪些步骤尚未执行。
    let published: BTreeSet<_> = steps
        .iter()
        .filter_map(|step| match step {
            Step::Effect { key, new, .. } => Some((key, new.as_ref())),
            _ => None,
        })
        .flat_map(|(key, value)| entry_clsids(key, value))
        .collect();
    for step in steps.iter().rev() {
        let reverted =
            retain_dependency(ports, step, ours, &published, &mut retained).and_then(|keep| {
                if keep {
                    Ok(None)
                } else {
                    apply(ports, step, Direction::Revert)
                }
            });
        match reverted {
            Ok(Some(conflict)) => result.conflicts.push(conflict),
            Ok(None) => {}
            Err(error) => {
                result.error = Some(error);
                break;
            }
        }
    }
    (result, retained)
}

/// 模式和读者随实际链回滚；曾发布的组件交由卸载在确认音频服务重启后注销。
fn retain_dependency(
    ports: Ports<'_>,
    step: &Step,
    ours: &BTreeSet<Uuid>,
    published: &BTreeSet<Uuid>,
    retained: &mut RetainedDependencies,
) -> Result<bool, PortError> {
    match step {
        Step::Effect {
            endpoint,
            key,
            old,
            new,
        } if *key == SFX_MODES => {
            let has_default = |value: &Option<FxValue>| {
                value
                    .as_ref()
                    .and_then(FxValue::as_multi)
                    .is_some_and(|modes| {
                        modes
                            .iter()
                            .any(|mode| parse_clsid(mode) == Some(DEFAULT_MODE))
                    })
            };
            // 只保留为新链补的模式；停用的回滚仍必须先恢复模式，再恢复链。
            if has_default(old) || !has_default(new) {
                return Ok(false);
            }
            let snapshot = ports.effects.snapshot(*endpoint)?;
            if snapshot.get(key) == new.as_ref()
                && snapshot
                    .get(&COMPOSITE_SFX)
                    .and_then(FxValue::as_multi)
                    .is_some_and(|entries| !entries.is_empty())
            {
                return Ok(true);
            }
        }
        Step::Reader {
            endpoint,
            old: None,
            new: Some(reader),
        } => {
            let snapshot = ports.effects.snapshot(*endpoint)?;
            if chain_clsids(&snapshot).any(|id| ours.contains(&id)) {
                let actual = ports.state.reader(*endpoint)?;
                if actual.as_ref().is_some_and(|sid| sid != reader) {
                    // 外部读者改动仍交给比较并交换报告，不覆盖它。
                    return Ok(false);
                }
                if actual.is_none() {
                    ports.state.set_reader(*endpoint, Some(reader.as_str()))?;
                }
                retained.readers.insert(*endpoint, reader.clone());
                return Ok(true);
            }
        }
        Step::Component {
            clsid,
            old: None,
            new: Some(registration),
        } => {
            let mut keep = published.contains(clsid);
            if !keep {
                for endpoint in ports.effects.endpoints()? {
                    let snapshot = ports.effects.snapshot(endpoint)?;
                    if chain_clsids(&snapshot).any(|id| id == *clsid) {
                        keep = true;
                        break;
                    }
                }
            }
            if keep {
                if ports.components.read(*clsid)?.as_ref() != Some(registration.as_ref()) {
                    ports
                        .components
                        .write(*clsid, Some(registration.as_ref()))?;
                }
                retained
                    .components
                    .insert(*clsid, registration.as_ref().clone());
                return Ok(true);
            }
        }
        _ => {}
    }
    Ok(false)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Direction {
    Apply,
    Revert,
}

impl Direction {
    pub(crate) fn values<'a, T>(self, old: &'a T, new: &'a T) -> (&'a T, &'a T) {
        match self {
            Self::Apply => (old, new),
            Self::Revert => (new, old),
        }
    }
}

// 正向写入只接受预期旧值；回滚还允许已还原的值，以便中断后重复执行。
fn apply(
    ports: Ports<'_>,
    step: &Step,
    direction: Direction,
) -> Result<Option<Conflict>, PortError> {
    match step {
        Step::Effect {
            endpoint,
            key,
            old,
            new,
        } => {
            let (old, new) = direction.values(old, new);
            let actual = ports.effects.read(*endpoint, key)?;
            // 值缺失不代表删除已生效：端点或整个存储也可能已被外部移除。
            if actual == *old
                && (direction == Direction::Apply
                    || ports.effects.snapshot(*endpoint)?.store_present)
            {
                ports.effects.write(*endpoint, key, new.as_ref())?;
            } else if direction == Direction::Apply || actual != *new {
                return Ok(Some(Conflict::Effect {
                    endpoint: *endpoint,
                    key: *key,
                    expected: old.clone(),
                    actual,
                }));
            }
        }
        Step::Reader { endpoint, old, new } => {
            let (old, new) = direction.values(old, new);
            let actual = ports.state.reader(*endpoint)?;
            if actual == *old {
                ports.state.set_reader(*endpoint, new.as_deref())?;
            } else if direction == Direction::Apply || actual != *new {
                return Ok(Some(Conflict::Reader {
                    endpoint: *endpoint,
                    expected: old.clone(),
                    actual,
                }));
            }
        }
        Step::Component { clsid, old, new } => {
            let (_, target) = direction.values(old, new);
            if direction == Direction::Apply
                || ports.components.read(*clsid)?.as_ref() != target.as_deref()
            {
                ports.components.write(*clsid, target.as_deref())?;
            }
        }
    }
    Ok(None)
}
