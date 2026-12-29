#![cfg(test)]

mod common;

use common::*;
use wavesprig_core::EndpointId;
use wavesprig_deploy::helper::Exit;
use wavesprig_deploy::memory::{Fault, MemorySystem, World};
use wavesprig_deploy::ports::{AudioProtection, PortError};
use wavesprig_deploy::{
    AudioProcess, COMPOSITE_SFX, DeployError, FxValue, Outcome, ProtectionBlock, Report, Status,
};

fn unprotected() -> MemorySystem {
    let system = system(samples());
    system.external(|w| w.protection_disabled = true);
    system
}

fn set(system: &MemorySystem, protected: bool) -> Report {
    deployer(system).set_audio_protection(protected, system)
}

fn blocks(system: &MemorySystem) -> Vec<ProtectionBlock> {
    deployer(system).protection_blocks().unwrap()
}

fn succeeded(report: &Report) -> bool {
    match &report.result {
        Status::Succeeded {
            outcome: Outcome::AudioProtection { .. },
            changed,
        } => *changed,
        other => panic!("{other:?}"),
    }
}

fn assert_refused(system: &MemorySystem, expected: &[ProtectionBlock]) {
    let before = system.world();
    let report = set(system, true);
    assert_eq!(
        report.result,
        Status::Failed {
            error: DeployError::ProtectionRefused {
                reasons: expected.to_vec()
            }
        }
    );
    assert_eq!(Exit::of(&report), Exit::Refused);
    assert_eq!(system.world(), before);
}

fn enable(system: &MemorySystem, endpoint: EndpointId) {
    let report = deployer(system).enable(endpoint, READER, &OPEN, DLL);
    assert!(
        matches!(report.result, Status::Succeeded { .. }),
        "{report:?}"
    );
}

fn disable(system: &MemorySystem, endpoint: EndpointId) {
    let report = deployer(system).disable(endpoint);
    assert!(
        matches!(report.result, Status::Succeeded { .. }),
        "{report:?}"
    );
}

#[test]
fn turning_off_writes_the_value_and_needs_nothing() {
    let system = system(samples());
    enable(&system, SINGLE_SFX);
    let before = system.world();
    let report = set(&system, false);
    assert!(succeeded(&report));
    assert_eq!(Exit::of(&report), Exit::Success);
    assert_eq!(
        system.world(),
        World {
            protection_disabled: true,
            ..before
        },
        "只改动这一个值"
    );
    assert!(!succeeded(&set(&system, false)), "已关闭时无需改动");
}

#[test]
fn turning_on_deletes_the_value_when_nothing_blocks_it() {
    let system = unprotected();
    assert!(blocks(&system).is_empty());
    let before = system.world();
    assert!(succeeded(&set(&system, true)));
    assert_eq!(
        system.world(),
        World {
            protection_disabled: false,
            ..before
        }
    );
    assert!(!succeeded(&set(&system, true)), "已开启时无需改动");
}

#[test]
fn already_on_succeeds_without_checking_the_preconditions() {
    let system = unprotected();
    enable(&system, SINGLE_SFX);
    system.external(|w| w.protection_disabled = false);
    assert!(!blocks(&system).is_empty());
    assert!(!succeeded(&set(&system, true)));
}

#[test]
fn enabled_endpoints_block_turning_on() {
    let system = unprotected();
    enable(&system, SINGLE_SFX);
    enable(&system, SFX_LIST);
    assert_refused(
        &system,
        &[ProtectionBlock::Deployed {
            endpoints: vec![SINGLE_SFX, SFX_LIST],
        }],
    );

    // 被驱动覆盖或效果存储消失后仍有部署记录，须先停用，再确认缓存旧链的进程已退出。
    for snapshot in [single_sfx(), wavesprig_deploy::FxSnapshot::default()] {
        let system = unprotected();
        enable(&system, SINGLE_SFX);
        system.external(|w| {
            w.endpoints.insert(SINGLE_SFX, snapshot);
        });
        assert_refused(
            &system,
            &[ProtectionBlock::Deployed {
                endpoints: vec![SINGLE_SFX],
            }],
        );
        disable(&system, SINGLE_SFX);
        assert_refused(&system, &[ProtectionBlock::NotRestarted]);
        system.restart_audio();
        assert!(succeeded(&set(&system, true)));
    }
}

