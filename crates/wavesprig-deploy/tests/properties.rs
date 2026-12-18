#![cfg(test)]

mod common;

use std::collections::{BTreeMap, BTreeSet};

use common::*;
use proptest::prelude::*;
use uuid::Uuid;
use wavesprig_core::EndpointId;
use wavesprig_deploy::memory::{Fault, MemorySystem, World};
use wavesprig_deploy::{
    APO_CLSID, ApoRegistration, Catalog, ENTRY_KEYS, FxSnapshot, FxValue, LFX, PropertyKey, Report,
    SFX_MODES, Status, chain_clsids, pid, proxy_clsid,
};

const EP: EndpointId = EndpointId::from_u128(0x7e57_0000_0000_4000_8000_0000_0000_0000);
const VENDOR: Uuid = uuid::uuid!("eeee1005-0000-4000-8000-000000001005");

fn sample(n: u128) -> Uuid {
    Uuid::from_u128(0x1000_0000_0000_4000_8000_0000_0000_0000 | n)
}

fn clsid() -> impl Strategy<Value = String> {
    // 少量取值以便制造重复与大小写不同的同一 CLSID。
    (0u128..6, any::<bool>()).prop_map(|(n, upper)| {
        let id = sample(n);
        if upper {
            format!("{:X}", id.braced())
        } else {
            id.braced().to_string()
        }
    })
}

fn snapshot() -> impl Strategy<Value = FxSnapshot> {
    (
        prop::option::of(prop::collection::vec(clsid(), 0..4)),
        prop::option::of(clsid()),
        prop::option::of(clsid()),
        prop::option::of(prop::collection::vec(clsid(), 0..2)),
        prop::option::of(clsid()),
        prop::option::of(clsid()),
        prop::option::of(prop::collection::vec(
            prop_oneof![Just(DEFAULT_MODE.to_owned()), clsid()],
            0..3,
        )),
        prop::collection::btree_map(0u32..40, any::<u32>(), 0..6),
        prop::bool::weighted(0.05),
        prop::bool::weighted(0.95),
    )
        .prop_map(
            |(composite, sfx, mfx, composite_efx, lfx, gfx, modes, vendor, disabled, present)| {
                let mut s = FxSnapshot {
                    store_present: present,
                    sysfx_disabled: disabled,
                    ..FxSnapshot::default()
                };
                if !present {
                    return s;
                }
                let v = &mut s.values;
                if let Some(list) = composite {
                    v.insert(fx(pid::COMPOSITE_SFX), FxValue::MultiString(list));
                }
                sfx.map(|t| v.insert(fx(pid::SFX), FxValue::String(t)));
                mfx.map(|t| v.insert(fx(pid::MFX), FxValue::String(t)));
                composite_efx.map(|l| v.insert(fx(pid::COMPOSITE_EFX), FxValue::MultiString(l)));
                lfx.map(|t| v.insert(LFX, FxValue::String(t)));
                gfx.map(|t| v.insert(fx(pid::POST_MIX), FxValue::String(t)));
                modes.map(|m| v.insert(SFX_MODES, FxValue::MultiString(m)));
                for (p, value) in vendor {
                    v.insert(PropertyKey::new(VENDOR, p), FxValue::DWord(value));
                }
                s
            },
        )
}

fn fault() -> impl Strategy<Value = Option<Fault>> {
    prop_oneof![
        Just(None),
        (0usize..8).prop_map(|n| Some(Fault::FailWrite(n))),
        (0usize..8).prop_map(|n| Some(Fault::CrashAfter(n))),
    ]
}

#[derive(Clone, Debug)]
enum External {
    AddToComposite(usize, String),
    SetSingle(String),
    SetLfx(String),
    ReplaceComposite(Vec<String>),
    RemoveComposite,
    Vendor(u32, u32),
}

