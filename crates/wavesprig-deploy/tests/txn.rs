#![cfg(test)]

mod common;

use std::collections::BTreeSet;
use std::time::Duration;

use common::*;
use uuid::Uuid;
use wavesprig_core::EndpointId;
use wavesprig_deploy::memory::{Fault, MemorySystem};
use wavesprig_deploy::ports::{AudioService, EffectStore, PortError, ServiceControl};
use wavesprig_deploy::{
    APO_CLSID, Assessment, AudioProcess, ComponentRegistration, Conflict, DeployError, Deployer,
    DeploymentState, FxSnapshot, FxValue, LFX, Merge, Outcome, PropertyKey, Reason, Report,
    RetainReason, Retained, SFX_MODES, Status, chain_clsids, pid, proxy_clsid,
};

fn enable(system: &MemorySystem, endpoint: EndpointId) -> Report {
    deployer(system).enable(endpoint, READER, &OPEN, DLL)
}

fn uninstall(system: &MemorySystem) -> Report {
    deployer(system).uninstall(system)
}

fn succeeded(report: &Report) -> (Outcome, bool) {
    match &report.result {
        Status::Succeeded { outcome, changed } => (outcome.clone(), *changed),
        Status::Failed { error } => panic!("{error}: {report:?}"),
    }
}

fn failed(report: &Report) -> &DeployError {
    match &report.result {
        Status::Failed { error } => error,
        Status::Succeeded { .. } => panic!("{report:?}"),
    }
}

fn deployable() -> Vec<(EndpointId, FxSnapshot)> {
    samples()
        .into_iter()
        .filter(|(id, _)| *id != NO_STORE)
        .collect()
}

fn writes_of(setup: impl Fn() -> MemorySystem, op: impl Fn(&MemorySystem) -> Report) -> usize {
    let system = setup();
    system.inject(None);
    succeeded(&op(&system));
    system.writes()
}

const NEW_SFX: &str = "{44444444-0000-4000-8000-000000000004}";

fn drifted() -> MemorySystem {
    let system = system(samples());
    system.external(|w| _ = w.apos.insert(id(NEW_SFX), original("NewSFX")));
    succeeded(&enable(&system, SINGLE_SFX));
    system.external(|w| {
        let s = w.endpoints.get_mut(&SINGLE_SFX).unwrap();
        s.values.insert(fx(pid::SFX), sz(NEW_SFX));
    });
    system
}

fn all_components() -> BTreeSet<Uuid> {
    [
        SINGLE_SFX_APO,
        SFX_LIST_APO,
        SFX_AND_MFX_APO,
        LEGACY_LFX_APO,
    ]
    .map(|t| proxy_clsid(id(t)))
    .into_iter()
    .chain([APO_CLSID])
    .collect()
}

#[test]
fn enable_then_disable_restores_every_byte() {
    for (endpoint, snapshot) in deployable() {
        let system = system(samples());
        let before = observable_endpoints(&system.world());

        assert_eq!(
            succeeded(&enable(&system, endpoint)),
            (Outcome::Enabled, true)
        );
        assert_enabled(&system.world(), endpoint);
        let world = system.world();
        let components = world.components;
        assert_eq!(
            components.keys().copied().collect::<BTreeSet<_>>(),
            chain_clsids(&world.endpoints[&endpoint]).collect()
        );

        let report = deployer(&system).disable(endpoint);
        assert_eq!(
            succeeded(&report),
            (
                Outcome::Disabled {
                    merge: Merge::RestoreOriginal
                },
                true
            )
        );
        assert_eq!(observable_endpoints(&system.world()), before, "{endpoint}");
        assert_eq!(system.world().endpoints[&endpoint], snapshot);
        assert_eq!(system.world().components, components);
    }
}

#[test]
fn repeated_operations_are_idempotent() {
    let system = system(samples());
    succeeded(&enable(&system, SINGLE_SFX));
    let enabled = system.world();
    assert_eq!(
        succeeded(&enable(&system, SINGLE_SFX)),
        (Outcome::Enabled, false)
    );
    assert_eq!(system.world(), enabled);
    assert_eq!(entry_count(&system.world(), SINGLE_SFX), 2);

    succeeded(&deployer(&system).disable(SINGLE_SFX));
    let disabled = system.world();
    let (_, changed) = succeeded(&deployer(&system).disable(SINGLE_SFX));
    assert!(!changed);
    assert_eq!(system.world(), disabled);

    system.restart_audio(Duration::from_secs(60)).unwrap();
    let (_, changed) = succeeded(&uninstall(&system));
    assert!(changed);
    assert!(system.world().components.is_empty());
    let (_, changed) = succeeded(&uninstall(&system));
    assert!(!changed);
}

