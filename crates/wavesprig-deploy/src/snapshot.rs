use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::key::{DISABLE_SYSFX, PropertyKey};
use crate::value::FxValue;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FxSnapshot {
    pub store_present: bool,
    pub sysfx_disabled: bool,
    pub values: BTreeMap<PropertyKey, FxValue>,
}

impl FxSnapshot {
    /// 端点属性、效果键及其子存储中，任一停用标志非 DWORD 0 即视为已停用。
    pub fn from_raw(
        other_disable_flags: &[FxValue],
        raw: impl IntoIterator<Item = (impl AsRef<str>, u32, impl AsRef<[u8]>)>,
    ) -> Self {
        let values: BTreeMap<PropertyKey, FxValue> = raw
            .into_iter()
            .filter_map(|(name, kind, bytes)| {
                Some((
                    name.as_ref().parse().ok()?,
                    FxValue::from_raw(kind, bytes.as_ref()),
                ))
            })
            .collect();
        let sysfx_disabled = other_disable_flags
            .iter()
            .chain(values.get(&DISABLE_SYSFX))
            .any(|v| v != &FxValue::DWord(0));
        Self {
            store_present: true,
            sysfx_disabled,
            values,
        }
    }

    pub fn get(&self, key: &PropertyKey) -> Option<&FxValue> {
        self.values.get(key)
    }
}
