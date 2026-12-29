//! 诊断报告：文本与 JSON 两份，脱敏后写入文件。不含用户名、SID 与设备实例路径。
//! 报告是给维护者看的，固定用英文；枚举取稳定标识，不随界面语言变化。

use std::fmt::Write as _;
use std::path::Path;

use serde::Serialize;
use serde_json::{Value, json};
use wavesprig_deploy::ports::PortError;
use wavesprig_transport::FailureCode;
use wavesprig_win::io_error;

use crate::health::Health;
use crate::model::{
    ControlState, Effect, EffectRole, Endpoint, ObsInstall, PluginState, ReportView,
};

/// 把可识别用户的内容替换为占位符：用户目录、用户名与账户 SID。
struct Redactor {
    needles: Vec<(String, &'static str)>,
}

impl Redactor {
    fn from_env() -> Self {
        let var = |name| std::env::var(name).ok();
        Self::new(var("USERPROFILE").as_deref(), var("USERNAME").as_deref())
    }

    fn new(profile: Option<&str>, user: Option<&str>) -> Self {
        // 太短的查找串会误伤正文，不替换。
        let needles = [(profile, "%USERPROFILE%"), (user, "<user>")]
            .into_iter()
            .filter_map(|(needle, mask)| Some((needle.filter(|s| s.len() >= 2)?.to_owned(), mask)))
            .collect();
        Self { needles }
    }

    fn apply(&self, text: &str) -> String {
        let mut text = redact_sids(text);
        for (needle, replacement) in &self.needles {
            text = replace_ignore_case(&text, needle, replacement);
        }
        text
    }

    fn redact(&self, value: &mut Value) {
        match value {
            Value::String(s) => *s = self.apply(s),
            Value::Array(items) => items.iter_mut().for_each(|v| self.redact(v)),
            Value::Object(map) => map.values_mut().for_each(|v| self.redact(v)),
            _ => {}
        }
    }
}

fn replace_ignore_case(text: &str, needle: &str, replacement: &str) -> String {
    let needle: String = needle.chars().flat_map(fold).collect();
    // 折叠会改变字节数，逐字节记下它在原文中的字符范围。
    let mut folded = String::with_capacity(text.len());
    let mut origin = Vec::with_capacity(text.len());
    for (at, c) in text.char_indices() {
        folded.extend(fold(c));
        origin.resize(folded.len(), at..at + c.len_utf8());
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = 0;
    #[expect(
        clippy::indexing_slicing,
        reason = "Redactor 只保留非空查找串，origin 与 folded 逐字节对应，匹配首尾都在表内"
    )]
    for (at, _) in folded.match_indices(&needle) {
        // 一个字符折叠成多个时，相邻匹配可能落在同一个原字符上。
        out.push_str(&text[rest..origin[at].start.max(rest)]);
        out.push_str(replacement);
        rest = origin[at + needle.len() - 1].end;
    }
    out.push_str(&text[rest..]);
    out
}

/// 先转大写再转小写，词尾的 ς 与 σ 等变体才会一致。
fn fold(c: char) -> impl Iterator<Item = char> {
    c.to_uppercase().flat_map(char::to_lowercase)
}

/// `S-1-5-21-…` 与 `S-1-12-1-…` 形式的账户 SID。
fn redact_sids(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("S-1-") {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        let len = tail[4..]
            .find(|c: char| !(c.is_ascii_digit() || c == '-'))
            .map_or(tail.len(), |i| i + 4);
        let sid = &tail[..len];
        if sid.starts_with("S-1-5-21-") || sid.starts_with("S-1-12-1-") {
            out.push_str("<SID>");
        } else {
            out.push_str(sid);
        }
        rest = &tail[len..];
    }
    out.push_str(rest);
    out
}