#[test]
fn batch_assessment_includes_missing_devices_and_finds_proxies_on_inactive_ones() {
    let system = system(samples());
    succeeded(&enable(&system, SINGLE_SFX));
    system.external(|w| w.state = None);
    succeeded(&enable(&system, SFX_LIST));
    system.external(|w| {
        w.endpoints.remove(&SFX_LIST);
    });

    let deployer = deployer(&system);
    let state = deployer.state().unwrap();
    let active = BTreeSet::from([EMPTY_STORE, NO_STORE]);
    let (assessments, components) = deployer.assess_all(&state, &active, &OPEN).unwrap();
    let expected =
        [EMPTY_STORE, NO_STORE, SFX_LIST].map(|id| (id, deployer.assess(id, &OPEN).unwrap()));
    assert_eq!(assessments, expected.into());
    assert_eq!(
        components,
        system.world().components.into_values().collect::<Vec<_>>()
    );
    let scan = deployer.inspect(&state, active, &OPEN);
    assert!(scan.errors.is_empty());
    assert_eq!(scan.registrations, components);
    assert_eq!(
        scan.protection_blocks,
        deployer.protection_blocks().unwrap()
    );
}

#[test]
fn missing_and_unsupported_endpoints_are_refused() {
    let unregistered = "{77777777-0000-4000-8000-000000000007}";
    let mut endpoints = samples();
    let mut orphan = single_sfx();
    orphan.values.insert(fx(pid::PRE_MIX), sz(unregistered));
    orphan.values.insert(fx(pid::SFX), sz(unregistered));
    let orphan_id = EndpointId::from_u128(0x0bad_0000_0000_4000_8000_0000_0000_0007);
    endpoints.push((orphan_id, orphan));
    let system = system(endpoints);
    let before = system.world();
    let report = enable(&system, NO_STORE);
    assert!(matches!(failed(&report), DeployError::Refused { .. }));
    let report = enable(&system, orphan_id);
    assert_eq!(
        failed(&report),
        &DeployError::Refused {
            reasons: vec![Reason::HostedEffectMissing {
                clsid: id(unregistered)
            }]
        }
    );
    assert_eq!(system.world(), before);
}

fn assert_rollback(setup: impl Fn() -> MemorySystem, op: impl Fn(&MemorySystem) -> Report) {
    let total = writes_of(&setup, &op);
    assert_ne!(total, 0);
    for at in 0..total {
        let system = setup();
        let before = observable(&system.world());
        system.inject(Some(Fault::FailWrite(at)));
        let report = op(&system);
        failed(&report);
        assert_eq!(
            observable(&system.world()),
            before,
            "{report:?} 第 {at} 次写入"
        );
    }
}

#[test]
fn transient_failure_at_any_write_rolls_back() {
    for (endpoint, _) in deployable() {
        assert_rollback(|| system(samples()), |s| enable(s, endpoint));
        assert_rollback(
            || {
                let system = system(samples());
                succeeded(&enable(&system, endpoint));
                system
            },
            |s| deployer(s).disable(endpoint),
        );
    }
    assert_rollback(drifted, |s| enable(s, SINGLE_SFX));
    assert_rollback(
        || {
            let system = system(samples());
            for (endpoint, _) in deployable() {
                succeeded(&enable(&system, endpoint));
            }
            system.restart_audio(Duration::from_secs(60)).unwrap();
            system
        },
        uninstall,
    );
}