#[test]
fn entries_without_a_record_block_turning_on() {
    let system = unprotected();
    system.external(|w| {
        let store = w.endpoints.get_mut(&EMPTY_STORE).unwrap();
        store
            .values
            .insert(COMPOSITE_SFX, FxValue::MultiString(vec![tap()]));
    });
    assert_refused(
        &system,
        &[ProtectionBlock::Deployed {
            endpoints: vec![EMPTY_STORE],
        }],
    );
}

#[test]
fn a_pending_transaction_blocks_turning_on() {
    let system = unprotected();
    // 只落盘了日志就中断：链与记录都未改动。
    system.inject(Some(Fault::CrashAfter(1)));
    deployer(&system).enable(SINGLE_SFX, READER, &OPEN, DLL);
    system.restart();
    assert!(deployment(&system.world()).journal.is_some());
    assert_refused(&system, &[ProtectionBlock::Pending]);
    assert!(deployment(&system.world()).journal.is_some());
}

#[test]
fn turning_on_waits_for_an_audio_restart_after_removal() {
    let system = unprotected();
    enable(&system, SINGLE_SFX);
    disable(&system, SINGLE_SFX);
    assert_refused(&system, &[ProtectionBlock::NotRestarted]);

    let error = PortError::other("access denied");
    system.set_audio_service(Err(error.clone()));
    assert_refused(&system, &[ProtectionBlock::RestartUnknown { error }]);

    system.set_audio_service(Ok(Some(1000)));
    system.restart_audio();
    assert!(blocks(&system).is_empty());
    assert!(succeeded(&set(&system, true)));

    let system = unprotected();
    enable(&system, SINGLE_SFX);
    disable(&system, SINGLE_SFX);
    system.set_audio_service(Ok(None));
    assert!(blocks(&system).is_empty());
}

#[test]
fn read_only_checks_do_not_establish_a_recovered_process_baseline() {
    let system = unprotected();
    enable(&system, SINGLE_SFX);
    system.set_audio_service(Err(PortError::other("process query unavailable")));
    disable(&system, SINGLE_SFX);
    assert_eq!(
        deployment(&system.world()).audio_process_at_removal,
        Some(AudioProcess::Unknown)
    );

    system.set_audio_service(Ok(Some(2000)));
    let before = system.world();
    assert_eq!(blocks(&system), [ProtectionBlock::NotRestarted]);
    let scan = deployer(&system).inspect(&deployment(&before), [], &OPEN);
    assert_eq!(scan.protection_blocks, [ProtectionBlock::NotRestarted]);
    assert_eq!(system.world(), before, "只读检查不得保存基线");

    let report = set(&system, true);
    assert_eq!(
        report.result,
        Status::Failed {
            error: DeployError::ProtectionRefused {
                reasons: vec![ProtectionBlock::NotRestarted]
            }
        }
    );
    assert!(system.world().protection_disabled);
    assert_eq!(
        deployment(&system.world()).audio_process_at_removal,
        Some(AudioProcess::Pid(2000))
    );
    assert_refused(&system, &[ProtectionBlock::NotRestarted]);
    system.restart_audio();
    assert!(blocks(&system).is_empty());
    assert!(succeeded(&set(&system, true)));
}

#[test]
fn a_single_explicit_restart_can_clear_an_unknown_removal_baseline() {
    let system = unprotected();
    enable(&system, SINGLE_SFX);
    system.set_audio_service(Err(PortError::other("process query unavailable")));
    disable(&system, SINGLE_SFX);
    let deployer = deployer(&system);
    let before = system.world();
    assert!(deployer.prepare_audio_restart().is_err());
    system.set_audio_service(Ok(Some(2000)));
    system.inject(Some(Fault::FailWrite(0)));
    assert!(deployer.prepare_audio_restart().is_err());
    assert_eq!(system.world(), before);
    assert_eq!(blocks(&system), [ProtectionBlock::NotRestarted]);
    deployer.prepare_audio_restart().unwrap();
    assert_eq!(blocks(&system), [ProtectionBlock::NotRestarted]);
    system.restart_audio();
    deployer.prepare_audio_restart().unwrap();
    assert!(blocks(&system).is_empty());
    assert!(succeeded(&set(&system, true)));
}

