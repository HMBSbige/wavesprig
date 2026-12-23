use std::collections::{BTreeMap, BTreeSet};

use uuid::Uuid;

use crate::component::{
    APO_CLSID, ApoProperties, ApoRegistration, ComponentRegistration, proxy_clsid,
};
use crate::key::{COMPOSITE_SFX, ENTRY_KEYS, PropertyKey, parse_clsid};
use crate::ports::{ComponentRegistry, PortError};
use crate::snapshot::FxSnapshot;
use crate::value::FxValue;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Foreign,
    Tap,
    Host { hosted: Uuid },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Catalog {
    /// 代理 → 它托管的 CLSID。
    proxies: BTreeMap<Uuid, Uuid>,
    /// 查找过的 CLSID 的注册；找不到时为 `None`。
    registrations: BTreeMap<Uuid, Option<ApoRegistration>>,
}

impl Catalog {
    pub fn read<'a>(
        components: impl IntoIterator<Item = &'a ComponentRegistration>,
        snapshots: impl IntoIterator<Item = &'a FxSnapshot>,
        registry: &dyn ComponentRegistry,
    ) -> Result<Self, PortError> {
        let mut catalog = Self::default();
        for component in components {
            if let Some(hosted) = component.hosts {
                catalog.proxies.insert(component.clsid, hosted);
            }
        }
        catalog.look_up(snapshots.into_iter().flat_map(chain_clsids), registry)?;
        Ok(catalog)
    }

    /// 无部署记录时，Hosts 反算出的代理 CLSID 也必须匹配。
    pub fn look_up(
        &mut self,
        clsids: impl IntoIterator<Item = Uuid>,
        registry: &dyn ComponentRegistry,
    ) -> Result<(), PortError> {
        for clsid in clsids {
            if clsid == APO_CLSID || self.registrations.contains_key(&clsid) {
                continue;
            }
            let found = registry.find(clsid)?;
            if let Some(hosted) = found.as_ref().and_then(|f| f.hosts)
                && proxy_clsid(hosted) == clsid
            {
                self.proxies.insert(clsid, hosted);
            }
            self.registrations.insert(clsid, found);
        }
        Ok(())
    }

    /// 再查找链中各代理所托管的原效果：重新注册代理时要用它当前的注册。
    pub fn look_up_hosted(&mut self, registry: &dyn ComponentRegistry) -> Result<(), PortError> {
        let hosted: Vec<Uuid> = self
            .proxies
            .iter()
            .filter(|(proxy, _)| self.registrations.contains_key(proxy))
            .map(|(_, hosted)| *hosted)
            .collect();
        self.look_up(hosted, registry)
    }

    pub fn role(&self, clsid: Uuid) -> Role {
        match self.proxies.get(&clsid) {
            _ if clsid == APO_CLSID => Role::Tap,
            Some(&hosted) => Role::Host { hosted },
            None => Role::Foreign,
        }
    }

    pub fn is_ours(&self, clsid: Uuid) -> bool {
        self.role(clsid) != Role::Foreign
    }

    pub(crate) fn ours(&self) -> BTreeSet<Uuid> {
        self.proxies.keys().copied().chain([APO_CLSID]).collect()
    }

    pub fn registration(&self, clsid: Uuid) -> Option<&ApoRegistration> {
        self.registrations.get(&clsid)?.as_ref()
    }

    pub(crate) fn hostable(&self, clsid: Uuid) -> Option<&ApoProperties> {
        let found = self.registration(clsid)?;
        found.properties.as_ref().filter(|_| found.server_present)
    }
}

pub fn chain_clsids(snapshot: &FxSnapshot) -> impl Iterator<Item = Uuid> {
    ENTRY_KEYS
        .iter()
        .flat_map(|key| entry_clsids(key, snapshot.get(key)))
}

pub(crate) fn entry_clsids(
    key: &PropertyKey,
    value: Option<&FxValue>,
) -> impl Iterator<Item = Uuid> {
    value
        .and_then(|value| entry_texts(key, value))
        .into_iter()
        .flatten()
        .filter_map(|text| parse_clsid(text))
}

pub(crate) fn entry_texts<'v>(key: &PropertyKey, value: &'v FxValue) -> Option<&'v [String]> {
    match value {
        FxValue::MultiString(list) if *key == COMPOSITE_SFX => Some(list),
        FxValue::String(text) if *key != COMPOSITE_SFX && ENTRY_KEYS.contains(key) => {
            Some(std::slice::from_ref(text))
        }
        _ => None,
    }
}
