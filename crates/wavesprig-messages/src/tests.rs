use std::collections::BTreeMap;

use wavesprig_core::EndpointId;
use wavesprig_deploy::helper::InstallInfo;
use wavesprig_deploy::ports::ServiceFailure;
use wavesprig_deploy::{COMPOSITE_SFX, Command, Conflict, Recovery, Report, Retained};

use super::*;

const EP: EndpointId = EndpointId::from_u128(0x0a00_0000_0000_4000_8000_0000_0000_0001);

fn error(kind: PortErrorKind) -> PortError {
    PortError::new(kind, "write State").with_code(0x8007_0005)
}

fn report(result: Status) -> Report {
    Report {
        operation: Command::Enable,
        endpoint: Some(EP),
        recovered: None,
        result,
    }
}

fn output(command: Action, exit: Exit, report: Option<Report>) -> Output {
    Output {
        command,
        exit,
        pid: 1,
        finished_at: 1,
        error: None,
        report,
        install: None,
        service: None,
        notes: Vec::new(),
    }
}

fn succeeded(command: Action, outcome: Outcome, changed: bool) -> Output {
    let exit = match outcome {
        Outcome::Uninstalled {
            retained: Some(_), ..
        } => Exit::RestartRequired,
        _ => Exit::Success,
    };
    output(
        command,
        exit,
        Some(report(Status::Succeeded { outcome, changed })),
    )
}

fn failed(exit: Exit, error: DeployError) -> Output {
    output(Action::Enable, exit, Some(report(Status::Failed { error })))
}

const REASONS: [Reason; 6] = [
    Reason::NoEffectStore,
    Reason::SystemEffectsDisabled,
    Reason::UnrecognizedValue {
        key: COMPOSITE_SFX,
        kind: 3,
    },
    Reason::SignatureInvalid,
    Reason::SignatureRejected {
        signature: SignatureStatus::ThirdParty,
    },
    Reason::HostedEffectMissing {
        clsid: uuid::uuid!("12345678-9abc-4def-8123-456789abcdef"),
    },
];

