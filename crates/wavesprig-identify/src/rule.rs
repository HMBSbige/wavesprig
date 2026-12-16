use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use wavesprig_core::App;

use crate::attribution::{Attribution, Candidates, Status};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CaptureMode {
    #[default]
    All,
    Include,
    Exclude,
    /// 勾选只对当前流代次有效，不随规则保存。
    PerStream,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureRule {
    pub mode: CaptureMode,
    pub apps: BTreeSet<App>,
    #[serde(default)]
    pub accept_guesses: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Include,
    Exclude,
    /// 来源未定，无法判定；不录，并提示用户确认。
    Undecided,
}

/// 按应用判定。逐流模式由调用方检查流代次，返回 `None`。
pub fn decide(rule: &CaptureRule, attribution: &Attribution) -> Option<Decision> {
    let include_listed = match rule.mode {
        CaptureMode::All => return Some(Decision::Include),
        CaptureMode::PerStream => return None,
        CaptureMode::Include => true,
        CaptureMode::Exclude => false,
    };
    let listed = match attribution.status() {
        Status::Confirmed { app, .. } => rule.apps.contains(app),
        Status::Guessed(app) if rule.accept_guesses => rule.apps.contains(app),
        _ => {
            // 空白名单一定不录；空黑名单也不能放行未知来源。
            if include_listed && rule.apps.is_empty() {
                return Some(Decision::Exclude);
            }
            let Candidates::Among {
                apps,
                unidentified: false,
            } = attribution.candidates()
            else {
                return Some(Decision::Undecided);
            };
            if apps.is_empty() {
                return Some(Decision::Undecided);
            }
            if apps.is_subset(&rule.apps) {
                true
            } else if apps.is_disjoint(&rule.apps) {
                false
            } else {
                return Some(Decision::Undecided);
            }
        }
    };
    Some(if listed == include_listed {
        Decision::Include
    } else {
        Decision::Exclude
    })
}

#[cfg(test)]
mod tests {
    use wavesprig_core::AppName;

    use super::*;

    fn app(name: &str) -> App {
        App::Process(AppName::new(name).unwrap())
    }

    fn among(names: &[&str], unidentified: bool) -> Candidates {
        Candidates::Among {
            apps: names.iter().map(|n| app(n)).collect(),
            unidentified,
        }
    }

    fn attribution(candidates: Candidates, guess: Option<&str>) -> Attribution {
        Attribution {
            candidates,
            guess: guess.map(app),
            confirmed: None,
            started: false,
        }
    }

    fn rule(mode: CaptureMode, apps: &[&str], accept_guesses: bool) -> CaptureRule {
        CaptureRule {
            mode,
            apps: apps.iter().map(|n| app(n)).collect(),
            accept_guesses,
        }
    }

    use Decision::{Exclude as E, Include as I, Undecided as U};

    #[test]
    fn follows_the_capture_scope_table() {
        let cases = [
            // (候选, 推测, 名单, 指定模式, 排除模式)
            (Candidates::Any, None, &["a"][..], U, U),
            (Candidates::Any, None, &[][..], E, U),
            (among(&["a"], false), None, &["a"][..], I, E),
            (among(&["a"], false), None, &["b"][..], E, I),
            (among(&["a", "b"], false), None, &["a", "b"][..], I, E),
            (among(&["a", "b"], false), None, &["a"][..], U, U),
            (among(&["a", "b"], false), None, &["c"][..], E, I),
            (among(&["a"], true), None, &["a"][..], U, U),
            (among(&["a"], true), None, &["b"][..], U, U),
            (among(&["a"], true), None, &[][..], E, U),
            (among(&[], true), None, &["a"][..], U, U),
            (among(&["a", "b"], false), Some("a"), &["a"][..], U, U),
            (among(&[], false), None, &["a"][..], U, U),
            (among(&[], false), None, &[][..], E, U),
        ];
        for (candidates, guess, list, include, exclude) in cases {
            let attribution = attribution(candidates, guess);
            for (mode, expected) in [
                (CaptureMode::Include, include),
                (CaptureMode::Exclude, exclude),
            ] {
                let rule = rule(mode, list, false);
                assert_eq!(
                    decide(&rule, &attribution),
                    Some(expected),
                    "{mode:?} {list:?} {attribution:?}"
                );
            }
        }
    }

    #[test]
    fn guesses_count_only_when_accepted_and_user_wins() {
        let mut a = attribution(among(&["a", "b"], true), Some("a"));
        let include = rule(CaptureMode::Include, &["a"], true);
        let exclude = rule(CaptureMode::Exclude, &["a"], true);
        assert_eq!(decide(&include, &a), Some(I));
        assert_eq!(decide(&exclude, &a), Some(E));
        a.confirmed = Some(App::SystemSounds);
        assert_eq!(decide(&include, &a), Some(E));
        assert_eq!(decide(&exclude, &a), Some(I));
        assert_eq!(decide(&rule(CaptureMode::All, &[], false), &a), Some(I));
        assert_eq!(decide(&rule(CaptureMode::PerStream, &[], false), &a), None);
    }

    #[test]
    fn json_shape_defaults_and_dedup() {
        assert_eq!(
            serde_json::to_value(CaptureRule::default()).unwrap(),
            serde_json::json!({ "mode": "all", "apps": [], "acceptGuesses": false })
        );
        let rule: CaptureRule = serde_json::from_str(
            r#"{ "mode": "perStream", "apps": ["obs64.exe", "<system-sounds>", "OBS64.EXE"], "future": 1 }"#,
        )
        .unwrap();
        assert_eq!(rule.mode, CaptureMode::PerStream);
        assert_eq!(rule.apps.len(), 2);
        assert!(rule.apps.contains(&App::SystemSounds));
        assert!(!rule.accept_guesses);
    }
}