#[test]
fn crash_at_any_write_recovers_even_if_recovery_crashes() {
    for (endpoint, _) in deployable() {
        let setup = || system(samples());
        let total = writes_of(setup, |s| enable(s, endpoint));
        for at in 0..total {
            let crashed = || {
                let system = setup();
                system.inject(Some(Fault::CrashAfter(at)));
                failed(&enable(&system, endpoint));
                system.restart();
                system
            };
            let before = observable(&setup().world());

            let system = crashed();
            let report = deployer(&system).recover();
            assert_eq!(succeeded(&report).0, Outcome::Recovered);
            assert_eq!(
                observable(&system.world()),
                before,
                "{endpoint} 中断于 {at}"
            );
            let recovery_writes = system.writes();

            for again in 0..recovery_writes {
                let system = crashed();
                system.inject(Some(Fault::CrashAfter(again)));
                failed(&deployer(&system).recover());
                system.restart();
                succeeded(&deployer(&system).recover());
                assert_eq!(
                    observable(&system.world()),
                    before,
                    "{endpoint} 中断于 {at}，恢复中断于 {again}"
                );
            }

            // 下一次操作会先自动恢复；第 0 次写入即日志本身，中断时尚无日志。
            let system = crashed();
            let report = enable(&system, endpoint);
            assert_eq!(report.recovered.is_some(), at > 0);
            succeeded(&report);
            assert_enabled(&system.world(), endpoint);
        }
    }

    let total = writes_of(drifted, |s| enable(s, SINGLE_SFX));
    for at in 0..total {
        let system = drifted();
        let before = observable(&system.world());
        system.inject(Some(Fault::CrashAfter(at)));
        failed(&enable(&system, SINGLE_SFX));
        system.restart();
        succeeded(&deployer(&system).recover());
        assert_eq!(observable(&system.world()), before, "修复中断于 {at}");
        succeeded(&enable(&system, SINGLE_SFX));
        assert_enabled(&system.world(), SINGLE_SFX);
    }
}

#[test]
fn external_changes_survive_disable() {
    let other = "{33333333-0000-4000-8000-000000000003}";
    let vendor = key("{EEEE1005-0000-4000-8000-000000001005},9");
    let system = system(samples());
    succeeded(&enable(&system, SFX_LIST));
    system.external(|w| {
        let s = w.endpoints.get_mut(&SFX_LIST).unwrap();
        let Some(FxValue::MultiString(list)) = s.values.get_mut(&fx(pid::COMPOSITE_SFX)) else {
            panic!()
        };
        list.insert(1, other.into());
        s.values.insert(vendor, FxValue::DWord(0x64));
    });
    assert!(matches!(
        deployer(&system).assess(SFX_LIST, &OPEN).unwrap(),
        Assessment::Drifted {
            recorded: true,
            entry_present: true,
            ..
        }
    ));
    let report = deployer(&system).disable(SFX_LIST);
    assert_eq!(
        succeeded(&report).0,
        Outcome::Disabled {
            merge: Merge::RevertEntries
        }
    );
    let after = &system.world().endpoints[&SFX_LIST];
    assert_eq!(
        after.get(&fx(pid::COMPOSITE_SFX)),
        Some(&multi(&[SFX_LIST_APO, other]))
    );
    assert_eq!(after.get(&vendor), Some(&FxValue::DWord(0x64)));
    assert_eq!(after.get(&LFX), None);
    assert!(system.world().readers.is_empty());
}

#[test]
fn driver_overwrite_is_reported_and_repaired() {
    for (keys, entry_present) in [(&[fx(pid::SFX)][..], true), (&[fx(pid::SFX), LFX], false)] {
        let system = system(samples());
        system.external(|w| _ = w.apos.insert(id(NEW_SFX), original("NewSFX")));
        succeeded(&enable(&system, SINGLE_SFX));
        system.external(|w| {
            let s = w.endpoints.get_mut(&SINGLE_SFX).unwrap();
            for key in keys {
                s.values.insert(*key, sz(NEW_SFX));
            }
        });
        let driver = system.world().endpoints[&SINGLE_SFX].clone();
        let Assessment::Drifted {
            recorded: true,
            entry_present: present,
            diffs,
        } = deployer(&system).assess(SINGLE_SFX, &OPEN).unwrap()
        else {
            panic!()
        };
        assert_eq!((present, diffs.len()), (entry_present, keys.len()));

        assert_eq!(
            succeeded(&enable(&system, SINGLE_SFX)),
            (Outcome::Enabled, true)
        );
        assert_enabled(&system.world(), SINGLE_SFX);
        assert_eq!(
            deployer(&system).assess(SINGLE_SFX, &OPEN).unwrap(),
            Assessment::Enabled
        );
        let after = &system.world().endpoints[&SINGLE_SFX];
        assert_eq!(after.get(&fx(pid::SFX)), Some(&sz(&proxy_of(NEW_SFX))));

        succeeded(&deployer(&system).disable(SINGLE_SFX));
        let mut expected = driver;
        expected.values.insert(
            LFX,
            sz(if entry_present {
                SINGLE_SFX_APO
            } else {
                NEW_SFX
            }),
        );
        assert_eq!(system.world().endpoints[&SINGLE_SFX], expected);
    }
}

