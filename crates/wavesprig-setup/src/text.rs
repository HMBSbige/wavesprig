//! 只读命令的文本输出：跟随 Windows 显示语言，共用的领域文案取自 [`Messages`]。

use std::fmt::Write as _;

use i18n_embed_fl::fl;
use rust_embed::RustEmbed;
use wavesprig_deploy::helper::{DllView, PlanView, StatusView};
use wavesprig_deploy::ports::PortError;
use wavesprig_deploy::{Assessment, FX_SET, FxValue, PropertyKey, SFX_MODES, format_clsid, pid};
use wavesprig_i18n::{FluentLanguageLoader, Language};
use wavesprig_messages::Messages;

#[derive(RustEmbed)]
#[folder = "i18n"]
struct Localizations;

pub(super) struct Texts {
    loader: FluentLanguageLoader,
    messages: Messages,
}

impl Texts {
    fn new(language: Language) -> Self {
        Self {
            loader: wavesprig_i18n::loader(&Localizations, env!("CARGO_PKG_NAME"), language),
            messages: Messages::new(language),
        }
    }

    pub(super) fn system() -> Self {
        let preferred = std::env::var("WAVESPRIG_LANGUAGE")
            .map(|tag| vec![tag])
            .or_else(|_| wavesprig_win::ui_languages())
            .unwrap_or_default();
        Self::new(Language::negotiate(preferred))
    }

    pub(super) fn read_failed(&self, error: &PortError) -> String {
        fl!(
            self.loader,
            "read-failed",
            error = self.messages.port_error(error)
        )
    }

    pub(super) fn status(&self, status: &StatusView) -> String {
        let mut text = String::new();
        let protection = if status.audio_process_protected {
            fl!(self.loader, "protection-on")
        } else {
            fl!(self.loader, "protection-off")
        };
        _ = writeln!(text, "{protection}");
        _ = writeln!(text, "{}", self.dll(&status.dll));
        if status.components.is_empty() {
            _ = writeln!(text, "{}", fl!(self.loader, "registration-none"));
        }
        for r in &status.components {
            let clsid = format_clsid(r.clsid);
            let path = r.server_path.as_str();
            let line = match r.hosts {
                Some(hosted) => fl!(
                    self.loader,
                    "registration-proxy",
                    clsid = clsid,
                    hosted = format_clsid(hosted),
                    path = path
                ),
                None => fl!(self.loader, "registration", clsid = clsid, path = path),
            };
            _ = writeln!(text, "{line}");
        }
        if let Some(operation) = status.pending {
            _ = writeln!(
                text,
                "{}",
                fl!(
                    self.loader,
                    "pending",
                    operation = self.messages.operation(operation)
                )
            );
        }
        if let Some(output) = &status.last_operation {
            let explanation = self.messages.output(output);
            _ = writeln!(
                text,
                "{}",
                fl!(self.loader, "last-operation", summary = explanation.summary)
            );
            for note in explanation.notes {
                _ = writeln!(text, "  {note}");
            }
        }
        _ = writeln!(text, "{}", fl!(self.loader, "endpoints"));
        for e in &status.endpoints {
            let name = match e.state {
                None => fl!(self.loader, "endpoint-unlisted"),
                Some(_) => self.endpoint_name(&e.name, &e.device),
            };
            let id = e.id.to_string();
            let line = if e.is_default {
                fl!(
                    self.loader,
                    "endpoint-default",
                    id = id,
                    name = name.as_str()
                )
            } else {
                fl!(self.loader, "endpoint", id = id, name = name.as_str())
            };
            _ = writeln!(text, "  {line}");
            _ = writeln!(text, "    {}", self.summary(&e.assessment));
        }
        text.truncate(text.trim_end().len());
        text
    }

    pub(super) fn plan(&self, plan: &PlanView) -> String {
        let mut text = String::new();
        let name = match &plan.name {
            None => fl!(self.loader, "endpoint-unlisted"),
            Some(name) => self.endpoint_name(name, ""),
        };
        _ = writeln!(
            text,
            "{}",
            fl!(
                self.loader,
                "plan-endpoint",
                id = plan.endpoint.to_string(),
                name = name
            )
        );
        _ = writeln!(text, "{}", self.dll(&plan.dll));
        _ = writeln!(
            text,
            "{}",
            fl!(
                self.loader,
                "plan-verdict",
                summary = self.summary(&plan.assessment)
            )
        );
        match &plan.assessment {
            Assessment::Unsupported { reasons } => {
                for reason in reasons {
                    _ = writeln!(text, "  - {}", self.messages.reason(reason));
                }
            }
            Assessment::Ready { plan } => {
                _ = writeln!(text, "{}", fl!(self.loader, "plan-changes"));
                for c in &plan.changes {
                    let line = fl!(
                        self.loader,
                        "plan-change",
                        key = self.key(&c.key),
                        old = self.value(c.old.as_ref()),
                        new = self.value(c.new.as_ref())
                    );
                    _ = writeln!(text, "  {line}");
                }
            }
            Assessment::Drifted { diffs, .. } if !diffs.is_empty() => {
                _ = writeln!(text, "{}", fl!(self.loader, "plan-diffs"));
                for d in diffs {
                    let line = fl!(
                        self.loader,
                        "plan-diff",
                        key = self.key(&d.key),
                        expected = self.value(d.expected.as_ref()),
                        actual = self.value(d.actual.as_ref())
                    );
                    _ = writeln!(text, "  {line}");
                }
            }
            _ => {}
        }
        text.truncate(text.trim_end().len());
        text
    }