fn describe(value: impl Serialize) -> serde_json::Result<String> {
    Ok(match serde_json::to_value(value)? {
        Value::String(id) => id,
        Value::Object(mut map) => match map.remove("kind") {
            Some(Value::String(kind)) if map.is_empty() => kind,
            Some(Value::String(kind)) => format!("{kind} {}", Value::Object(map)),
            Some(kind) => {
                map.insert("kind".into(), kind);
                Value::Object(map).to_string()
            }
            None => Value::Object(map).to_string(),
        },
        other => other.to_string(),
    })
}

fn failure_id(code: FailureCode) -> &'static str {
    match code {
        FailureCode::MemoryLock => "memory_lock",
        FailureCode::SlotsExhausted => "slots_exhausted",
        FailureCode::UnsupportedFormat => "unsupported_format",
        FailureCode::BlockTooLarge => "block_too_large",
        FailureCode::InvalidBuffer => "invalid_buffer",
        FailureCode::Internal => "internal",
        FailureCode::HostedEffectUnavailable => "hosted_effect_unavailable",
        FailureCode::MemoryCommit => "memory_commit",
        FailureCode::Unknown(_) => "unknown",
    }
}

fn failure_json(code: FailureCode, hresult: i32) -> Value {
    json!({
        "code": code.to_raw(),
        "id": failure_id(code),
        "hresult": format!("0x{:08X}", hresult.cast_unsigned()),
    })
}

fn health_json(health: &Health) -> Value {
    match health {
        Health::Unavailable { state, deployed } => {
            json!({"kind": "unavailable", "state": state, "deployed": deployed})
        }
        Health::Pending => json!({"kind": "pending"}),
        Health::Overridden => json!({"kind": "overridden"}),
        Health::EffectsDisabled => json!({"kind": "effects_disabled"}),
        Health::NotEnabled { .. } => json!({"kind": "not_enabled"}),
        Health::Unrecorded => json!({"kind": "unrecorded"}),
        Health::ProtectionRestored => json!({"kind": "protection_restored"}),
        Health::Waiting => json!({"kind": "waiting"}),
        Health::Receiving { streams } => json!({"kind": "receiving", "streams": streams}),
        Health::Bypassed { hub_present } => json!({"kind": "bypassed", "hub_present": hub_present}),
        Health::ApoFailure { code, hresult } => {
            json!({"kind": "apo_failure", "failure": failure_json(*code, *hresult)})
        }
        Health::Unknown { error } => json!({"kind": "unknown", "error": error}),
    }
}

fn effects(list: &[Effect]) -> Value {
    list.iter()
        .map(|e| {
            let hosts = match &e.role {
                EffectRole::Host { hosted } => Some(&hosted.clsid),
                EffectRole::Foreign | EffectRole::Tap => None,
            };
            json!({"clsid": e.clsid, "name": e.name, "wavesprig": e.is_ours(), "hosts": hosts})
        })
        .collect()
}

fn effect_label(effect: &Effect) -> String {
    match &effect.role {
        EffectRole::Foreign => effect.display_name().to_owned(),
        EffectRole::Tap => "WaveSprig".into(),
        EffectRole::Host { hosted } => format!("WaveSprig hosting {}", hosted.display_name()),
    }
}

fn version(install: &ObsInstall) -> Option<String> {
    install
        .version
        .map(|[a, b, c, d]| format!("{a}.{b}.{c}.{d}"))
}

fn endpoint_json(e: &Endpoint) -> Value {
    json!({
        "id": e.id,
        "name": e.name,
        "device": e.device,
        "state": e.state,
        "default": e.is_default,
        "format": e.format.map(|f| json!({
            "sample_rate": f.sample_rate(),
            "channels": f.channels(),
            "mask": format!("0x{:x}", f.mask().bits()),
        })),
        "chain": {
            "store_present": e.chain.store_present,
            "effects_disabled": e.chain.effects_disabled,
            "sfx": effects(&e.chain.stream),
            "mfx": effects(&e.chain.mode),
            "efx": effects(&e.chain.endpoint),
            "lfx": effects(e.chain.lfx.as_slice()),
            "gfx": effects(e.chain.gfx.as_slice()),
        },
        "deployment": e.deployment,
        "health": health_json(&e.health),
        "hub": e.hub.as_ref().map(|h| json!({
            "streams": h.streams,
            "receiving_streams": h.receiving,
            "streams_opened": h.streams_opened,
            "streams_rejected": h.streams_rejected,
            "failures": h.failures,
            "last_failure": h.last_failure.map(|f| failure_json(f.code, f.hresult)),
        })),
    })
}

