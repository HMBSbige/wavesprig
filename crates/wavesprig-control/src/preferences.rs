//! GUI 单独保存语言和采集范围。逐流勾选不持久化，损坏时退回逐流模式可避免误录。

use std::io::ErrorKind;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use wavesprig_deploy::ports::PortError;
use wavesprig_identify::{CaptureMode, CaptureRule};
use wavesprig_win::io_error;

pub(crate) const FILE_NAME: &str = "preferences.json";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Preferences {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) language: Option<String>,
    pub(crate) capture: CaptureRule,
}

pub(crate) fn load(path: &Path) -> Preferences {
    let closed = || CaptureRule {
        mode: CaptureMode::PerStream,
        ..Default::default()
    };
    let json = match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).ok(),
        Err(e) if e.kind() == ErrorKind::NotFound => return Preferences::default(),
        Err(_) => None,
    };
    let Some(Value::Object(mut map)) = json else {
        return Preferences {
            language: None,
            capture: closed(),
        };
    };
    Preferences {
        language: match map.remove("language") {
            Some(Value::String(tag)) if !tag.is_empty() => Some(tag),
            _ => None,
        },
        capture: match map.remove("capture") {
            Some(value @ Value::Object(_)) => {
                CaptureRule::deserialize(value).unwrap_or_else(|_| closed())
            }
            Some(_) => closed(),
            None => CaptureRule::default(),
        },
    }
}

pub(crate) fn save(path: &Path, preferences: &Preferences) -> Result<(), PortError> {
    let json = serde_json::to_vec_pretty(preferences).expect("preferences are serializable");
    wavesprig_settings::write_atomic(path, &json)
        .map_err(|e| io_error(format!("write {}", path.display()), &e))
}

#[cfg(test)]
mod tests {
    use wavesprig_core::App;

    use super::*;
    use crate::testing::TempDir;

    fn app(name: &str) -> App {
        name.parse().unwrap()
    }

    #[test]
    fn only_missing_preferences_use_the_default_scope() {
        let temp = TempDir::new("preferences");
        let path = temp.path().join(FILE_NAME);
        assert_eq!(load(&path), Preferences::default());
        std::fs::write(&path, br#"{"language":7}"#).unwrap();
        assert_eq!(load(&path), Preferences::default());
        assert_eq!(load(temp.path()).capture.mode, CaptureMode::PerStream);
        for corrupt in [
            &b"{ broken"[..],
            b"[]",
            b"\xff\xfe",
            br#"{"capture":null}"#,
            br#"{"capture":["all",[]]}"#,
            br#"{"capture":{}}"#,
            br#"{"capture":{"mode":"exclude"}}"#,
        ] {
            std::fs::write(&path, corrupt).unwrap();
            let preferences = load(&path);
            assert_eq!(preferences.language, None);
            assert_eq!(
                preferences.capture.mode,
                CaptureMode::PerStream,
                "{corrupt:?}"
            );
        }
    }

    #[test]
    fn each_item_falls_back_on_its_own() {
        let temp = TempDir::new("preferences-items");
        let path = temp.path().join(FILE_NAME);
        std::fs::write(
            &path,
            r#"{ "language": "en", "capture": { "mode": "include", "apps": ["a\\b.exe"] } }"#,
        )
        .unwrap();
        assert_eq!(
            load(&path),
            Preferences {
                language: Some("en".into()),
                capture: CaptureRule {
                    mode: CaptureMode::PerStream,
                    ..Default::default()
                }
            }
        );
        std::fs::write(
            &path,
            r#"{ "language": "", "capture": { "mode": "exclude", "apps": ["Discord.exe"] } }"#,
        )
        .unwrap();
        let loaded = load(&path);
        assert_eq!(loaded.language, None);
        assert_eq!(loaded.capture.mode, CaptureMode::Exclude);
        assert!(loaded.capture.apps.contains(&app("discord.exe")));
    }

    #[test]
    fn saved_preferences_match_json_contract() {
        let temp = TempDir::new("preferences-save");
        let path = temp.path().join("nested").join(FILE_NAME);
        let preferences = Preferences {
            language: Some("zh-CN".into()),
            capture: CaptureRule {
                mode: CaptureMode::Include,
                apps: [app("Discord.exe"), App::SystemSounds].into(),
                accept_guesses: true,
            },
        };
        save(&path, &preferences).unwrap();
        let saved = || serde_json::from_slice::<Value>(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            saved(),
            serde_json::json!({
                "language":"zh-CN",
                "capture":{"mode":"include","apps":["<system-sounds>","Discord.exe"],"acceptGuesses":true}
            })
        );
        save(&path, &Preferences::default()).unwrap();
        assert_eq!(
            saved(),
            serde_json::json!({ "capture": { "mode": "all", "apps": [], "acceptGuesses": false } })
        );
    }
}