#[test]
fn orphan_entries_are_adopted_or_removed_without_duplicates() {
    for endpoint in [SFX_LIST, SINGLE_SFX, EMPTY_STORE, MFX_ONLY, LEGACY] {
        let system = system(samples());
        let original = system.world().endpoints[&endpoint].clone();
        succeeded(&enable(&system, endpoint));
        let enabled = system.world();
        system.external(|w| {
            w.state = None;
            w.readers.clear();
        });
        assert_eq!(
            succeeded(&enable(&system, endpoint)),
            (Outcome::Enabled, true),
            "补登记读者与状态"
        );
        assert_eq!(
            entry_count(&system.world(), endpoint),
            entry_count(&enabled, endpoint)
        );
        assert_enabled(&system.world(), endpoint);
        assert_eq!(system.world().components, enabled.components);

        system.external(|w| w.state = None);
        succeeded(&deployer(&system).disable(endpoint));
        let mut expected = original;
        if endpoint == MFX_ONLY {
            // 补的 DEFAULT 处理模式没有记录可依，保留。
            expected.values.insert(SFX_MODES, multi(&[DEFAULT_MODE]));
        }
        assert_eq!(system.world().endpoints[&endpoint], expected);
        let state = deployment(&system.world());
        assert_eq!(
            deployer(&system).registrations(&state).unwrap(),
            enabled.components
        );
        system.restart_audio(Duration::from_secs(60)).unwrap();
        succeeded(&uninstall(&system));
        assert!(system.world().components.is_empty());
    }
}

#[test]
fn endpoints_share_one_proxy() {
    let twin = EndpointId::from_u128(0x0a00_0000_0000_4000_8000_0000_0000_0002);
    let system = system([(SINGLE_SFX, single_sfx()), (twin, single_sfx())]);
    let before = observable(&system.world());
    succeeded(&enable(&system, SINGLE_SFX));
    let (_, changed) = succeeded(&enable(&system, twin));
    assert!(changed);
    let world = system.world();
    assert_enabled(&world, SINGLE_SFX);
    assert_enabled(&world, twin);
    let proxy = proxy_clsid(id(SINGLE_SFX_APO));
    assert_eq!(
        world.components.keys().copied().collect::<Vec<_>>(),
        [proxy]
    );

    succeeded(&deployer(&system).disable(SINGLE_SFX));
    let world = system.world();
    assert_eq!(world.endpoints[&SINGLE_SFX], single_sfx());
    assert_enabled(&world, twin);
    assert!(world.components.contains_key(&proxy));

    system.restart_audio(Duration::from_secs(60)).unwrap();
    let report = uninstall(&system);
    let (
        Outcome::Uninstalled {
            endpoints,
            retained: Some(_),
        },
        true,
    ) = succeeded(&report)
    else {
        panic!("{report:?}")
    };
    assert_eq!(endpoints, [twin]);
    system.restart_audio(Duration::from_secs(60)).unwrap();
    succeeded(&uninstall(&system));
    assert_eq!(observable(&system.world()), before);
}

#[test]
fn disable_keeps_registration_until_uninstall() {
    let system = system(samples());
    succeeded(&enable(&system, SINGLE_SFX));
    succeeded(&enable(&system, SFX_LIST));
    let components = system.world().components;
    assert_eq!(components.len(), 3);
    succeeded(&deployer(&system).disable(SINGLE_SFX));
    succeeded(&deployer(&system).disable(SFX_LIST));
    let world = system.world();
    assert!(world.readers.is_empty());
    assert!(deployment(&world).endpoints.is_empty());
    assert_eq!(world.components, components);
    assert_eq!(deployment(&world).components, components);
    assert_eq!(
        deployment(&world).audio_process_at_removal,
        audio_process(&system)
    );

    let (outcome, changed) = succeeded(&uninstall(&system));
    assert!(!changed);
    assert_eq!(outcome, not_restarted());
    assert_eq!(system.world(), world);

    system.restart_audio(Duration::from_secs(60)).unwrap();
    let (outcome, changed) = succeeded(&uninstall(&system));
    assert!(changed);
    assert_eq!(
        outcome,
        Outcome::Uninstalled {
            endpoints: Vec::new(),
            retained: None
        }
    );
    assert!(system.world().components.is_empty());
    assert_eq!(system.world().state, None);
}