fn every_text(m: &Messages) -> Vec<String> {
    let mut texts: Vec<String> = REASONS.iter().map(|r| m.reason(r)).collect();
    texts.extend(
        [
            SignatureStatus::Unsigned,
            SignatureStatus::Invalid,
            SignatureStatus::ThirdParty,
            SignatureStatus::Microsoft,
        ]
        .map(|s| m.signature(s)),
    );
    texts.extend(
        [
            Operation::Enable,
            Operation::Disable,
            Operation::Uninstall,
            Operation::Update,
        ]
        .map(|o| m.operation(o)),
    );
    texts.extend(
        [
            ServiceState::Running,
            ServiceState::Stopped,
            ServiceState::Pending,
            ServiceState::Unknown,
        ]
        .map(|s| m.service_state(s)),
    );
    let conflict = Conflict::Reader {
        endpoint: EP,
        expected: None,
        actual: Some("S-1-5-21-1-2-3-1001".into()),
    };
    let rollbacks = [
        Rollback::default(),
        Rollback {
            conflicts: vec![conflict.clone(), conflict.clone()],
            error: None,
        },
        Rollback {
            conflicts: Vec::new(),
            error: Some(error(PortErrorKind::Other)),
        },
    ];
    let mut errors = vec![
        DeployError::Refused {
            reasons: REASONS.to_vec(),
        },
        DeployError::Store {
            error: error(PortErrorKind::AccessDenied),
            rollback: None,
        },
        DeployError::State {
            message: "unsupported deployment state format 9".into(),
        },
        DeployError::RecoveryIncomplete {
            error: error(PortErrorKind::Other),
            conflicts: vec![conflict.clone()],
        },
        DeployError::ProtectionRefused {
            reasons: vec![ProtectionBlock::Pending, ProtectionBlock::NotRestarted],
        },
    ];
    for rollback in rollbacks {
        errors.push(DeployError::Conflict {
            conflict: Box::new(conflict.clone()),
            rollback: rollback.clone(),
        });
        errors.push(DeployError::Store {
            error: error(PortErrorKind::Other),
            rollback: Some(rollback),
        });
    }
    let retain = [
        RetainReason::Loaded,
        RetainReason::LoadUnknown {
            error: error(PortErrorKind::Other),
        },
        RetainReason::NotRestarted,
        RetainReason::RestartUnknown {
            error: error(PortErrorKind::Other),
        },
    ];
    texts.extend(retain.iter().map(|r| m.retain_reason(r)));
    let blocks = [
        ProtectionBlock::Deployed {
            endpoints: vec![EP],
        },
        ProtectionBlock::Deployed {
            endpoints: vec![EP, EP],
        },
        ProtectionBlock::Pending,
        ProtectionBlock::NotRestarted,
        ProtectionBlock::RestartUnknown {
            error: error(PortErrorKind::Other),
        },
    ];
    texts.extend(blocks.iter().map(|b| m.protection_block(b)));
    texts.extend(Exit::ALL.map(|e| m.exit(e)));

    let mut outputs = vec![
        output(Action::RestartAudio, Exit::Success, None),
        output(Action::Recover, Exit::Success, None),
        output(Action::Enable, Exit::Failed, None),
    ];
    for exit in Exit::ALL.into_iter().filter(|e| *e != Exit::Success) {
        outputs.push(Output {
            error: Some(error(PortErrorKind::Other)),
            ..output(Action::Enable, exit, None)
        });
    }
    for (outcome, changed) in [
        (Outcome::Enabled, true),
        (Outcome::Enabled, false),
        (
            Outcome::Disabled {
                merge: Merge::RestoreOriginal,
            },
            true,
        ),
        (
            Outcome::Disabled {
                merge: Merge::RevertEntries,
            },
            true,
        ),
        (
            Outcome::Disabled {
                merge: Merge::RevertEntries,
            },
            false,
        ),
        (Outcome::Recovered, false),
        (Outcome::Updated { registered: false }, false),
        (Outcome::Updated { registered: true }, false),
        (Outcome::Updated { registered: true }, true),
        (Outcome::AudioProtection { protected: true }, true),
        (Outcome::AudioProtection { protected: false }, true),
        (Outcome::AudioProtection { protected: true }, false),
        (Outcome::AudioProtection { protected: false }, false),
        (
            Outcome::Uninstalled {
                endpoints: Vec::new(),
                retained: None,
            },
            true,
        ),
        (
            Outcome::Uninstalled {
                endpoints: vec![EP],
                retained: None,
            },
            true,
        ),
        (
            Outcome::Uninstalled {
                endpoints: vec![EP, EP],
                retained: Some(Retained {
                    server_paths: vec!["x".into()],
                    reasons: retain.to_vec(),
                }),
            },
            true,
        ),
    ] {
        outputs.push(succeeded(Action::Enable, outcome, changed));
    }
    let mut leftover = succeeded(
        Action::Uninstall,
        Outcome::Uninstalled {
            endpoints: Vec::new(),
            retained: None,
        },
        true,
    );
    leftover.exit = Exit::Failed;
    outputs.push(leftover);
    outputs.extend(errors.into_iter().map(|e| failed(Exit::Store, e)));
    let mut full = succeeded(Action::Enable, Outcome::Enabled, true);
    full.report.as_mut().unwrap().recovered = Some(Recovery {
        operation: Operation::Uninstall,
        conflicts: vec![conflict],
    });
    full.install = Some(InstallInfo {
        path: r"C:\Program Files\WaveSprig\apo\ab\wavesprig_apo.dll".into(),
        hash: "ab".into(),
        reused: true,
        signature: SignatureStatus::Microsoft,
        audio_process_protected: true,
    });
    full.notes = vec![
        Note::StaleVersionKept {
            path: r"C:\Program Files\WaveSprig\apo\cd".into(),
            error: error(PortErrorKind::AccessDenied),
        },
        Note::CleanupDeferred,
        Note::CleanupFailed {
            error: error(PortErrorKind::Other),
        },
        Note::NotSaved {
            error: error(PortErrorKind::Other),
        },
    ];
    outputs.push(full);
    let mut service = output(Action::RestartAudio, Exit::ServiceFailed, None);
    service.service = Some(ServiceReport {
        stopped: vec!["AudioSrv".into()],
        final_states: BTreeMap::from([
            ("AudioSrv".into(), ServiceState::Stopped),
            ("Audiosrv2".into(), ServiceState::Pending),
        ]),
        failures: [ServiceStep::Stop, ServiceStep::Start, ServiceStep::Restore]
            .into_iter()
            .zip([
                PortErrorKind::Timeout,
                PortErrorKind::Other,
                PortErrorKind::AccessDenied,
            ])
            .map(|(step, kind)| ServiceFailure {
                service: "AudioSrv".into(),
                step,
                error: error(kind),
            })
            .collect(),
    });
    outputs.push(service);
    for out in &outputs {
        let explanation = m.output(out);
        texts.push(explanation.summary);
        texts.extend(explanation.notes);
    }

    texts.extend(
        [
            FailureCode::MemoryLock,
            FailureCode::SlotsExhausted,
            FailureCode::UnsupportedFormat,
            FailureCode::BlockTooLarge,
            FailureCode::InvalidBuffer,
            FailureCode::Internal,
            FailureCode::HostedEffectUnavailable,
            FailureCode::MemoryCommit,
            FailureCode::Unknown(99),
        ]
        .into_iter()
        .flat_map(|code| [m.apo_failure(code, 0), m.apo_failure(code, -2_147_024_882)]),
    );
    texts.extend(
        [
            EndpointState::Active,
            EndpointState::Disabled,
            EndpointState::NotPresent,
            EndpointState::Unplugged,
        ]
        .map(|s| m.endpoint_state(s)),
    );
    let session_errors = [
        SessionError::Stopped(StopReason::Requested),
        SessionError::Stopped(StopReason::Sink("disk full".into())),
        SessionError::Stopped(StopReason::SinkPanicked("boom".into())),
        SessionError::Stopped(StopReason::Panicked("boom".into())),
        SessionError::Stopped(StopReason::Timer("wait for the timer".into())),
        SessionError::Stalled,
        SessionError::Hub(SourceError::Missing),
        SessionError::Hub(SourceError::NotReady),
        SessionError::Hub(SourceError::HostExited),
        SessionError::Hub(SourceError::Failed("layout is incompatible".into())),
    ];
    let phases = [
        Phase::Starting,
        Phase::NoEndpoint,
        Phase::NotEnabled,
        Phase::Waiting,
        Phase::OutOfScope,
        Phase::Receiving,
        Phase::Stopped,
    ];
    texts.extend(phases.iter().map(|p| m.phase(p)));
    texts.extend(
        session_errors
            .into_iter()
            .map(|e| m.phase(&Phase::Error(e))),
    );
    let app = App::SystemSounds;
    let statuses = [
        AttributionStatus::Confirmed {
            app: &app,
            by: ConfirmedBy::User,
        },
        AttributionStatus::Confirmed {
            app: &app,
            by: ConfirmedBy::Exclusion,
        },
        AttributionStatus::Confirmed {
            app: &app,
            by: ConfirmedBy::Start,
        },
        AttributionStatus::Guessed(&app),
        AttributionStatus::Unknown,
    ];
    texts.extend(statuses.map(|s| m.attribution_status(s)));
    texts.extend(statuses.map(|s| m.attribution_basis(s)));
    texts.push(m.app_name(&app));
    texts.extend(
        [
            IdentifyError::Sessions("enumerate audio sessions: 0x88890004".into()),
            IdentifyError::Confirmations("streams.json is corrupt".into()),
            IdentifyError::Stopped("panicked: boom".into()),
        ]
        .map(|e| m.identify_error(&e)),
    );
    texts.extend([1, 3].map(|n| m.undecided_streams(n)));
    texts
}