fn external() -> impl Strategy<Value = External> {
    prop_oneof![
        (0usize..4, clsid()).prop_map(|(i, c)| External::AddToComposite(i, c)),
        clsid().prop_map(External::SetSingle),
        clsid().prop_map(External::SetLfx),
        prop::collection::vec(clsid(), 1..3).prop_map(External::ReplaceComposite),
        Just(External::RemoveComposite),
        (0u32..40, any::<u32>()).prop_map(|(p, v)| External::Vendor(p, v)),
    ]
}

fn apply_external(snapshot: &mut FxSnapshot, change: &External) {
    let v = &mut snapshot.values;
    match change {
        External::AddToComposite(at, c) => {
            if let Some(FxValue::MultiString(list)) = v.get_mut(&fx(pid::COMPOSITE_SFX)) {
                list.insert((*at).min(list.len()), c.clone());
            }
        }
        External::SetSingle(c) => _ = v.insert(fx(pid::SFX), FxValue::String(c.clone())),
        External::SetLfx(c) => _ = v.insert(LFX, FxValue::String(c.clone())),
        External::ReplaceComposite(l) => {
            _ = v.insert(fx(pid::COMPOSITE_SFX), FxValue::MultiString(l.clone()));
        }
        External::RemoveComposite => _ = v.remove(&fx(pid::COMPOSITE_SFX)),
        External::Vendor(p, value) => {
            _ = v.insert(PropertyKey::new(VENDOR, *p), FxValue::DWord(*value));
        }
    }
}

/// 前四个样例 CLSID 已注册可托管，第五个的 DLL 不存在，第六个没有注册。
fn registrations() -> BTreeMap<Uuid, ApoRegistration> {
    (0..5)
        .map(|n| {
            let registration = ApoRegistration {
                server_present: n < 4,
                ..original(&format!("Sample{n}"))
            };
            (sample(n), registration)
        })
        .collect()
}

fn system(snapshot: FxSnapshot) -> MemorySystem {
    MemorySystem::new(World {
        endpoints: [(EP, snapshot)].into(),
        apos: registrations(),
        ..World::default()
    })
}

fn foreign_entries(snapshot: &FxSnapshot) -> BTreeSet<Uuid> {
    let hosted: BTreeMap<Uuid, Uuid> = (0..6)
        .map(|n| (proxy_clsid(sample(n)), sample(n)))
        .collect();
    chain_clsids(snapshot)
        .filter(|id| *id != APO_CLSID)
        .map(|id| hosted.get(&id).copied().unwrap_or(id))
        .collect()
}

fn components_consistent(world: &World) -> bool {
    !world.components.is_empty()
        && world
            .components
            .iter()
            .all(|(clsid, registration)| *registration == expected_registration(world, *clsid))
}

fn ok(report: &Report) -> bool {
    matches!(report.result, Status::Succeeded { .. })
}

/// 带故障执行一次操作；中断则重启并恢复（恢复本身也可能再中断一次）。
fn run_with_fault(
    system: &MemorySystem,
    fault: Option<Fault>,
    recovery_fault: Option<Fault>,
    op: impl Fn(&MemorySystem) -> Report,
) -> bool {
    system.inject(fault);
    let succeeded = ok(&op(system));
    if matches!(fault, Some(Fault::CrashAfter(_))) {
        system.restart();
        system.inject(recovery_fault);
        if !ok(&deployer(system).recover()) {
            system.restart();
            assert!(ok(&deployer(system).recover()));
        }
    }
    system.restart();
    succeeded
}

fn enable(system: &MemorySystem) -> Report {
    deployer(system).enable(EP, READER, &OPEN, DLL)
}

fn change_chain(system: &MemorySystem, changes: &[External]) -> FxSnapshot {
    system.external(|w| {
        let s = w.endpoints.get_mut(&EP).unwrap();
        for change in changes {
            apply_external(s, change);
        }
    });
    system.world().endpoints.remove(&EP).unwrap()
}