#[test]
fn uninstall_waits_for_unload_and_audio_restart() {
    let system = system(samples());
    let initial = system.world();
    let before = observable(&initial);
    for (endpoint, _) in deployable() {
        succeeded(&enable(&system, endpoint));
    }
    system.set_module(DLL, Ok(true));
    let original = system.process_id().unwrap();

    let retained = |reasons: Vec<RetainReason>| Outcome::Uninstalled {
        endpoints: Vec::new(),
        retained: Some(Retained {
            server_paths: vec![DLL.into()],
            reasons,
        }),
    };
    let report = uninstall(&system);
    let (
        Outcome::Uninstalled {
            endpoints,
            retained: Some(kept),
        },
        true,
    ) = succeeded(&report)
    else {
        panic!("{report:?}")
    };
    assert_eq!(endpoints.len(), deployable().len());
    assert_eq!(
        kept.reasons,
        [RetainReason::Loaded, RetainReason::NotRestarted]
    );
    let world = system.world();
    assert_eq!(
        deployment(&world).audio_process_at_removal,
        audio_process(&system)
    );
    assert_eq!(observable_endpoints(&world), observable_endpoints(&initial));
    assert_eq!(
        world.components.keys().copied().collect::<BTreeSet<_>>(),
        all_components()
    );
    assert_eq!(deployment(&world).components, world.components);

    assert_eq!(
        succeeded(&uninstall(&system)),
        (
            retained(vec![RetainReason::Loaded, RetainReason::NotRestarted]),
            false
        )
    );
    let error = PortError::other("拒绝访问");
    system.set_module(DLL, Err(error.clone()));
    system.set_audio_service(Err(error.clone()));
    assert_eq!(
        succeeded(&uninstall(&system)),
        (
            retained(vec![
                RetainReason::LoadUnknown {
                    error: error.clone()
                },
                RetainReason::RestartUnknown { error }
            ]),
            false
        )
    );
    assert_eq!(system.world(), world);

    system.set_module(DLL, Ok(false));
    system.set_audio_service(Ok(original));
    assert_eq!(
        succeeded(&uninstall(&system)),
        (retained(vec![RetainReason::NotRestarted]), false)
    );

    system.restart_audio(Duration::from_secs(60)).unwrap();
    let (outcome, changed) = succeeded(&uninstall(&system));
    assert!(changed);
    assert_eq!(
        outcome,
        Outcome::Uninstalled {
            endpoints: Vec::new(),
            retained: None
        }
    );
    assert!(system.world().components.is_empty());
    assert_eq!(observable(&system.world()), before);
}

#[test]
fn uninstall_without_removed_references_needs_no_restart() {
    let system = system(samples());
    system.external(|w| {
        w.components
            .insert(APO_CLSID, ComponentRegistration::wavesprig(DLL));
    });
    let (outcome, changed) = succeeded(&uninstall(&system));
    assert!(changed);
    assert_eq!(
        outcome,
        Outcome::Uninstalled {
            endpoints: Vec::new(),
            retained: None
        }
    );
    assert!(system.world().components.is_empty());
}

#[test]
fn uninstall_finds_unrecorded_proxies() {
    let system = system(samples());
    succeeded(&enable(&system, SINGLE_SFX));
    system.external(|w| w.state = None);
    let report = uninstall(&system);
    assert_eq!(
        succeeded(&report),
        (
            Outcome::Uninstalled {
                endpoints: vec![SINGLE_SFX],
                retained: Some(Retained {
                    server_paths: vec![DLL.into()],
                    reasons: vec![RetainReason::NotRestarted],
                }),
            },
            true
        )
    );
    assert_eq!(system.world().endpoints[&SINGLE_SFX], single_sfx());
    system.restart_audio(Duration::from_secs(60)).unwrap();
    succeeded(&uninstall(&system));
    assert!(system.world().components.is_empty());
}

#[test]
fn uninstall_while_audio_service_stopped_completes_at_once() {
    let system = system(samples());
    succeeded(&enable(&system, SFX_LIST));
    system.set_audio_service(Ok(None));
    let report = uninstall(&system);
    assert!(matches!(
        succeeded(&report),
        (Outcome::Uninstalled { retained: None, .. }, true)
    ));
    assert!(system.world().components.is_empty());
    assert_eq!(system.world().state, None);
}

#[test]
fn removal_without_audio_process_needs_no_restart() {
    let system = system(samples());
    succeeded(&enable(&system, SFX_LIST));
    system.set_audio_service(Ok(None));
    succeeded(&deployer(&system).disable(SFX_LIST));
    assert_eq!(deployment(&system.world()).audio_process_at_removal, None);
    system.set_audio_service(Ok(Some(1000)));
    assert!(matches!(
        succeeded(&uninstall(&system)),
        (Outcome::Uninstalled { retained: None, .. }, true)
    ));
}

