#![cfg(test)]

mod common;

use std::collections::BTreeSet;

use common::*;
use uuid::Uuid;
use wavesprig_core::EndpointId;
use wavesprig_deploy::memory::{Fault, MemorySystem};
use wavesprig_deploy::ports::{AudioService, EffectStore, PortError};
use wavesprig_deploy::{
    APO_CLSID, Assessment, AudioProcess, ComponentRegistration, Conflict, DeployError, Deployer,
    DeploymentState, FxSnapshot, FxValue, LFX, Merge, Outcome, PropertyKey, ProtectionBlock,
    Reason, Report, RetainReason, Retained, SFX_MODES, Status, chain_clsids, pid, proxy_clsid,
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

    system.restart_audio();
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
    let probe = setup();
    probe.inject(None);
    succeeded(&op(&probe));
    let total = probe.writes();
    let mut after_attempt = probe.world();
    let registered = after_attempt.components.clone();
    assert_ne!(total, 0);
    // 倒序复用相邻中断快照：第 at 次写入即使失败，也可能暴露它原本会写入的引用。
    // 只注册而尚未尝试引用的组件不应留下；期望来自正向快照，不读取回滚日志或结果。
    for at in (0..total).rev() {
        let system = setup();
        let before = system.world();
        let mut expected = before.components.clone();
        for clsid in after_attempt.endpoints.values().flat_map(chain_clsids) {
            if let Some(registration) = registered.get(&clsid) {
                expected
                    .entry(clsid)
                    .or_insert_with(|| registration.clone());
            }
        }
        system.inject(Some(Fault::FailWrite(at)));
        let report = op(&system);
        failed(&report);
        let world = system.world();
        assert_rolled_back(&before, &world);
        assert_eq!(world.components, expected, "失败于写入 {at}");

        let probe = setup();
        probe.inject(Some(Fault::CrashAfter(at)));
        failed(&op(&probe));
        after_attempt = probe.world();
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
            system.restart_audio();
            system
        },
        uninstall,
    );
}