fn json_report(snapshot: &ControlState, redactor: &Redactor) -> Value {
    let system = &snapshot.system;
    let mut value = json!({
        "app_version": env!("CARGO_PKG_VERSION"),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "system": {
            "audio_process_protected": system.audio_process_protected,
            "protection_blocks": system.protection_blocks,
            "apo_signature": system.apo_signature,
            "registered_dlls": system.registered,
            "component": system.component,
            "install_refused": system.install_refused,
            "pending_transaction": system.pending,
        },
        "inventory_errors": snapshot.inventory_errors,
        "endpoints": snapshot.endpoints.iter().map(endpoint_json).collect::<Vec<_>>(),
        "last_task": snapshot.task,
        "settings": {
            "path": snapshot.settings.path.to_string_lossy(),
            "problem": snapshot.settings.problem,
            "content": snapshot.settings.current,
        },
        "obs": snapshot.obs.as_deref().map(|obs| json!({
            "installs": obs.installs.iter().map(|i| json!({
                "source": i.source,
                "path": i.path.to_string_lossy(),
                "version": version(i),
            })).collect::<Vec<_>>(),
            "detection_errors": obs.detection_errors,
            "plugin": obs.plugin,
        })),
    });
    redactor.redact(&mut value);
    value
}

fn text_report(snapshot: &ControlState, redactor: &Redactor) -> serde_json::Result<String> {
    let mut t = String::new();
    let system = &snapshot.system;
    _ = writeln!(t, "WaveSprig {} diagnostics", env!("CARGO_PKG_VERSION"));
    _ = writeln!(
        t,
        "Audio protection: {}",
        match system.audio_process_protected {
            Some(true) => "on (Windows default; loads only Microsoft-signed DLLs)",
            Some(false) => "off (DisableProtectedAudioDG = 1)",
            None => "unknown",
        }
    );
    if !system.protection_blocks.is_empty() {
        let blocks: Vec<String> = system
            .protection_blocks
            .iter()
            .map(ToString::to_string)
            .collect();
        _ = writeln!(t, "Can't turn audio protection on: {}", blocks.join("; "));
    }
    _ = writeln!(
        t,
        "Embedded APO signature: {}",
        match system.apo_signature {
            Some(signature) => describe(signature)?,
            None => "unknown".into(),
        }
    );
    let component = describe(system.component)?;
    match system.registered.as_slice() {
        [] => _ = writeln!(t, "Component: {component}"),
        paths => _ = writeln!(t, "Component: {} ({component})", paths.join(", ")),
    }
    if !system.install_refused.is_empty() {
        let reasons: Vec<String> = system
            .install_refused
            .iter()
            .map(describe)
            .collect::<Result<_, _>>()?;
        _ = writeln!(t, "Install refused: {}", reasons.join("; "));
    }
    if let Some(pending) = system.pending {
        _ = writeln!(t, "Pending transaction: {}", describe(pending)?);
    }
    for error in &snapshot.inventory_errors {
        _ = writeln!(t, "Inventory error: {error}");
    }
    for e in snapshot.endpoints.iter() {
        _ = writeln!(t);
        let name = match (e.state, e.name.as_str()) {
            (None, _) => "(not listed)",
            (Some(_), "") => "(unnamed)",
            (Some(_), name) => name,
        };
        let default = if e.is_default { " (default)" } else { "" };
        _ = writeln!(t, "Endpoint {} {name}{default}", e.id);
        if let Some(f) = e.format {
            _ = writeln!(
                t,
                "  Format: {} Hz, {} channels, mask 0x{:x}",
                f.sample_rate(),
                f.channels(),
                f.mask().bits()
            );
        }
        let chain: Vec<String> = e.chain.pre_mix().iter().map(effect_label).collect();
        _ = writeln!(
            t,
            "  {}: {}",
            if e.chain.modern() { "SFX" } else { "LFX" },
            if chain.is_empty() {
                "(none)".into()
            } else {
                chain.join(" → ")
            }
        );
        _ = writeln!(t, "  Deployment: {}", describe(&e.deployment)?);
        _ = writeln!(t, "  Health: {}", describe(health_json(&e.health))?);
        if let Some(h) = &e.hub {
            _ = writeln!(
                t,
                "  Hub: {} streams ({} receiving), {} opened, {} rejected, {} failures",
                h.streams, h.receiving, h.streams_opened, h.streams_rejected, h.failures
            );
            if let Some(f) = h.last_failure {
                _ = writeln!(
                    t,
                    "  Last failure: {} (code {}, HRESULT 0x{:08X})",
                    failure_id(f.code),
                    f.code.to_raw(),
                    f.hresult.cast_unsigned()
                );
            }
        }
    }
    if let Some(obs) = &snapshot.obs {
        _ = writeln!(t);
        _ = writeln!(t, "OBS: {} installs detected", obs.installs.len());
        for i in &obs.installs {
            _ = writeln!(
                t,
                "  {} {} {}",
                describe(i.source)?,
                version(i).as_deref().unwrap_or("(unknown version)"),
                i.path.display()
            );
        }
        _ = writeln!(
            t,
            "  Plugin: {}",
            match obs.plugin {
                PluginState::NotInstalled => "not installed",
                PluginState::Outdated => "update needed",
                PluginState::Current => "up to date",
            }
        );
    }
    Ok(redactor.apply(&t))
}