#[test]
fn reused_audio_pid_keeps_registration() {
    let system = system(samples());
    succeeded(&enable(&system, SFX_LIST));
    succeeded(&deployer(&system).disable(SFX_LIST));
    let removal = system.process_id().unwrap();
    system.restart_audio(Duration::from_secs(60)).unwrap();
    system.set_audio_service(Ok(removal));
    assert_eq!(succeeded(&uninstall(&system)), (not_restarted(), false));
}

#[test]
fn unknown_removal_process_heals_after_restart() {
    let system = system(samples());
    succeeded(&enable(&system, SFX_LIST));
    let current = system.process_id().unwrap();
    system.set_audio_service(Err(PortError::other("拒绝访问")));
    succeeded(&deployer(&system).disable(SFX_LIST));
    assert_eq!(
        deployment(&system.world()).audio_process_at_removal,
        Some(AudioProcess::Unknown)
    );

    system.set_audio_service(Ok(current));
    assert_eq!(succeeded(&uninstall(&system)), (not_restarted(), false));
    assert_eq!(
        deployment(&system.world()).audio_process_at_removal,
        current.map(AudioProcess::Pid)
    );
    assert_eq!(succeeded(&uninstall(&system)), (not_restarted(), false));

    system.restart_audio(Duration::from_secs(60)).unwrap();
    assert!(matches!(
        succeeded(&uninstall(&system)),
        (Outcome::Uninstalled { retained: None, .. }, true)
    ));
    assert_eq!(deployment(&system.world()), DeploymentState::default());
}

fn not_restarted() -> Outcome {
    Outcome::Uninstalled {
        endpoints: Vec::new(),
        retained: Some(Retained {
            server_paths: vec![DLL.into()],
            reasons: vec![RetainReason::NotRestarted],
        }),
    }
}

fn audio_process(system: &MemorySystem) -> Option<AudioProcess> {
    system.process_id().unwrap().map(AudioProcess::Pid)
}

#[test]
fn rolled_back_enable_counts_as_removal() {
    let total = writes_of(|| system(samples()), |s| enable(s, SINGLE_SFX));
    let system = system(samples());
    system.inject(Some(Fault::CrashAfter(total - 1)));
    failed(&enable(&system, SINGLE_SFX));
    system.restart();
    assert_eq!(deployment(&system.world()).audio_process_at_removal, None);
    let report = deployer(&system).recover();
    assert!(report.recovered.is_some(), "{report:?}");
    assert_eq!(
        deployment(&system.world()).audio_process_at_removal,
        audio_process(&system)
    );

    let system = self::system(samples());
    system.inject(Some(Fault::FailWrite(total - 1)));
    failed(&enable(&system, SINGLE_SFX));
    let state = deployment(&system.world());
    assert!(state.journal.is_none());
    assert_eq!(state.audio_process_at_removal, audio_process(&system));
}

#[test]
fn removed_effect_store_does_not_block_disable_or_uninstall() {
    let original = FxSnapshot {
        store_present: true,
        sysfx_disabled: false,
        values: [
            (fx(pid::COMPOSITE_SFX), multi(&[])),
            (SFX_MODES, multi(&[DEFAULT_MODE])),
        ]
        .into(),
    };
    for operation in [
        (|s: &MemorySystem| deployer(s).disable(EMPTY_STORE)) as fn(&MemorySystem) -> Report,
        uninstall,
    ] {
        let system = system([(EMPTY_STORE, original.clone())]);
        succeeded(&enable(&system, EMPTY_STORE));
        system.external(|w| _ = w.endpoints.insert(EMPTY_STORE, FxSnapshot::default()));
        let (_, changed) = succeeded(&operation(&system));
        assert!(changed, "撤销读者登记");
        let world = system.world();
        assert!(world.readers.is_empty());
        assert!(deployment(&world).endpoints.is_empty());
    }
}

#[test]
fn disable_works_after_hosted_registration_disappears() {
    let system = system(samples());
    succeeded(&enable(&system, SINGLE_SFX));
    system.external(|w| _ = w.apos.remove(&id(SINGLE_SFX_APO)));
    // 修复（重新启用）沿用现有代理注册的属性。
    assert!(!succeeded(&enable(&system, SINGLE_SFX)).1);
    succeeded(&deployer(&system).disable(SINGLE_SFX));
    assert_eq!(system.world().endpoints[&SINGLE_SFX], single_sfx());
    assert_eq!(
        failed(&enable(&system, SINGLE_SFX)),
        &DeployError::Refused {
            reasons: vec![Reason::HostedEffectMissing {
                clsid: id(SINGLE_SFX_APO)
            }]
        }
    );
}

