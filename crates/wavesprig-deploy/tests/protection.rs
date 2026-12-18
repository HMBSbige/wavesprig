#![cfg(test)]

mod common;

use common::*;
use wavesprig_core::EndpointId;
use wavesprig_deploy::helper::Exit;
use wavesprig_deploy::memory::{Fault, MemorySystem, World};
use wavesprig_deploy::ports::{AudioProtection, PortError, ServiceControl};
use wavesprig_deploy::{
    COMPOSITE_SFX, DeployError, FxValue, Outcome, ProtectionBlock, Report, Status,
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

    // 被驱动覆盖后仍有部署记录，须先停用。
    let system = unprotected();
    enable(&system, SINGLE_SFX);
    system.external(|w| {
        w.endpoints.insert(SINGLE_SFX, single_sfx());
    });
    assert_refused(
        &system,
        &[ProtectionBlock::Deployed {
            endpoints: vec![SINGLE_SFX],
        }],
    );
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
    system
        .restart_audio(std::time::Duration::from_secs(1))
        .unwrap();
    assert!(blocks(&system).is_empty());
    assert!(succeeded(&set(&system, true)));

    let system = unprotected();
    enable(&system, SINGLE_SFX);
    disable(&system, SINGLE_SFX);
    system.set_audio_service(Ok(None));
    assert!(blocks(&system).is_empty());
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

#[test]
fn deployment_operations_leave_protection_alone() {
    let system = unprotected();
    enable(&system, SINGLE_SFX);
    disable(&system, SINGLE_SFX);
    enable(&system, SFX_LIST);
    let deployer = deployer(&system);
    assert!(matches!(
        deployer.update(&OPEN, DLL).result,
        Status::Succeeded { .. }
    ));
    assert!(matches!(
        deployer.uninstall(&system).result,
        Status::Succeeded { .. }
    ));
    assert!(system.world().protection_disabled);
}