pub(crate) fn export(snapshot: &ControlState, dir: &Path) -> Result<ReportView, PortError> {
    let redactor = Redactor::from_env();
    let report_error = |e| PortError::other(format!("serialize diagnostics: {e}"));
    let text = text_report(snapshot, &redactor).map_err(report_error)?;
    let json =
        serde_json::to_string_pretty(&json_report(snapshot, &redactor)).map_err(report_error)?;
    let dir = crate::create_output_dir(dir)
        .map_err(|e| io_error(format_args!("create {}", dir.display()), &e))?;
    let text_path = dir.join("wavesprig-diagnostics.txt");
    let json_path = dir.join("wavesprig-diagnostics.json");
    for (path, content) in [(&text_path, &text), (&json_path, &json)] {
        std::fs::write(path, content)
            .map_err(|e| io_error(format_args!("write {}", path.display()), &e))?;
    }
    Ok(ReportView {
        text_path,
        json_path,
        text,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use wavesprig_core::{EndpointId, EndpointState};
    use wavesprig_deploy::ProtectionBlock;

    use super::*;
    use crate::model::{
        Action, Deployment, EffectChain, ObsView, SettingsView, SystemStatus, Task, TaskOutcome,
        TaskState,
    };

    #[test]
    fn redacts_profile_user_and_account_sids() {
        let r = Redactor::new(Some(r"C:\Users\Alice"), Some("Alice"));
        for (user, text, expected) in [
            ("Alice", "İ Alice \u{212A}", "İ <user> \u{212A}"),
            ("Kara", "\u{212A}ara", "<user>"),
            ("ΝΙΚΟΣ", "Νικος, νικοσ", "<user>, <user>"),
            ("İpek", "i\u{307}pek", "<user>"),
            ("Strauß", "STRAUSS!", "<user>!"),
        ] {
            assert_eq!(Redactor::new(None, Some(user)).apply(text), expected);
        }
        let text = r"c:\users\ALICE\Music by alice; S-1-5-21-111-222-333-1001, S-1-5-18, S-1-12-1-4-5-6-7.";
        assert_eq!(
            r.apply(text),
            r"%USERPROFILE%\Music by <user>; <SID>, S-1-5-18, <SID>."
        );
    }

    #[test]
    fn json_accepts_unpaired_surrogates_in_paths() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;

        let snapshot = ControlState {
            settings: Arc::new(SettingsView {
                path: OsString::from_wide(&[0xd800]).into(),
                ..SettingsView::default()
            }),
            ..ControlState::default()
        };
        let json = json_report(&snapshot, &Redactor::new(None, None));
        assert_eq!(json["settings"]["path"], "\u{fffd}");
    }

    #[test]
    fn repeated_exports_preserve_both_files_of_the_previous_report() {
        let dir = tempfile::tempdir().unwrap();
        let export = || export(&ControlState::default(), dir.path()).unwrap();
        let first = export();
        let second = export();
        for (a, b) in [
            (first.text_path, second.text_path),
            (first.json_path, second.json_path),
        ] {
            assert_ne!(a, b);
            assert!(a.is_file() && b.is_file());
        }
    }

    #[test]
    fn reports_contain_no_identifying_text() {
        let endpoint = Endpoint {
            id: EndpointId::from_u128(0x42),
            name: "Alice's Headphones".into(),
            device: "USB Audio".into(),
            state: Some(EndpointState::Active),
            is_default: true,
            format: None,
            chain: EffectChain {
                store_present: true,
                stream: vec![Effect {
                    clsid: "{79E72D0C-041A-58F1-A4B7-38F708F9C1BC}".into(),
                    name: Some("WaveSprig Tap hosting Vendor SFX".into()),
                    role: EffectRole::Host {
                        hosted: Box::new(Effect {
                            clsid: "{12345678-9ABC-4DEF-8123-456789ABCDEF}".into(),
                            name: Some("Vendor SFX".into()),
                            role: EffectRole::Foreign,
                        }),
                    },
                }],
                ..EffectChain::default()
            },
            deployment: Deployment::Enabled,
            health: Health::Waiting,
            hub: None,
        };
        let snapshot = ControlState {
            endpoints: Arc::from([endpoint]),
            task: Some(Task {
                action: Action::Recover,
                state: TaskState::Finished(TaskOutcome::LaunchFailed {
                    error: PortError::other(r"start C:\Users\Alice\wavesprig.exe"),
                }),
            }),
            settings: Arc::new(SettingsView {
                path: r"C:\Users\Alice\AppData\Roaming\WaveSprig\settings.json".into(),
                ..SettingsView::default()
            }),
            system: SystemStatus {
                protection_blocks: vec![ProtectionBlock::NotRestarted],
                ..SystemStatus::default()
            },
            obs: Some(Arc::new(ObsView {
                plugin: PluginState::Outdated,
                ..ObsView::default()
            })),
            ..ControlState::default()
        };
        let r = Redactor::new(Some(r"C:\Users\Alice"), Some("Alice"));
        let text = text_report(&snapshot, &r).unwrap();
        let json = json_report(&snapshot, &r);
        let json_text = json.to_string();
        for report in [&text, &json_text] {
            assert!(!report.to_lowercase().contains("alice"), "{report}");
        }
        assert!(text.contains("SFX: WaveSprig hosting Vendor SFX"), "{text}");
        assert_eq!(
            json["endpoints"][0]["chain"]["sfx"][0]["hosts"],
            "{12345678-9ABC-4DEF-8123-456789ABCDEF}"
        );
        assert_eq!(json["endpoints"][0]["health"]["kind"], "waiting");
        assert_eq!(json["endpoints"][0]["state"], "active");
        assert!(json_text.contains("%USERPROFILE%"));
        assert_eq!(
            json["system"]["protection_blocks"][0]["kind"],
            "not_restarted"
        );
        assert_eq!(json["obs"]["plugin"], "outdated");
        assert_eq!(json["last_task"]["state"]["kind"], "launch_failed");
    }
}