#[test]
fn new_dll_registration_replaces_old_one_on_reenable() {
    let system = system(samples());
    succeeded(&enable(&system, SINGLE_SFX));
    let newer = r"C:\Program Files\WaveSprig\apo\ffff\wavesprig_apo.dll";
    let report = deployer(&system).enable(SINGLE_SFX, READER, &OPEN, newer);
    assert!(succeeded(&report).1);
    let proxy = proxy_clsid(id(SINGLE_SFX_APO));
    assert_eq!(system.world().components[&proxy].server_path, newer);
    assert_eq!(entry_count(&system.world(), SINGLE_SFX), 2);
}

#[test]
fn uninstall_restores_all_endpoints() {
    let system = system(samples());
    let before_world = system.world();
    let before = observable(&before_world);
    for (endpoint, _) in deployable() {
        succeeded(&enable(&system, endpoint));
    }
    let report = uninstall(&system);
    let (
        Outcome::Uninstalled {
            endpoints,
            retained: Some(_),
        },
        true,
    ) = succeeded(&report)
    else {
        panic!("{report:?}")
    };
    assert_eq!(endpoints.len(), deployable().len());
    assert_eq!(
        observable_endpoints(&system.world()),
        observable_endpoints(&before_world)
    );
    system.restart_audio(Duration::from_secs(60)).unwrap();
    let report = uninstall(&system);
    assert!(matches!(
        succeeded(&report),
        (Outcome::Uninstalled { retained: None, .. }, true)
    ));
    assert_eq!(observable(&system.world()), before);
    assert_eq!(system.world().state, None);
}

/// 首次读取效果值时插入外部改动，模拟规划与执行之间的竞争。
struct Racing<'a> {
    inner: &'a MemorySystem,
    change: std::cell::Cell<Option<FxValue>>,
}

impl EffectStore for Racing<'_> {
    fn endpoints(&self) -> Result<Vec<EndpointId>, PortError> {
        self.inner.endpoints()
    }

    fn snapshot(&self, endpoint: EndpointId) -> Result<FxSnapshot, PortError> {
        self.inner.snapshot(endpoint)
    }

    fn read(&self, endpoint: EndpointId, key: &PropertyKey) -> Result<Option<FxValue>, PortError> {
        if let Some(value) = self.change.take() {
            self.inner.external(|w| {
                w.endpoints
                    .get_mut(&endpoint)
                    .unwrap()
                    .values
                    .insert(fx(pid::SFX), value);
            });
        }
        self.inner.read(endpoint, key)
    }

    fn write(
        &self,
        endpoint: EndpointId,
        key: &PropertyKey,
        value: Option<&FxValue>,
    ) -> Result<(), PortError> {
        self.inner.write(endpoint, key, value)
    }
}

#[test]
fn concurrent_external_change_aborts_and_is_kept() {
    let racer = sz("{55555555-0000-4000-8000-000000000005}");
    // 单个 SFX 的端点先写 PID 1 再写 PID 5：在比较 PID 1 时改动 PID 5，已写的 PID 1 随之回滚。
    let system = system(samples());
    let racing = Racing {
        inner: &system,
        change: Some(racer.clone()).into(),
    };
    let report =
        Deployer::new(&racing, &system, &system, &system).enable(SINGLE_SFX, READER, &OPEN, DLL);
    let DeployError::Conflict { conflict, rollback } = failed(&report) else {
        panic!("{report:?}")
    };
    assert!(rollback.complete());
    assert!(matches!(
        **conflict,
        Conflict::Effect { key, ref actual, .. } if key == fx(pid::SFX) && actual.as_ref() == Some(&racer)
    ));
    let world = system.world();
    let mut expected = single_sfx();
    expected.values.insert(fx(pid::SFX), racer);
    assert_eq!(world.endpoints[&SINGLE_SFX], expected);
    assert!(world.components.is_empty() && world.readers.is_empty());
    assert!(deployment(&world).journal.is_none());
}