#[test]
fn uninstall_preserves_the_restart_barrier_without_registered_components() {
    let probe = unprotected();
    enable(&probe, SINGLE_SFX);
    let writes = probe.writes();
    for unknown in [false, true] {
        let system = unprotected();
        if unknown {
            system.set_audio_service(Err(PortError::other("process query unavailable")));
        }
        system.inject(Some(Fault::FailWrite(writes - 1)));
        assert!(matches!(
            deployer(&system)
                .enable(SINGLE_SFX, READER, &OPEN, DLL)
                .result,
            Status::Failed {
                error: DeployError::Store { .. }
            }
        ));
        assert!(
            !system.world().components.is_empty(),
            "失败启用已发布的注册须保留"
        );
        assert_eq!(
            deployment(&system.world()).components,
            system.world().components
        );
        // 模拟注册被外部删除，而不是让回滚不安全地注销；已有的重启屏障仍须保留。
        system.external(|w| w.components.clear());
        assert_eq!(
            deployment(&system.world()).audio_process_at_removal,
            Some(if unknown {
                AudioProcess::Unknown
            } else {
                AudioProcess::Pid(1000)
            })
        );
        system.set_audio_service(Ok(Some(1000)));
        let before = system.world();
        assert_eq!(blocks(&system), [ProtectionBlock::NotRestarted]);
        assert_eq!(system.world(), before);

        if unknown {
            for fault in [Fault::FailWrite(0), Fault::CrashAfter(0)] {
                system.inject(Some(fault));
                assert_eq!(Exit::of(&deployer(&system).uninstall(&system)), Exit::Store);
                assert_eq!(system.world(), before);
                system.restart();
            }
        }
        let report = deployer(&system).uninstall(&system);
        assert_eq!(Exit::of(&report), Exit::RestartRequired);
        let Status::Succeeded {
            outcome:
                Outcome::Uninstalled {
                    retained: Some(retained),
                    ..
                },
            ..
        } = report.result
        else {
            panic!("{report:?}")
        };
        assert!(retained.server_paths.is_empty());
        assert_eq!(
            deployment(&system.world()).audio_process_at_removal,
            Some(AudioProcess::Pid(1000))
        );
        assert_refused(&system, &[ProtectionBlock::NotRestarted]);

        system.restart_audio();
        assert_eq!(
            Exit::of(&deployer(&system).uninstall(&system)),
            Exit::Success
        );
        assert_eq!(deployment(&system.world()).audio_process_at_removal, None);
        assert!(succeeded(&set(&system, true)));
    }
}

#[test]
fn a_failed_baseline_save_never_turns_protection_on() {
    for (fault, process) in [Fault::FailWrite(0), Fault::CrashAfter(0)]
        .into_iter()
        .flat_map(|fault| [Some(2000), None].map(|process| (fault, process)))
    {
        let system = unprotected();
        enable(&system, SINGLE_SFX);
        system.set_audio_service(Err(PortError::other("process query unavailable")));
        disable(&system, SINGLE_SFX);
        system.set_audio_service(Ok(process));
        let before = system.world();
        system.inject(Some(fault));
        assert!(matches!(
            set(&system, true).result,
            Status::Failed {
                error: DeployError::Store { .. }
            }
        ));
        assert_eq!(system.world(), before);
        system.restart();
        let report = set(&system, true);
        assert_eq!(
            deployment(&system.world()).audio_process_at_removal,
            process.map(AudioProcess::Pid)
        );
        if process.is_some() {
            assert_eq!(Exit::of(&report), Exit::Refused);
            system.restart_audio();
            assert!(succeeded(&set(&system, true)));
        } else {
            assert!(succeeded(&report));
        }
    }
}

#[test]
fn every_block_is_reported_together() {
    let system = unprotected();
    enable(&system, SINGLE_SFX);
    disable(&system, SINGLE_SFX);
    enable(&system, SFX_LIST);
    system.inject(Some(Fault::CrashAfter(1)));
    deployer(&system).disable(SFX_LIST);
    system.restart();
    assert_refused(
        &system,
        &[
            ProtectionBlock::Deployed {
                endpoints: vec![SFX_LIST],
            },
            ProtectionBlock::Pending,
            ProtectionBlock::NotRestarted,
        ],
    );
}

#[test]
fn the_written_value_is_read_back() {
    struct Ignored;
    impl AudioProtection for Ignored {
        fn protected(&self) -> Result<bool, PortError> {
            Ok(true)
        }
        fn set_protected(&self, _: bool) -> Result<(), PortError> {
            Ok(())
        }
    }
    let system = system(samples());
    let report = deployer(&system).set_audio_protection(false, &Ignored);
    assert!(
        matches!(
            report.result,
            Status::Failed {
                error: DeployError::Store { .. }
            }
        ),
        "{report:?}"
    );

    system.inject(Some(Fault::FailWrite(0)));
    assert!(matches!(
        set(&system, false).result,
        Status::Failed {
            error: DeployError::Store { .. }
        }
    ));
    assert!(!system.world().protection_disabled);
}