#[test]
fn crash_at_any_write_recovers_even_if_recovery_crashes() {
    for (endpoint, _) in deployable() {
        let setup = || system(samples());
        let probe = setup();
        succeeded(&enable(&probe, endpoint));
        assert_enabled(&probe.world(), endpoint);
        let total = probe.writes();
        let published = probe.world().components;
        for at in 0..total {
            let crashed = || {
                let system = setup();
                system.inject(Some(Fault::CrashAfter(at)));
                failed(&enable(&system, endpoint));
                system.restart();
                system
            };
            let before = setup().world();

            let system = crashed();
            let interrupted = system.world();
            for clsid in chain_clsids(&interrupted.endpoints[&endpoint]) {
                if let Some(registration) = published.get(&clsid) {
                    assert_eq!(interrupted.components.get(&clsid), Some(registration));
                    assert_eq!(
                        interrupted.readers.get(&endpoint).map(String::as_str),
                        Some(READER)
                    );
                }
            }
            // 日志没有步骤进度：除日志尚未落盘外，恢复须保守保留所有可能暴露的组件。
            let expected = if at == 0 {
                &before.components
            } else {
                &published
            };
            let report = deployer(&system).recover();
            assert_eq!(succeeded(&report).0, Outcome::Recovered);
            assert_rolled_back(&before, &system.world());
            assert_eq!(&system.world().components, expected, "中断于写入 {at}");
            let recovery_writes = system.writes();

            for again in 0..recovery_writes {
                let system = crashed();
                system.inject(Some(Fault::CrashAfter(again)));
                failed(&deployer(&system).recover());
                system.restart();
                succeeded(&deployer(&system).recover());
                assert_rolled_back(&before, &system.world());
                assert_eq!(
                    &system.world().components,
                    expected,
                    "中断于写入 {at}，恢复中断于 {again}"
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

    let probe = drifted();
    probe.inject(None);
    succeeded(&enable(&probe, SINGLE_SFX));
    let total = probe.writes();
    let published = probe.world().components;
    for at in 0..total {
        let system = drifted();
        let before = system.world();
        system.inject(Some(Fault::CrashAfter(at)));
        failed(&enable(&system, SINGLE_SFX));
        system.restart();
        succeeded(&deployer(&system).recover());
        assert_rolled_back(&before, &system.world());
        let expected = if at == 0 {
            &before.components
        } else {
            &published
        };
        assert_eq!(&system.world().components, expected, "中断于写入 {at}");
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
        system.restart_audio();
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

    system.restart_audio();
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
    system.restart_audio();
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
    assert_uninstall_waits_for_restart(&system);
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
    assert_uninstall_waits_for_restart(&system);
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
    system.restart_audio();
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
    system.restart_audio();
    system.set_audio_service(Ok(removal));
    assert_eq!(succeeded(&uninstall(&system)), (not_restarted(), false));
}

#[test]
fn unknown_removal_process_heals_after_restart() {
    for externally_removed in [false, true] {
        let system = system(samples());
        succeeded(&enable(&system, SFX_LIST));
        if externally_removed {
            system.external(|w| {
                w.endpoints.insert(SFX_LIST, sfx_list());
                w.readers.clear();
            });
        }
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

        system.restart_audio();
        assert!(matches!(
            succeeded(&uninstall(&system)),
            (Outcome::Uninstalled { retained: None, .. }, true)
        ));
        assert_eq!(deployment(&system.world()), DeploymentState::default());
    }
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

fn assert_uninstall_waits_for_restart(system: &MemorySystem) {
    let before = system.world();
    let writes = system.writes();
    assert_eq!(
        deployment(&before).audio_process_at_removal,
        audio_process(system)
    );
    assert_eq!(succeeded(&uninstall(system)), (not_restarted(), false));
    assert_eq!(
        deployer(system).protection_blocks().unwrap(),
        [ProtectionBlock::NotRestarted]
    );
    assert_eq!(system.world(), before);
    assert_eq!(system.writes(), writes, "等待重启期间不得写入");

    system.restart_audio();
    assert_eq!(
        succeeded(&uninstall(system)),
        (
            Outcome::Uninstalled {
                endpoints: Vec::new(),
                retained: None
            },
            true
        )
    );
    let world = system.world();
    assert!(world.components.is_empty());
    assert_eq!(world.state, None);
}

#[test]
fn rolling_back_a_republished_reference_renews_the_removal_barrier() {
    let setup = || {
        let system = system(samples());
        succeeded(&enable(&system, SFX_LIST));
        succeeded(&deployer(&system).disable(SFX_LIST));
        system.restart_audio();
        system
    };
    let total = writes_of(setup, |s| enable(s, SFX_LIST));
    let system = setup();
    let before = system.world();
    system.inject(Some(Fault::FailWrite(total - 1)));
    failed(&enable(&system, SFX_LIST));
    let world = system.world();
    assert_eq!(observable(&world), observable(&before));
    assert_ne!(
        deployment(&before).audio_process_at_removal,
        audio_process(&system)
    );
    assert_eq!(
        deployment(&world).audio_process_at_removal,
        audio_process(&system)
    );
}

#[test]
fn rolled_back_enable_counts_as_removal() {
    let probe = system(samples());
    let before = probe.world();
    succeeded(&enable(&probe, SFX_LIST));
    let total = probe.writes();
    let published = probe.world().components;
    let crashed = || {
        let system = MemorySystem::new(before.clone());
        system.inject(Some(Fault::CrashAfter(total - 1)));
        failed(&enable(&system, SFX_LIST));
        system.restart();
        system
    };
    let recovery_writes = writes_of(crashed, |s| deployer(s).recover());
    let faults = [
        (Fault::FailWrite(total - 1), None),
        (Fault::CrashAfter(total - 1), None),
    ]
    .into_iter()
    .chain(
        (0..recovery_writes)
            .flat_map(|at| [Fault::FailWrite(at), Fault::CrashAfter(at)])
            .map(|fault| (Fault::CrashAfter(total - 1), Some(fault))),
    );
    for (fault, recovery_fault) in faults {
        let system = MemorySystem::new(before.clone());
        system.inject(Some(fault));
        failed(&enable(&system, SFX_LIST));
        if matches!(fault, Fault::CrashAfter(_)) {
            system.restart();
            assert_eq!(deployment(&system.world()).audio_process_at_removal, None);
            if let Some(fault) = recovery_fault {
                system.inject(Some(fault));
                failed(&deployer(&system).recover());
                // 撤销引用后、清日志前也不允许暂时注销，再靠下一次恢复补注册。
                assert_eq!(system.world().components, published, "{fault:?}");
                assert!(deployment(&system.world()).journal.is_some());
                system.restart();
            }
            let report = deployer(&system).recover();
            succeeded(&report);
            assert!(report.recovered.is_some(), "{report:?}");
        }
        let world = system.world();
        assert_rolled_back(&before, &world);
        assert_eq!(world.components, published);

        if matches!(fault, Fault::CrashAfter(_)) && recovery_fault.is_none() {
            system.external(|w| {
                w.apos.insert(id(NEW_SFX), original("NewSFX"));
                let chain = &mut w.endpoints.get_mut(&SFX_LIST).unwrap().values;
                chain.insert(fx(pid::COMPOSITE_SFX), multi(&[NEW_SFX]));
            });
            let driver = system.world().endpoints;
            system.restart_audio();
            succeeded(&enable(&system, SFX_LIST));
            let active = system.world();
            assert_enabled(&active, SFX_LIST);
            for id in published.keys() {
                assert!(deployment(&active).components.contains_key(id));
            }
            succeeded(&deployer(&system).disable(SFX_LIST));
            assert_eq!(system.world().endpoints, driver);
            assert!(system.world().readers.is_empty());
        }
        assert_uninstall_waits_for_restart(&system);
    }
}

#[test]
fn retiring_overwritten_or_missing_deployments_always_preserves_the_restart_barrier() {
    let system = system(samples());
    succeeded(&enable(&system, SINGLE_SFX));
    let deployed = system.world();
    for snapshot in [Some(single_sfx()), Some(FxSnapshot::default()), None] {
        for keep_reader in [false, true] {
            let mut before = deployed.clone();
            match &snapshot {
                Some(snapshot) => {
                    before.endpoints.insert(SINGLE_SFX, snapshot.clone());
                }
                None => {
                    before.endpoints.remove(&SINGLE_SFX);
                }
            }
            if !keep_reader {
                before.readers.clear();
            }
            let setup = || MemorySystem::new(before.clone());
            for remove in [
                (|s: &MemorySystem| deployer(s).disable(SINGLE_SFX)) as fn(&MemorySystem) -> Report,
                uninstall,
            ] {
                let writes = writes_of(setup, remove);
                let faults = std::iter::once(None).chain(
                    (0..writes)
                        .flat_map(|at| [Fault::FailWrite(at), Fault::CrashAfter(at)])
                        .map(Some),
                );
                for fault in faults {
                    let system = setup();
                    if let Some(fault) = fault {
                        system.inject(Some(fault));
                        failed(&remove(&system));
                        assert_eq!(system.world().components, before.components);
                        system.restart();
                        assert!(!deployer(&system).protection_blocks().unwrap().is_empty());
                    }
                    let (_, changed) = succeeded(&remove(&system));
                    assert_eq!(changed, keep_reader);
                    let world = system.world();
                    let state = deployment(&world);
                    assert!(world.readers.is_empty());
                    assert!(state.endpoints.is_empty());
                    assert!(state.journal.is_none());
                    assert_eq!(world.endpoints, before.endpoints);
                    assert_eq!(world.components, before.components);
                    assert_eq!(state.components, before.components);
                    assert_uninstall_waits_for_restart(&system);
                }
            }
        }
    }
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

/// 在指定写入进度后的首次读取中插入外部改动，模拟执行或回滚时的竞争。
struct Racing<'a> {
    inner: &'a MemorySystem,
    key: PropertyKey,
    after_writes: usize,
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
        if self.inner.writes() >= self.after_writes
            && let Some(value) = self.change.take()
        {
            self.inner.external(|w| {
                w.endpoints
                    .get_mut(&endpoint)
                    .unwrap()
                    .values
                    .insert(self.key, value);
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
        key: fx(pid::SFX),
        after_writes: 0,
        change: Some(racer.clone()).into(),
    };
    let report =
        Deployer::new(&racing, &system, &system, &system).enable(SINGLE_SFX, READER, &OPEN, DLL);
    let DeployError::Conflict { conflict, rollback } = failed(&report) else {
        panic!("{report:?}")
    };
    assert_eq!(rollback.error, None);
    assert!(matches!(
        **conflict,
        Conflict::Effect { key, ref actual, .. } if key == fx(pid::SFX) && actual.as_ref() == Some(&racer)
    ));
    let world = system.world();
    let mut expected = single_sfx();
    expected.values.insert(fx(pid::SFX), racer);
    assert_eq!(world.endpoints[&SINGLE_SFX], expected);
    assert!(world.readers.is_empty());
    assert_eq!(world.components.len(), 1, "首次链写入已发布代理");
    assert_eq!(deployment(&world).components, world.components);
    assert!(deployment(&world).journal.is_none());
}

#[test]
fn a_conflict_before_publishing_any_entry_needs_no_restart() {
    let system = system(samples());
    let racing = Racing {
        inner: &system,
        key: LFX,
        after_writes: 0,
        change: Some(sz(NEW_SFX)).into(),
    };
    let report =
        Deployer::new(&racing, &system, &system, &system).enable(SFX_LIST, READER, &OPEN, DLL);
    let DeployError::Conflict { rollback, .. } = failed(&report) else {
        panic!("{report:?}")
    };
    assert_eq!(rollback.error, None);
    assert!(rollback.conflicts.is_empty());
    let world = system.world();
    assert!(world.components.is_empty());
    assert!(world.readers.is_empty());
    assert_eq!(deployment(&world), DeploymentState::default());
    assert!(deployer(&system).protection_blocks().unwrap().is_empty());
    assert_eq!(
        succeeded(&uninstall(&system)),
        (
            Outcome::Uninstalled {
                endpoints: Vec::new(),
                retained: None
            },
            false
        )
    );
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
    assert!(world.readers.is_empty());
    assert_eq!(world.components.len(), 2, "已发布的代理和 Tap 都须保留");
    assert_eq!(deployment(&world).components, world.components);
    assert!(deployment(&world).journal.is_none());
}

#[test]
fn recovery_keeps_dependencies_until_conflicting_proxy_entries_are_disabled() {
    let total = writes_of(|| system(samples()), |s| enable(s, SFX_LIST));
    let crashed = || {
        let system = system(samples());
        system.inject(Some(Fault::CrashAfter(total - 1)));
        failed(&enable(&system, SFX_LIST));
        system.restart();
        system.external(|w| {
            let snapshot = w.endpoints.get_mut(&SFX_LIST).unwrap();
            let Some(FxValue::MultiString(list)) = snapshot.values.get_mut(&fx(pid::COMPOSITE_SFX))
            else {
                panic!()
            };
            list.push(NEW_SFX.into());
        });
        system
    };
    let recovery_writes = writes_of(crashed, |s| deployer(s).recover());

    for interruption in std::iter::once(None).chain((0..recovery_writes).map(Some)) {
        let system = crashed();
        if let Some(at) = interruption {
            system.inject(Some(Fault::CrashAfter(at)));
            failed(&deployer(&system).recover());
            system.restart();
        }
        let report = deployer(&system).recover();
        succeeded(&report);
        assert_eq!(report.recovered.unwrap().conflicts.len(), 1);
        let world = system.world();
        let state = deployment(&world);
        let proxy = proxy_clsid(id(SFX_LIST_APO));
        assert!(state.journal.is_none());
        assert_eq!(
            world.readers.get(&SFX_LIST).map(String::as_str),
            Some(READER)
        );
        assert_eq!(
            world.endpoints[&SFX_LIST].get(&fx(pid::COMPOSITE_SFX)),
            Some(&multi(&[&proxy_of(SFX_LIST_APO), NEW_SFX]))
        );
        assert_eq!(world.endpoints[&SFX_LIST].get(&LFX), None);
        assert_eq!(
            world.components.len(),
            2,
            "撤销 Tap 引用不等于音频服务忘记它"
        );
        assert_eq!(state.components, world.components);
        assert_eq!(state.components[&proxy].hosts, Some(id(SFX_LIST_APO)));
        assert_eq!(state.audio_process_at_removal, audio_process(&system));

        // 清日志后仍能靠持久记录找回托管关系，不依赖注册中的 Hosts 完好。
        system.external(|w| w.components.get_mut(&proxy).unwrap().hosts = None);
        succeeded(&deployer(&system).disable(SFX_LIST));
        let world = system.world();
        assert_eq!(
            world.endpoints[&SFX_LIST].get(&fx(pid::COMPOSITE_SFX)),
            Some(&multi(&[SFX_LIST_APO, NEW_SFX]))
        );
        assert!(world.readers.is_empty());
        assert!(deployment(&world).endpoints.is_empty());
    }
}

#[test]
fn recovery_keeps_modes_required_by_a_conflicting_composite_chain() {
    let total = writes_of(|| system(samples()), |s| enable(s, MFX_ONLY));
    for keep_tap in [false, true] {
        let system = system(samples());
        system.inject(Some(Fault::CrashAfter(total - 1)));
        failed(&enable(&system, MFX_ONLY));
        system.restart();
        let list = if keep_tap {
            multi(&[&tap(), NEW_SFX])
        } else {
            multi(&[NEW_SFX])
        };
        system.external(|w| {
            w.endpoints
                .get_mut(&MFX_ONLY)
                .unwrap()
                .values
                .insert(fx(pid::COMPOSITE_SFX), list.clone());
        });
        let report = deployer(&system).recover();
        succeeded(&report);
        assert_eq!(report.recovered.unwrap().conflicts.len(), 1);
        let world = system.world();
        assert_eq!(
            world.endpoints[&MFX_ONLY].get(&SFX_MODES),
            Some(&multi(&[DEFAULT_MODE]))
        );
        assert_eq!(
            world.endpoints[&MFX_ONLY].get(&fx(pid::COMPOSITE_SFX)),
            Some(&list)
        );
        assert_eq!(world.readers.contains_key(&MFX_ONLY), keep_tap);
        succeeded(&deployer(&system).disable(MFX_ONLY));
        assert_eq!(
            system.world().endpoints[&MFX_ONLY].get(&fx(pid::COMPOSITE_SFX)),
            Some(&multi(&[NEW_SFX]))
        );
    }
}

#[test]
fn first_effect_conflict_keeps_the_complete_basis_for_disable_and_uninstall() {
    for remove in [
        (|s: &MemorySystem| deployer(s).disable(SFX_LIST)) as fn(&MemorySystem) -> Report,
        uninstall,
    ] {
        let system = system(samples());
        let racing = Racing {
            inner: &system,
            key: LFX,
            after_writes: 0,
            change: Some(sz(&proxy_of(SFX_LIST_APO))).into(),
        };
        let report =
            Deployer::new(&racing, &system, &system, &system).enable(SFX_LIST, READER, &OPEN, DLL);
        let DeployError::Conflict { conflict, rollback } = failed(&report) else {
            panic!("{report:?}")
        };
        assert!(matches!(**conflict, Conflict::Effect { key: LFX, .. }));
        assert_eq!(rollback.error, None);
        let state = deployment(&system.world());
        assert!(state.journal.is_none());
        let record = &state.endpoints[&SFX_LIST];
        assert_eq!(record.original[&LFX], None);
        assert_eq!(
            record.original[&fx(pid::COMPOSITE_SFX)],
            Some(multi(&[SFX_LIST_APO]))
        );

        system.external(|w| {
            w.endpoints
                .get_mut(&SFX_LIST)
                .unwrap()
                .values
                .insert(fx(pid::COMPOSITE_SFX), multi(&[SFX_LIST_APO, NEW_SFX]));
        });
        succeeded(&remove(&system));
        let mut expected = sfx_list();
        expected.values.insert(LFX, sz(SFX_LIST_APO));
        expected
            .values
            .insert(fx(pid::COMPOSITE_SFX), multi(&[SFX_LIST_APO, NEW_SFX]));
        assert_eq!(system.world().endpoints[&SFX_LIST], expected);
        assert!(system.world().readers.is_empty());
        assert!(deployment(&system.world()).endpoints.is_empty());
        system.restart_audio();
        succeeded(&uninstall(&system));
        assert!(system.world().components.is_empty());
    }
}

#[test]
fn failed_commit_keeps_dependencies_of_conflicting_proxy_entries() {
    let total = writes_of(|| system(samples()), |s| enable(s, SFX_LIST));
    let system = system(samples());
    let racing = Racing {
        inner: &system,
        key: fx(pid::COMPOSITE_SFX),
        after_writes: total - 1,
        change: Some(multi(&[&proxy_of(SFX_LIST_APO), NEW_SFX])).into(),
    };
    system.inject(Some(Fault::FailWrite(total - 1)));
    let report =
        Deployer::new(&racing, &system, &system, &system).enable(SFX_LIST, READER, &OPEN, DLL);
    let DeployError::Store {
        rollback: Some(rollback),
        ..
    } = failed(&report)
    else {
        panic!("{report:?}")
    };
    assert_eq!(rollback.error, None);
    assert_eq!(rollback.conflicts.len(), 1);
    let world = system.world();
    assert!(deployment(&world).journal.is_none());
    assert_eq!(deployment(&world).components, world.components);
    assert_eq!(
        world.components.len(),
        2,
        "撤销 Tap 引用不等于音频服务忘记它"
    );
    assert_eq!(
        world.readers.get(&SFX_LIST).map(String::as_str),
        Some(READER)
    );
    succeeded(&deployer(&system).disable(SFX_LIST));
    assert_eq!(
        system.world().endpoints[&SFX_LIST].get(&fx(pid::COMPOSITE_SFX)),
        Some(&multi(&[SFX_LIST_APO, NEW_SFX]))
    );
}

#[test]
fn recovery_of_disable_does_not_recreate_a_disappeared_effect_store() {
    let enabled = || {
        let system = system(samples());
        succeeded(&enable(&system, EMPTY_STORE));
        system
    };
    let total = writes_of(enabled, |s| deployer(s).disable(EMPTY_STORE));
    for at in 1..total {
        for remove_endpoint in [false, true] {
            let system = enabled();
            system.inject(Some(Fault::CrashAfter(at)));
            failed(&deployer(&system).disable(EMPTY_STORE));
            system.restart();
            system.external(|w| {
                if remove_endpoint {
                    w.endpoints.remove(&EMPTY_STORE);
                } else {
                    w.endpoints.insert(EMPTY_STORE, FxSnapshot::default());
                }
            });
            let report = deployer(&system).recover();
            succeeded(&report);
            assert_eq!(report.recovered.unwrap().conflicts.len(), 1);
            assert!(deployment(&system.world()).journal.is_none());
            assert!(!system.snapshot(EMPTY_STORE).unwrap().store_present);
            succeeded(&deployer(&system).recover());
            succeeded(&deployer(&system).disable(EMPTY_STORE));
            assert!(!system.world().readers.contains_key(&EMPTY_STORE));
            assert!(
                !deployment(&system.world())
                    .endpoints
                    .contains_key(&EMPTY_STORE)
            );
            succeeded(&enable(&system, SINGLE_SFX));
        }
    }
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