#[test]
fn recovery_keeps_values_changed_after_the_crash() {
    let total = writes_of(|| system(samples()), |s| enable(s, SFX_LIST));
    let system = system(samples());
    // 在提交前中断，此时链已写入。
    system.inject(Some(Fault::CrashAfter(total - 1)));
    failed(&enable(&system, SFX_LIST));
    system.restart();
    let foreign = multi(&["{66666666-0000-4000-8000-000000000006}"]);
    system.external(|w| {
        w.endpoints
            .get_mut(&SFX_LIST)
            .unwrap()
            .values
            .insert(fx(pid::COMPOSITE_SFX), foreign.clone());
    });
    let report = deployer(&system).recover();
    let conflicts = &report.recovered.as_ref().unwrap().conflicts;
    assert_eq!(conflicts.len(), 1);
    let world = system.world();
    assert_eq!(
        world.endpoints[&SFX_LIST].get(&fx(pid::COMPOSITE_SFX)),
        Some(&foreign)
    );
    assert!(world.components.is_empty() && world.readers.is_empty());
    assert!(deployment(&world).journal.is_none());
}

#[test]
fn update_rediscovers_unrecorded_proxies() {
    let system = system(samples());
    succeeded(&enable(&system, SINGLE_SFX));
    system.external(|w| w.state = None);
    let newer = r"C:\WaveSprig\new\wavesprig_apo.dll";
    assert_eq!(
        succeeded(&deployer(&system).update(&OPEN, newer)),
        (Outcome::Updated { registered: true }, true)
    );
    let world = system.world();
    assert_eq!(
        world.components[&proxy_clsid(id(SINGLE_SFX_APO))].server_path,
        newer
    );
    assert_eq!(deployment(&world).components, world.components);
}

#[test]
fn update_restores_a_lost_hosting_relationship() {
    let system = system(samples());
    succeeded(&enable(&system, SINGLE_SFX));
    // 原效果已注销时，属性取自部署记录。
    for registered in [true, false] {
        if !registered {
            system.external(|w| _ = w.apos.remove(&id(SINGLE_SFX_APO)));
        }
        let enabled = system.world();
        let proxy = proxy_clsid(id(SINGLE_SFX_APO));
        system.external(|w| w.components.get_mut(&proxy).unwrap().hosts = None);
        assert_eq!(
            succeeded(&deployer(&system).update(&OPEN, DLL)),
            (Outcome::Updated { registered: true }, true)
        );
        assert_eq!(system.world(), enabled);
    }
}

#[test]
fn update_repoints_every_registration_without_touching_chains() {
    let system = system(samples());
    let newer = r"C:\Program Files\WaveSprig\apo\ffff\wavesprig_apo.dll";
    let report = deployer(&system).update(&OPEN, newer);
    assert_eq!(
        succeeded(&report),
        (Outcome::Updated { registered: false }, false)
    );
    assert!(system.world().components.is_empty());

    for (endpoint, _) in deployable() {
        succeeded(&enable(&system, endpoint));
    }
    system.external(|w| {
        let properties = w
            .apos
            .get_mut(&id(SFX_LIST_APO))
            .unwrap()
            .properties
            .as_mut()
            .unwrap();
        properties.minor_version = 7;
    });
    let enabled = system.world();
    let report = deployer(&system).update(&OPEN, newer);
    assert_eq!(
        succeeded(&report),
        (Outcome::Updated { registered: true }, true)
    );
    let world = system.world();
    assert_eq!(world.endpoints, enabled.endpoints);
    assert_eq!(world.readers, enabled.readers);
    assert_eq!(
        world.components.keys().copied().collect::<BTreeSet<_>>(),
        all_components()
    );
    for registration in world.components.values() {
        assert_eq!(registration.server_path, newer);
    }
    assert_eq!(
        world.components[&proxy_clsid(id(SFX_LIST_APO))]
            .properties
            .minor_version,
        7
    );
    assert_eq!(deployment(&world).components, world.components);
    assert_eq!(deployment(&world).audio_process_at_removal, None);

    let report = deployer(&system).update(&OPEN, newer);
    assert_eq!(
        succeeded(&report),
        (Outcome::Updated { registered: true }, false)
    );

    let protected = wavesprig_deploy::Environment {
        audio_process_protected: true,
        signature: wavesprig_deploy::SignatureStatus::Unsigned,
    };
    assert!(matches!(
        failed(&deployer(&system).update(&protected, DLL)),
        DeployError::Refused { .. }
    ));
    let updated = system.world();
    let total = writes_of(
        || MemorySystem::new(updated.clone()),
        |s| deployer(s).update(&OPEN, DLL),
    );
    for at in 0..total {
        let system = MemorySystem::new(updated.clone());
        system.inject(Some(Fault::CrashAfter(at)));
        failed(&deployer(&system).update(&OPEN, DLL));
        system.restart();
        assert_eq!(
            succeeded(&deployer(&system).recover()).0,
            Outcome::Recovered
        );
        assert_eq!(system.world().components, updated.components, "中断于 {at}");
    }
}
