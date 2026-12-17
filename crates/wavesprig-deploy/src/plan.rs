//! 驱动可能只认 LFX，也可能优先采用单个或组合 SFX。规划在每个候选位置
//! 托管原效果，不猜测系统会选哪一条链。

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::catalog::{Catalog, Role, chain_clsids, entry_texts};
use crate::component::{APO_CLSID, proxy_clsid};
use crate::key::{
    COMPOSITE_SFX, DEFAULT_MODE, ENTRY_KEYS, LFX, PropertyKey, SFX, SFX_MODES, format_clsid,
    parse_clsid, pid,
};
use crate::snapshot::FxSnapshot;
use crate::state::EndpointRecord;
use crate::value::FxValue;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignatureStatus {
    Unsigned,
    Invalid,
    ThirdParty,
    Microsoft,
}

impl fmt::Display for SignatureStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unsigned => "unsigned",
            Self::Invalid => "invalid",
            Self::ThirdParty => "third-party",
            Self::Microsoft => "Microsoft",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Environment {
    /// 音频保护是否开启（`DisableProtectedAudioDG` 未置 1）。
    pub audio_process_protected: bool,
    pub signature: SignatureStatus,
}

impl Environment {
    /// 只读评估时将未验证的签名视为未签名；部署时须使用实际验签结果。
    pub fn preview(audio_process_protected: bool, signature: Option<SignatureStatus>) -> Self {
        Self {
            audio_process_protected,
            signature: signature.unwrap_or(SignatureStatus::Unsigned),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectChange {
    pub key: PropertyKey,
    pub old: Option<FxValue>,
    pub new: Option<FxValue>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnablePlan {
    /// 启用后链中的 WaveSprig 条目：CLSID → 代理托管的原效果（基础 CLSID 为 `None`）。
    pub entries: BTreeMap<Uuid, Option<Uuid>>,
    /// 按执行顺序。
    pub changes: Vec<EffectChange>,
    /// 未改动但影响规划的值也参与漂移检测，例如启用后新增的 SFX。
    pub basis: BTreeMap<PropertyKey, Option<FxValue>>,
}

impl EnablePlan {
    pub fn record(&self, reader_sid: &str) -> EndpointRecord {
        let mut original = self.basis.clone();
        let mut applied = self.basis.clone();
        for change in &self.changes {
            original.insert(change.key, change.old.clone());
            applied.insert(change.key, change.new.clone());
        }
        EndpointRecord {
            reader_sid: reader_sid.to_owned(),
            original,
            applied,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum Reason {
    NoEffectStore,
    SystemEffectsDisabled,
    UnrecognizedValue { key: PropertyKey, kind: u32 },
    SignatureInvalid,
    SignatureRejected { signature: SignatureStatus },
    HostedEffectMissing { clsid: Uuid },
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoEffectStore => f.write_str("endpoint has no effect store (FxProperties)"),
            Self::SystemEffectsDisabled => f.write_str("audio enhancements are disabled"),
            Self::UnrecognizedValue { key, kind } => {
                write!(f, "unrecognized value for {key} (type {kind})")
            }
            Self::SignatureInvalid => f.write_str("APO DLL signature is invalid"),
            Self::SignatureRejected { signature } => write!(
                f,
                "protected audio process requires a Microsoft signature; DLL is {signature}"
            ),
            Self::HostedEffectMissing { clsid } => write!(
                f,
                "effect {} to host is not registered or its DLL is missing",
                format_clsid(*clsid)
            ),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diff {
    pub key: PropertyKey,
    pub expected: Option<FxValue>,
    pub actual: Option<FxValue>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Assessment {
    Ready {
        plan: EnablePlan,
    },
    Unsupported {
        reasons: Vec<Reason>,
    },
    Enabled,
    Drifted {
        recorded: bool,
        entry_present: bool,
        diffs: Vec<Diff>,
    },
}

pub fn assess(
    snapshot: &FxSnapshot,
    record: Option<&EndpointRecord>,
    env: &Environment,
    catalog: &Catalog,
) -> Assessment {
    let entry_present = contains_entry(snapshot, catalog);
    match record {
        Some(record) => {
            let diffs = drift(snapshot, record);
            if diffs.is_empty() {
                Assessment::Enabled
            } else {
                Assessment::Drifted {
                    recorded: true,
                    entry_present,
                    diffs,
                }
            }
        }
        None if entry_present => Assessment::Drifted {
            recorded: false,
            entry_present,
            diffs: Vec::new(),
        },
        None => match plan_enable(snapshot, env, catalog) {
            Ok(plan) => Assessment::Ready { plan },
            Err(reasons) => Assessment::Unsupported { reasons },
        },
    }
}

pub fn environment_reasons(env: &Environment) -> Vec<Reason> {
    match env.signature {
        SignatureStatus::Invalid => vec![Reason::SignatureInvalid],
        signature if env.audio_process_protected && signature != SignatureStatus::Microsoft => {
            vec![Reason::SignatureRejected { signature }]
        }
        _ => Vec::new(),
    }
}

/// 仅有 LFX/GFX 时新增 SFX 会让系统忽略原有效果。已有 MFX/EFX 而缺少 SFX 时，
/// 系统可能忽略 LFX，需补组合 SFX 和 DEFAULT 模式。空列表视为没有效果。
pub fn plan_enable(
    snapshot: &FxSnapshot,
    env: &Environment,
    catalog: &Catalog,
) -> Result<EnablePlan, Vec<Reason>> {
    let mut refused = environment_reasons(env);
    if !snapshot.store_present {
        refused.push(Reason::NoEffectStore);
        return Err(refused);
    }
    if snapshot.sysfx_disabled {
        refused.push(Reason::SystemEffectsDisabled);
    }
    let layout = match Layout::read(snapshot) {
        Ok(layout) => layout,
        Err(unrecognized) => {
            refused.extend(unrecognized);
            return Err(refused);
        }
    };
    refused.extend(
        layout
            .hosted()
            .into_iter()
            .filter(|hosted| catalog.hostable(*hosted).is_none())
            .map(|clsid| Reason::HostedEffectMissing { clsid }),
    );
    if refused.is_empty() {
        Ok(layout.plan(snapshot))
    } else {
        Err(refused)
    }
}

/// 在三方合并后的链上重新规划。同一键只写一次，避免分流中途消失。
pub fn plan_repair(
    snapshot: &FxSnapshot,
    record: &EndpointRecord,
    env: &Environment,
    catalog: &Catalog,
) -> Result<(EnablePlan, Vec<EffectChange>), Vec<Reason>> {
    let removal = plan_disable(snapshot, Some(record), catalog).changes;
    let mut reverted = snapshot.clone();
    for change in &removal {
        match &change.new {
            Some(value) => reverted.values.insert(change.key, value.clone()),
            None => reverted.values.remove(&change.key),
        };
    }
    let plan = plan_enable(&reverted, env, catalog)?;
    let mut changes: Vec<EffectChange> = plan
        .changes
        .iter()
        .map(|c| EffectChange {
            key: c.key,
            old: snapshot.get(&c.key).cloned(),
            new: c.new.clone(),
        })
        .collect();
    changes.extend(
        removal
            .into_iter()
            .filter(|r| plan.changes.iter().all(|c| c.key != r.key)),
    );
    changes.retain(|c| c.old != c.new);
    Ok((plan, changes))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Merge {
    RestoreOriginal,
    RevertEntries,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisablePlan {
    pub merge: Merge,
    pub changes: Vec<EffectChange>,
}

/// 链未变则逐字节还原；否则仅撤销自己的条目，不依赖原效果仍有注册。
pub fn plan_disable(
    snapshot: &FxSnapshot,
    record: Option<&EndpointRecord>,
    catalog: &Catalog,
) -> DisablePlan {
    if !snapshot.store_present {
        return DisablePlan {
            merge: Merge::RevertEntries,
            changes: Vec::new(),
        };
    }
    match record {
        Some(record)
            if record
                .applied
                .iter()
                .all(|(key, applied)| equivalent(key, snapshot.get(key), applied.as_ref())) =>
        {
            DisablePlan {
                merge: Merge::RestoreOriginal,
                changes: restore(snapshot, record),
            }
        }
        _ => DisablePlan {
            merge: Merge::RevertEntries,
            changes: revert_entries(snapshot, catalog, record),
        },
    }
}

/// 先写回原有效果、后删除，原有效果在任何中间状态都不会从链中消失；新建的组合列表先于为它补的处理模式删除。
fn restore(snapshot: &FxSnapshot, record: &EndpointRecord) -> Vec<EffectChange> {
    let order = |key: &PropertyKey| RESTORE_ORDER.iter().position(|k| k == key);
    let mut keys: Vec<_> = record.original.keys().collect();
    keys.sort_by_key(|key| (order(key).unwrap_or(usize::MAX), **key));
    keys.into_iter()
        .filter_map(|key| {
            let original = &record.original[key];
            let current = snapshot.get(key);
            (current != original.as_ref()).then(|| EffectChange {
                key: *key,
                old: current.cloned(),
                new: original.clone(),
            })
        })
        .collect()
}

const RESTORE_ORDER: [PropertyKey; 4] = [LFX, SFX, COMPOSITE_SFX, SFX_MODES];

pub fn adopt(snapshot: &FxSnapshot, catalog: &Catalog, reader_sid: &str) -> EndpointRecord {
    let original: BTreeMap<_, _> = revert_entries(snapshot, catalog, None)
        .into_iter()
        .map(|c| (c.key, c.new))
        .collect();
    EndpointRecord {
        reader_sid: reader_sid.to_owned(),
        applied: original
            .keys()
            .map(|key| (*key, snapshot.get(key).cloned()))
            .collect(),
        original,
    }
}

pub fn contains_entry(snapshot: &FxSnapshot, catalog: &Catalog) -> bool {
    chain_clsids(snapshot).any(|id| catalog.is_ours(id))
}

pub(crate) fn entries(snapshot: &FxSnapshot, catalog: &Catalog) -> BTreeMap<Uuid, Option<Uuid>> {
    chain_clsids(snapshot)
        .filter_map(|id| match catalog.role(id) {
            Role::Foreign => None,
            Role::Tap => Some((id, None)),
            Role::Host { hosted } => Some((id, Some(hosted))),
        })
        .collect()
}

/// 换回的 CLSID 沿用 `record` 中原值的写法；组合列表因此变空时视为不存在。
fn revert_entries(
    snapshot: &FxSnapshot,
    catalog: &Catalog,
    record: Option<&EndpointRecord>,
) -> Vec<EffectChange> {
    let spelling: BTreeMap<Uuid, &str> = record
        .into_iter()
        .flat_map(|r| {
            ENTRY_KEYS
                .iter()
                .filter_map(|key| entry_texts(key, r.original.get(key)?.as_ref()?))
        })
        .flatten()
        .filter_map(|text| Some((parse_clsid(text)?, text.as_str())))
        .collect();
    let revert = |text: &str| -> Option<String> {
        match parse_clsid(text).map(|id| catalog.role(id)) {
            None | Some(Role::Foreign) => Some(text.to_owned()),
            Some(Role::Tap) => None,
            Some(Role::Host { hosted }) => Some(
                spelling
                    .get(&hosted)
                    .map_or_else(|| format_clsid(hosted), |t| (*t).to_owned()),
            ),
        }
    };
    ENTRY_KEYS
        .into_iter()
        .filter_map(|key| {
            let current = snapshot.get(&key);
            let reverted = match (key, current) {
                (COMPOSITE_SFX, Some(FxValue::MultiString(list))) => {
                    let rest: Vec<String> = list.iter().filter_map(|t| revert(t)).collect();
                    (!rest.is_empty() || list.is_empty()).then_some(FxValue::MultiString(rest))
                }
                (LFX | SFX, Some(FxValue::String(text))) => revert(text).map(FxValue::String),
                _ => return None,
            };
            (reverted.as_ref() != current).then(|| EffectChange {
                key,
                old: current.cloned(),
                new: reverted,
            })
        })
        .collect()
}

fn drift(snapshot: &FxSnapshot, record: &EndpointRecord) -> Vec<Diff> {
    record
        .applied
        .iter()
        .filter_map(|(key, expected)| {
            let actual = snapshot.get(key);
            (actual != expected.as_ref()).then(|| Diff {
                key: *key,
                expected: expected.clone(),
                actual: actual.cloned(),
            })
        })
        .collect()
}

pub(crate) fn has_entry(
    key: &PropertyKey,
    value: Option<&FxValue>,
    is_ours: impl Fn(Uuid) -> bool,
) -> bool {
    value
        .and_then(|value| entry_texts(key, value))
        .is_some_and(|texts| texts.iter().any(|t| parse_clsid(t).is_some_and(&is_ours)))
}

// 只有整个值都是合法 CLSID 时才忽略大小写，异常值严格按原样比较。
fn equivalent(key: &PropertyKey, a: Option<&FxValue>, b: Option<&FxValue>) -> bool {
    if a == b {
        return true;
    }
    let texts = |v| entry_texts(key, v);
    match (a.and_then(texts), b.and_then(texts)) {
        (Some(a), Some(b)) if a.len() == b.len() => a
            .iter()
            .zip(b)
            .all(|(a, b)| parse_clsid(a).is_some_and(|id| parse_clsid(b) == Some(id))),
        _ => false,
    }
}

struct Layout<'a> {
    lfx: Option<Uuid>,
    sfx: Option<Uuid>,
    composite_sfx: Option<&'a [String]>,
    create: bool,
    modes: Option<&'a [String]>,
}

impl<'a> Layout<'a> {
    fn read(snapshot: &'a FxSnapshot) -> Result<Self, Vec<Reason>> {
        let mut errors = Vec::new();
        let mut single = |key: PropertyKey| {
            let value = snapshot.get(&key)?;
            match value.as_str().and_then(parse_clsid) {
                Some(id) => Some(id),
                None => {
                    errors.push(Reason::UnrecognizedValue {
                        key,
                        kind: value.kind(),
                    });
                    None
                }
            }
        };
        let lfx = single(LFX);
        let sfx = single(SFX);
        let other_single = [pid::MFX, pid::EFX].map(|pid| single(PropertyKey::fx(pid)));

        let mut list = |key: PropertyKey, clsids: bool| {
            let value = snapshot.get(&key)?;
            match value
                .as_multi()
                .filter(|l| !clsids || l.iter().all(|t| parse_clsid(t).is_some()))
            {
                Some(list) => Some(list),
                None => {
                    errors.push(Reason::UnrecognizedValue {
                        key,
                        kind: value.kind(),
                    });
                    None
                }
            }
        };
        let composite_sfx = list(COMPOSITE_SFX, true);
        let other_lists =
            [pid::COMPOSITE_MFX, pid::COMPOSITE_EFX].map(|pid| list(PropertyKey::fx(pid), true));
        let has_sfx = sfx.is_some() || composite_sfx.is_some_and(|l| !l.is_empty());
        let other_modern = other_single.iter().any(Option::is_some)
            || other_lists.iter().flatten().any(|l| !l.is_empty());
        let create = !has_sfx && other_modern;
        let modes = if create { list(SFX_MODES, false) } else { None };
        if !errors.is_empty() {
            return Err(errors);
        }
        Ok(Self {
            lfx,
            sfx,
            composite_sfx,
            create,
            modes,
        })
    }

    /// 各位置上要托管的原效果，按 LFX、单个 SFX、组合列表首项的顺序去重。
    fn hosted(&self) -> Vec<Uuid> {
        let heads = [
            self.lfx,
            self.sfx,
            self.composite_sfx.and_then(|l| parse_clsid(l.first()?)),
        ];
        let mut hosted = Vec::new();
        for id in heads.into_iter().flatten() {
            if !hosted.contains(&id) {
                hosted.push(id);
            }
        }
        hosted
    }

    fn plan(&self, snapshot: &FxSnapshot) -> EnablePlan {
        let mut entries = BTreeMap::new();
        let mut entry = |hosted: Option<Uuid>| {
            let clsid = hosted.map_or(APO_CLSID, proxy_clsid);
            entries.insert(clsid, hosted);
            format_clsid(clsid)
        };
        let mut changes = Vec::new();
        let mut replace = |key, new| {
            changes.push(EffectChange {
                key,
                old: snapshot.get(&key).cloned(),
                new: Some(new),
            })
        };
        // 处理模式必须先于新列表写入。
        let modes = self.modes.unwrap_or_default();
        if self.create && !modes.iter().any(|m| parse_clsid(m) == Some(DEFAULT_MODE)) {
            let mut modes = modes.to_vec();
            modes.push(format_clsid(DEFAULT_MODE));
            replace(SFX_MODES, FxValue::MultiString(modes));
        }
        replace(LFX, FxValue::String(entry(self.lfx)));
        if let Some(sfx) = self.sfx {
            replace(SFX, FxValue::String(entry(Some(sfx))));
        }
        if let Some([first, rest @ ..]) = self.composite_sfx {
            let list = std::iter::once(entry(parse_clsid(first)))
                .chain(rest.iter().cloned())
                .collect();
            replace(COMPOSITE_SFX, FxValue::MultiString(list));
        } else if self.create {
            replace(COMPOSITE_SFX, FxValue::MultiString(vec![entry(None)]));
        }
        let basis = PLAN_KEYS
            .into_iter()
            .chain(self.create.then_some(SFX_MODES))
            .filter(|key| changes.iter().all(|c| c.key != *key))
            .map(|key| (key, snapshot.get(&key).cloned()))
            .collect();
        EnablePlan {
            entries,
            changes,
            basis,
        }
    }
}

const PLAN_KEYS: [PropertyKey; 7] = [
    LFX,
    SFX,
    COMPOSITE_SFX,
    PropertyKey::fx(pid::MFX),
    PropertyKey::fx(pid::EFX),
    PropertyKey::fx(pid::COMPOSITE_MFX),
    PropertyKey::fx(pid::COMPOSITE_EFX),
];