#[test]
fn translations_match_english() {
    wavesprig_i18n::testing::assert_consistent(&Localizations, env!("CARGO_PKG_NAME"));
}

#[test]
fn every_variant_has_complete_text_in_every_language() {
    let all = Language::ALL.map(|language| every_text(&Messages::new(language)));
    for (language, texts) in Language::ALL.into_iter().zip(&all) {
        for text in texts {
            assert!(!text.trim().is_empty(), "{language:?}: empty text");
            // Fluent 以 `{$变量}`、`{-术语}` 的原样输出未能替换的占位符。
            assert!(
                !text.contains("{$")
                    && !text.contains("{-")
                    && !text.contains(['\u{2068}', '\u{2069}']),
                "{language:?}: unresolved placeable or isolation mark in {text:?}"
            );
        }
    }
    // 各语言键与变量一致时，仍可能误把英文留作译文。
    let [first, second] = &all;
    for (a, b) in first.iter().zip(second) {
        assert_ne!(a, b);
    }
}

#[test]
fn failure_details_use_local_separators_and_keep_error_codes() {
    let reasons = [
        Reason::SystemEffectsDisabled,
        Reason::HostedEffectMissing {
            clsid: uuid::uuid!("12345678-9abc-4def-8123-456789abcdef"),
        },
    ];
    let store = |rollback| {
        failed(
            Exit::Store,
            DeployError::Store {
                error: error(PortErrorKind::AccessDenied),
                rollback,
            },
        )
    };
    for (language, separator, space) in [
        (Language::SimplifiedChinese, "；", ""),
        (Language::English, ". ", " "),
    ] {
        let m = Messages::new(language);
        let joined = m.reasons(&reasons);
        assert_eq!(
            joined,
            reasons.each_ref().map(|r| m.reason(r)).join(separator)
        );
        assert!(joined.contains("{12345678-9ABC-4DEF-8123-456789ABCDEF}"));
        let plain = m.output(&store(None)).summary;
        assert!(plain.contains("0x80070005"), "{plain}");
        let rollback = Rollback::default();
        let expected = format!("{plain}{space}{}", m.rollback(&rollback));
        assert_eq!(m.output(&store(Some(rollback))).summary, expected);
    }
}

#[test]
fn uninstall_count_selects_singular_or_plural() {
    let en = Messages::new(Language::English);
    for (count, phrase) in [(1, "one playback device"), (2, "2 playback devices")] {
        let result = succeeded(
            Action::Uninstall,
            Outcome::Uninstalled {
                endpoints: vec![EP; count],
                retained: None,
            },
            true,
        );
        let summary = en.output(&result).summary;
        assert!(summary.contains(phrase), "{summary}");
    }
}
