use serde::{Deserialize, Serialize};
use wavesprig_core::EndpointId;

use crate::key::PropertyKey;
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

impl Rollback {
    pub fn complete(&self) -> bool {
        self.error.is_none()
    }
}

pub(crate) enum Failure {
    Conflict(Box<Conflict>),
    Port(PortError),
}

pub(crate) fn execute<'a>(
    ports: Ports<'_>,
    steps: &'a [Step],
) -> Result<(), (Failure, Rollback, &'a [Step])> {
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
        let attempted = &steps[..attempted];
        return Err((failure, rollback(ports, attempted), attempted));
    }
    Ok(())
}

pub(crate) fn rollback(ports: Ports<'_>, steps: &[Step]) -> Rollback {
    let mut result = Rollback::default();
    for step in steps.iter().rev() {
        match apply(ports, step, Direction::Revert) {
            Ok(Some(conflict)) => result.conflicts.push(conflict),
            Ok(None) => {}
            Err(error) => {
                result.error = Some(error);
                break;
            }
        }
    }
    result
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
            if actual == *old {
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
