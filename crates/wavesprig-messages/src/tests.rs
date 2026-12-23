use wavesprig_core::EndpointId;
use wavesprig_deploy::{Command, Report};

use super::*;

fn output(command: Action, exit: Exit, result: Status) -> Output {
    Output {
        command,
        exit,
        pid: 1,
        finished_at: 1,
        error: None,
        report: Some(Report {
            operation: Command::Enable,
            endpoint: None,
            recovered: None,
            result,
        }),
        install: None,
        service: None,
        notes: Vec::new(),
    }
}

#[test]
fn translations_match_english() {
    wavesprig_i18n::testing::assert_consistent(&Localizations, env!("CARGO_PKG_NAME"));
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
        let error =
            PortError::new(PortErrorKind::AccessDenied, "write State").with_code(0x8007_0005);
        let error = DeployError::Store { error, rollback };
        output(Action::Enable, Exit::Store, Status::Failed { error })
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
        let result = Status::Succeeded {
            outcome: Outcome::Uninstalled {
                endpoints: vec![EndpointId::from_u128(1); count],
                retained: None,
            },
            changed: true,
        };
        let output = output(Action::Uninstall, Exit::Success, result);
        let summary = en.output(&output).summary;
        assert!(summary.contains(phrase), "{summary}");
    }
}