    fn endpoint_name(&self, name: &str, device: &str) -> String {
        match (name, device) {
            ("", "") => fl!(self.loader, "endpoint-unnamed"),
            ("", device) => device.to_owned(),
            (name, _) => name.to_owned(),
        }
    }

    fn dll(&self, dll: &DllView) -> String {
        let path = dll.path.as_str();
        let line = match dll.signature {
            _ if !dll.present => fl!(self.loader, "dll-missing", path = path),
            Some(signature) => fl!(
                self.loader,
                "dll",
                path = path,
                signature = self.messages.signature(signature)
            ),
            None => fl!(self.loader, "dll-unknown-signature", path = path),
        };
        match &dll.problem {
            Some(problem) => fl!(
                self.loader,
                "with-problem",
                line = line,
                problem = self.messages.port_error(problem)
            ),
            None => line,
        }
    }

    fn summary(&self, assessment: &Assessment) -> String {
        match assessment {
            Assessment::Ready { .. } => fl!(self.loader, "assessment-ready"),
            Assessment::Unsupported { reasons } => fl!(
                self.loader,
                "assessment-unsupported",
                reasons = self.messages.reasons(reasons)
            ),
            Assessment::Enabled => fl!(self.loader, "assessment-enabled"),
            Assessment::Drifted {
                recorded: true,
                entry_present: false,
                ..
            } => fl!(self.loader, "assessment-overridden"),
            Assessment::Drifted {
                recorded: true,
                diffs,
                ..
            } => fl!(self.loader, "assessment-drifted", count = diffs.len()),
            Assessment::Drifted { .. } => fl!(self.loader, "assessment-unrecorded"),
        }
    }

    fn key(&self, key: &PropertyKey) -> String {
        if *key == SFX_MODES {
            return fl!(self.loader, "key-sfx-modes");
        }
        let (name, composite) = match (key.fmtid == FX_SET).then_some(key.pid) {
            Some(pid::PRE_MIX) => ("LFX", false),
            Some(pid::POST_MIX) => ("GFX", false),
            Some(pid::SFX) => ("SFX", false),
            Some(pid::MFX) => ("MFX", false),
            Some(pid::EFX) => ("EFX", false),
            Some(pid::COMPOSITE_SFX) => ("SFX", true),
            Some(pid::COMPOSITE_MFX) => ("MFX", true),
            Some(pid::COMPOSITE_EFX) => ("EFX", true),
            _ => return key.to_string(),
        };
        let pid = key.pid.to_string();
        if composite {
            fl!(self.loader, "key-composite-effect", name = name, pid = pid)
        } else {
            fl!(self.loader, "key-effect", name = name, pid = pid)
        }
    }

    fn value(&self, value: Option<&FxValue>) -> String {
        match value {
            None => fl!(self.loader, "value-none"),
            Some(FxValue::String(s)) => s.clone(),
            Some(FxValue::MultiString(list)) => format!("[{}]", list.join(", ")),
            Some(FxValue::DWord(v)) => format!("0x{v:x}"),
            Some(FxValue::Binary(bytes)) => fl!(self.loader, "value-binary", size = bytes.len()),
            Some(FxValue::Other { kind, bytes }) => fl!(
                self.loader,
                "value-other",
                kind = kind.to_string(),
                size = bytes.len()
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use wavesprig_deploy::{
        APO_CLSID, EffectChange, EnablePlan, Environment, LFX, SFX, SignatureStatus,
    };

    use super::*;

    #[test]
    fn translations_match_english() {
        wavesprig_i18n::testing::assert_consistent(&Localizations, env!("CARGO_PKG_NAME"));
    }

    #[test]
    fn plans_read_naturally_in_both_languages() {
        let plan = PlanView {
            endpoint: wavesprig_core::EndpointId::from_u128(0x42),
            name: None,
            environment: Environment {
                audio_process_protected: true,
                signature: SignatureStatus::Unsigned,
            },
            dll: DllView {
                path: r"C:\WaveSprig\wavesprig_apo.dll".into(),
                present: true,
                signature: Some(SignatureStatus::Unsigned),
                problem: Some(PortError::other("not a DLL")),
            },
            assessment: Assessment::Ready {
                plan: EnablePlan {
                    entries: [(APO_CLSID, None)].into(),
                    changes: vec![
                        EffectChange {
                            key: LFX,
                            old: None,
                            new: Some(FxValue::String(format_clsid(APO_CLSID))),
                        },
                        EffectChange {
                            key: SFX,
                            old: None,
                            new: Some(FxValue::Binary(vec![0])),
                        },
                    ],
                    basis: Default::default(),
                },
            },
        };
        let render = |language| Texts::new(language).plan(&plan);
        let en = render(Language::English);
        let zh = render(Language::SimplifiedChinese);
        assert!(en.contains("<1 byte>"), "{en}");
        assert!(zh.contains("<1 字节>"), "{zh}");
        for text in [&en, &zh] {
            assert!(
                text.contains("not a DLL") && text.contains(&format_clsid(APO_CLSID)),
                "{text}"
            );
            assert!(!text.contains("{$") && !text.contains('\u{2068}'), "{text}");
        }
    }
}