fn assert_preserved(world: &World, changed: &FxSnapshot) -> Result<(), TestCaseError> {
    let after = &world.endpoints[&EP];
    prop_assert_eq!(entry_count(world, EP), 0);
    prop_assert_eq!(foreign_entries(after), foreign_entries(changed));
    for (key, value) in &changed.values {
        if !ENTRY_KEYS.contains(key) && *key != SFX_MODES {
            prop_assert_eq!(after.get(key), Some(value));
        }
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn registry_decoding_is_lossless(kind in 0u32..10, bytes in prop::collection::vec(any::<u8>(), 0..96)) {
        let value = FxValue::from_raw(kind, &bytes);
        prop_assert_eq!(value.kind(), kind);
        prop_assert_eq!(value.to_raw(), bytes);
    }

    /// 任意步骤失败或中断后，要么完全回到原状，要么处于一致的已启用状态。
    #[test]
    fn enable_is_atomic(
        snapshot in snapshot(),
        fault in fault(),
        recovery_fault in fault(),
    ) {
        let system = system(snapshot.clone());
        let before = observable(&system.world());
        let catalog = Catalog::read([], [&snapshot], &system).unwrap();
        let enableable = wavesprig_deploy::plan_enable(&snapshot, &OPEN, &catalog).is_ok();
        let succeeded = run_with_fault(&system, fault, recovery_fault, enable);
        let world = system.world();
        prop_assert!(!succeeded || enableable);
        if succeeded && !matches!(fault, Some(Fault::CrashAfter(_))) {
            assert_enabled(&world, EP);
        } else if deployment(&world).endpoints.is_empty() {
            prop_assert_eq!(observable(&world), before);
        } else {
            assert_enabled(&world, EP);
        }
        if fault.is_none() {
            prop_assert_eq!(succeeded, enableable);
        }
    }

    #[test]
    fn enable_disable_round_trip(snapshot in snapshot(), repeat in 1usize..3) {
        let system = system(snapshot);
        let before = observable_endpoints(&system.world());
        let mut entries = None;
        for _ in 0..repeat {
            if !ok(&enable(&system)) {
                return Ok(());
            }
            assert_enabled(&system.world(), EP);
            let count = entry_count(&system.world(), EP);
            prop_assert_eq!(*entries.get_or_insert(count), count);
        }
        for _ in 0..repeat {
            prop_assert!(ok(&deployer(&system).disable(EP)));
        }
        let world = system.world();
        prop_assert_eq!(observable_endpoints(&world), before);
        prop_assert!(components_consistent(&world));
    }

    #[test]
    fn repair_accepts_external_changes(
        snapshot in snapshot(),
        changes in prop::collection::vec(external(), 1..3),
    ) {
        let system = system(snapshot);
        if !ok(&enable(&system)) {
            return Ok(());
        }
        let changed = change_chain(&system, &changes);
        if !ok(&enable(&system)) {
            return Ok(());
        }
        assert_enabled(&system.world(), EP);
        prop_assert_eq!(
            deployer(&system).assess(EP, &OPEN).unwrap(),
            wavesprig_deploy::Assessment::Enabled
        );
        prop_assert!(ok(&deployer(&system).disable(EP)));
        let world = system.world();
        assert_preserved(&world, &changed)?;
        prop_assert!(components_consistent(&world));
    }

    #[test]
    fn external_changes_are_preserved(
        snapshot in snapshot(),
        changes in prop::collection::vec(external(), 1..3),
        fault in fault(),
        recovery_fault in fault(),
    ) {
        let system = system(snapshot);
        if !ok(&enable(&system)) {
            return Ok(());
        }
        let changed = change_chain(&system, &changes);

        if !run_with_fault(&system, fault, recovery_fault, |s| deployer(s).disable(EP)) {
            prop_assert!(ok(&deployer(&system).disable(EP)));
        }
        let world = system.world();
        assert_preserved(&world, &changed)?;
        prop_assert!(deployment(&world).endpoints.is_empty());
        prop_assert!(world.readers.is_empty());
        prop_assert!(components_consistent(&world));
    }
}
