//! 未配置的音源和恢复默认的键使用默认值；损坏的采集范围不能扩大录入。

use std::collections::BTreeSet;

use wavesprig_core::{App, EndpointId, OutputLayout, StreamKey};
use wavesprig_identify::{CaptureMode, CaptureRule};
use wavesprig_session::{CaptureScope, EndpointChoice};
use wavesprig_settings::{LimiterSettings, RouteSettings, VolumeFollow};

/// 与 OBS 自带的输出采集同名同格式（`default` 或 MMDevice ID），
/// libobs 据此在监听设备就是被采集设备时不监听，避免回授。
pub(crate) const DEVICE: &str = "device_id";
pub(crate) const DEFAULT_DEVICE: &str = "default";

pub(crate) const SCOPE_MODE: &str = "scope_mode";
/// 应用名单：OBS 可编辑列表，数组中每项的 `value` 是一个名字。
pub(crate) const SCOPE_APPS: &str = "scope_apps";
pub(crate) const SCOPE_GUESSES: &str = "scope_guesses";
const STREAM_PREFIX: &str = "stream_";
/// 属性页的确认下拉框，值只作为默认值存在，不写进场景。
const CONFIRM_PREFIX: &str = "confirm_";

pub(crate) const ROUTE_MODE: &str = "route_mode";
pub(crate) const ROUTE_FOLLOW: &str = "device";
pub(crate) const ROUTE_CUSTOM: &str = "custom";
pub(crate) const ROUTE_LAYOUT: &str = "route_layout";
pub(crate) const ROUTE_CENTER: &str = "route_center_db";
pub(crate) const ROUTE_SURROUND: &str = "route_surround_db";
pub(crate) const ROUTE_LFE_FOLD: &str = "route_lfe_fold";
pub(crate) const ROUTE_LFE: &str = "route_lfe_db";
pub(crate) const ROUTE_GAIN: &str = "route_gain_db";
pub(crate) const ROUTE_LIMITER: &str = "route_limiter";
pub(crate) const ROUTE_CEILING: &str = "route_ceiling_db";
pub(crate) const ROUTE_LATENCY: &str = "route_latency_ms";
pub(crate) const ROUTE_FOLLOW_VOLUME: &str = "route_volume_follow";

/// LFE 未并入时，开启并入的初值（与 WaveSprig 应用一致）。
const LFE_DEFAULT_DB: f32 = -6.0;

pub(crate) const MODES: [(CaptureMode, &str); 4] = [
    (CaptureMode::All, "all"),
    (CaptureMode::Include, "include"),
    (CaptureMode::Exclude, "exclude"),
    (CaptureMode::PerStream, "perStream"),
];

pub(crate) const LAYOUTS: [(OutputLayout, &str); 3] = [
    (OutputLayout::Stereo, "stereo"),
    (OutputLayout::Surround51, "5.1"),
    (OutputLayout::Surround71, "7.1"),
];

pub(crate) const VOLUME_FOLLOWS: [(VolumeFollow, &str); 3] = [
    (VolumeFollow::Ignore, "ignore"),
    (VolumeFollow::Mute, "mute"),
    (VolumeFollow::MuteAndVolume, "muteAndVolume"),
];

#[derive(Debug)]
pub(crate) enum Value {
    Text(String),
    Number(f64),
    Integer(i64),
    Flag(bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Text,
    Number,
    Integer,
    Flag,
}

pub(crate) const ROUTE_KEYS: [(&str, Kind); 10] = [
    (ROUTE_LAYOUT, Kind::Text),
    (ROUTE_CENTER, Kind::Number),
    (ROUTE_SURROUND, Kind::Number),
    (ROUTE_LFE_FOLD, Kind::Flag),
    (ROUTE_LFE, Kind::Number),
    (ROUTE_GAIN, Kind::Number),
    (ROUTE_LIMITER, Kind::Flag),
    (ROUTE_CEILING, Kind::Number),
    (ROUTE_LATENCY, Kind::Integer),
    (ROUTE_FOLLOW_VOLUME, Kind::Text),
];

// None 表示没有用户值，不是 OBS 提供的控件默认值。
#[derive(Default)]
pub(crate) struct Raw {
    pub device: Option<String>,
    pub mode: Option<String>,
    pub apps: Vec<String>,
    /// 名单有值但不是数组。
    pub apps_unreadable: bool,
    pub guesses: Option<bool>,
    pub streams: Vec<(String, bool)>,
    pub route_mode: Option<String>,
    pub route: Vec<(&'static str, Value)>,
}

#[derive(Debug, PartialEq)]
pub(crate) struct SourceConfig {
    pub device: EndpointChoice,
    // 会话实际使用的范围。无法安全解释规则时不录入。
    pub scope: CaptureScope,
    /// 按设置理解的规则（只含有效的应用名），供属性页判断哪些流待确认。
    pub rule: CaptureRule,
    pub problem: Option<ScopeProblem>,
    /// 单独的混音设置；`None` 跟随设备设置（热加载 `settings.json`）。
    pub route: Option<RouteSettings>,
}

impl Default for SourceConfig {
    fn default() -> Self {
        parse(&Raw::default())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ScopeProblem {
    Mode,
    // 指定名单可跳过坏项；排除名单有坏项或整个名单不可读时禁止录入。
    Apps {
        invalid: Vec<String>,
        blocking: bool,
    },
}

impl ScopeProblem {
    fn blocks_capture(&self) -> bool {
        matches!(self, Self::Mode | Self::Apps { blocking: true, .. })
    }
}

pub(crate) fn parse_device(value: &str) -> EndpointChoice {
    value
        .parse::<EndpointId>()
        .map_or(EndpointChoice::Default, EndpointChoice::Fixed)
}

pub(crate) fn parse_mode(value: &str) -> Option<CaptureMode> {
    MODES.iter().find(|(_, v)| *v == value).map(|(m, _)| *m)
}

fn parse_app(entry: &str) -> Result<Option<App>, ()> {
    let entry = entry.trim();
    if entry.is_empty() {
        return Ok(None);
    }
    let name = entry
        .rsplit_once(['\\', '/'])
        .map_or(entry, |(_, name)| name);
    name.trim().parse().map(Some).map_err(drop)
}

pub(crate) fn app_to_add(entries: &[String], app: &str) -> Option<String> {
    let app = parse_app(app).ok()??;
    let listed = entries
        .iter()
        .any(|e| parse_app(e).is_ok_and(|e| e.as_ref() == Some(&app)));
    (!listed).then(|| app.to_string())
}

impl Raw {
    pub(crate) fn mode(&self) -> Option<CaptureMode> {
        self.mode
            .as_deref()
            .map_or(Some(CaptureMode::All), parse_mode)
    }
}

pub(crate) fn parse(raw: &Raw) -> SourceConfig {
    let mode = raw.mode();
    let mut apps = BTreeSet::new();
    let mut invalid = Vec::new();
    for entry in &raw.apps {
        match parse_app(entry) {
            Ok(app) => apps.extend(app),
            Err(()) => invalid.push(entry.trim().to_owned()),
        }
    }
    let rule = CaptureRule {
        mode: mode.unwrap_or(CaptureMode::PerStream),
        apps,
        accept_guesses: raw.guesses.unwrap_or(false),
    };
    let problem = match mode {
        None => Some(ScopeProblem::Mode),
        Some(CaptureMode::Include | CaptureMode::Exclude)
            if raw.apps_unreadable || !invalid.is_empty() =>
        {
            Some(ScopeProblem::Apps {
                blocking: raw.apps_unreadable || mode == Some(CaptureMode::Exclude),
                invalid,
            })
        }
        _ => None,
    };
    let scope = if problem.as_ref().is_some_and(ScopeProblem::blocks_capture) {
        CaptureScope {
            rule: CaptureRule {
                mode: CaptureMode::PerStream,
                ..Default::default()
            },
            ..Default::default()
        }
    } else {
        CaptureScope {
            streams: if rule.mode == CaptureMode::PerStream {
                picked(&raw.streams)
            } else {
                BTreeSet::new()
            },
            rule: rule.clone(),
        }
    };
    SourceConfig {
        device: raw
            .device
            .as_deref()
            .map_or(EndpointChoice::Default, parse_device),
        scope,
        rule,
        problem,
        route: parse_route(raw),
    }
}

fn picked(streams: &[(String, bool)]) -> BTreeSet<StreamKey> {
    streams
        .iter()
        .filter(|(_, on)| *on)
        .filter_map(|(name, _)| stream_of(name))
        .collect()
}

// 先收到模式切换、尚未写入混音初值时，继续跟随设备。
fn parse_route(raw: &Raw) -> Option<RouteSettings> {
    if raw.route_mode.as_deref() != Some(ROUTE_CUSTOM) || raw.route.is_empty() {
        return None;
    }
    let value = |key| raw.route.iter().find(|(k, _)| *k == key).map(|(_, v)| v);
    let number = |key| match value(key) {
        Some(Value::Number(x)) if (*x as f32).is_finite() => Some(*x as f32),
        _ => None,
    };
    let flag = |key| match value(key) {
        Some(Value::Flag(x)) => Some(*x),
        _ => None,
    };
    let text = |key| match value(key) {
        Some(Value::Text(x)) => Some(x.as_str()),
        _ => None,
    };
    let defaults = RouteSettings::default();
    let lfe_fold = flag(ROUTE_LFE_FOLD).unwrap_or(defaults.lfe_gain_db.is_some());
    let mut route = RouteSettings {
        output_layout: text(ROUTE_LAYOUT)
            .and_then(|t| LAYOUTS.iter().find(|(_, v)| *v == t))
            .map_or(defaults.output_layout, |(l, _)| *l),
        center_gain_db: number(ROUTE_CENTER).unwrap_or(defaults.center_gain_db),
        surround_gain_db: number(ROUTE_SURROUND).unwrap_or(defaults.surround_gain_db),
        lfe_gain_db: lfe_fold.then(|| number(ROUTE_LFE).unwrap_or(LFE_DEFAULT_DB)),
        output_gain_db: number(ROUTE_GAIN).unwrap_or(defaults.output_gain_db),
        limiter: LimiterSettings {
            enabled: flag(ROUTE_LIMITER).unwrap_or(defaults.limiter.enabled),
            ceiling_db: number(ROUTE_CEILING).unwrap_or(defaults.limiter.ceiling_db),
        },
        latency_ms: match value(ROUTE_LATENCY) {
            Some(Value::Integer(ms)) => u32::try_from((*ms).max(0)).unwrap_or(u32::MAX),
            _ => defaults.latency_ms,
        },
        volume_follow: text(ROUTE_FOLLOW_VOLUME)
            .and_then(|t| VOLUME_FOLLOWS.iter().find(|(_, v)| *v == t))
            .map_or(defaults.volume_follow, |(f, _)| *f),
    };
    route.normalize();
    Some(route)
}

pub(crate) fn route_values(route: &RouteSettings) -> [(&'static str, Value); 10] {
    [
        (ROUTE_LAYOUT, text_of(&LAYOUTS, &route.output_layout)),
        (ROUTE_CENTER, Value::Number(route.center_gain_db.into())),
        (ROUTE_SURROUND, Value::Number(route.surround_gain_db.into())),
        (ROUTE_LFE_FOLD, Value::Flag(route.lfe_gain_db.is_some())),
        (
            ROUTE_LFE,
            Value::Number(route.lfe_gain_db.unwrap_or(LFE_DEFAULT_DB).into()),
        ),
        (ROUTE_GAIN, Value::Number(route.output_gain_db.into())),
        (ROUTE_LIMITER, Value::Flag(route.limiter.enabled)),
        (
            ROUTE_CEILING,
            Value::Number(route.limiter.ceiling_db.into()),
        ),
        (ROUTE_LATENCY, Value::Integer(route.latency_ms.into())),
        (
            ROUTE_FOLLOW_VOLUME,
            text_of(&VOLUME_FOLLOWS, &route.volume_follow),
        ),
    ]
}

#[expect(
    clippy::expect_used,
    reason = "LAYOUTS 与 VOLUME_FOLLOWS 分别覆盖对应枚举的所有变体"
)]
fn text_of<T: PartialEq>(table: &[(T, &str)], item: &T) -> Value {
    let (_, text) = table
        .iter()
        .find(|(x, _)| x == item)
        .expect("every variant has a value");
    Value::Text((*text).to_owned())
}

pub(crate) fn stream_name(key: StreamKey) -> String {
    format!("{STREAM_PREFIX}{key}")
}

pub(crate) fn confirm_name(key: StreamKey) -> String {
    format!("{CONFIRM_PREFIX}{key}")
}

pub(crate) fn is_stream_name(name: &str) -> bool {
    name.starts_with(STREAM_PREFIX)
}

pub(crate) fn is_confirm_name(name: &str) -> bool {
    name.starts_with(CONFIRM_PREFIX)
}

fn stream_of(name: &str) -> Option<StreamKey> {
    name.strip_prefix(STREAM_PREFIX)?.parse().ok()
}

pub(crate) fn confirmed_stream_of(name: &str) -> Option<StreamKey> {
    name.strip_prefix(CONFIRM_PREFIX)?.parse().ok()
}

// 流标识含打开时刻，结束的流不会复用同一标识。
pub(crate) fn stale_stream(name: &str, on: bool, live: &[StreamKey]) -> bool {
    !on || stream_of(name).is_none_or(|key| !live.contains(&key))
}

pub(crate) fn scope_summary(config: &SourceConfig) -> String {
    if let Some(problem) = &config.problem {
        let what = match problem {
            ScopeProblem::Mode => "unrecognized mode".to_owned(),
            ScopeProblem::Apps { invalid, .. } if invalid.is_empty() => {
                "unreadable app list".to_owned()
            }
            ScopeProblem::Apps { invalid, .. } => format!("{} invalid app names", invalid.len()),
        };
        if problem.blocks_capture() {
            return format!("{what}, capturing nothing");
        }
        return format!("{} ({what} ignored)", rule_summary(config));
    }
    rule_summary(config)
}

fn rule_summary(config: &SourceConfig) -> String {
    let rule = &config.rule;
    let apps = || {
        let names: Vec<_> = rule.apps.iter().map(ToString::to_string).collect();
        let guesses = if rule.accept_guesses { "on" } else { "off" };
        format!("[{}], guesses {guesses}", names.join(", "))
    };
    match rule.mode {
        CaptureMode::All => "all".to_owned(),
        CaptureMode::Include => format!("only {}", apps()),
        CaptureMode::Exclude => format!("all except {}", apps()),
        CaptureMode::PerStream => {
            let keys: Vec<_> = config
                .scope
                .streams
                .iter()
                .map(ToString::to_string)
                .collect();
            format!("{} selected streams ({})", keys.len(), keys.join(", "))
        }
    }
}

#[cfg(not(test))]
pub(crate) fn mix_summary(route: Option<&RouteSettings>) -> String {
    let Some(r) = route else {
        return "device settings".to_owned();
    };
    let lfe = r
        .lfe_gain_db
        .map_or_else(|| "off".to_owned(), |db| format!("{db} dB"));
    let limiter = if r.limiter.enabled {
        format!("{} dB", r.limiter.ceiling_db)
    } else {
        "off".to_owned()
    };
    format!(
        "own settings: {:?}, center {} dB, surround {} dB, LFE {lfe}, gain {} dB, limiter {limiter}, \
         latency {} ms, volume follow {:?}",
        r.output_layout,
        r.center_gain_db,
        r.surround_gain_db,
        r.output_gain_db,
        r.latency_ms,
        r.volume_follow
    )
}

#[cfg(test)]
mod tests {
    use wavesprig_core::{AppName, ProcessIdentity, Qpc};

    use super::*;

    const ID: EndpointId = EndpointId::from_u128(0x1111_1111_1111_1111_1111_1111_1111_1111);

    fn key(slot: usize) -> StreamKey {
        StreamKey {
            slot,
            generation: 1,
            owner: ProcessIdentity {
                pid: 42,
                created: 7,
            },
            opened: Qpc::from_ticks(1000 + slot as u64),
        }
    }

    fn app(name: &str) -> App {
        App::Process(AppName::new(name).unwrap())
    }

    fn raw(mode: &str, apps: &[&str]) -> Raw {
        Raw {
            mode: Some(mode.to_owned()),
            apps: apps.iter().map(|&a| a.to_owned()).collect(),
            ..Raw::default()
        }
    }

    fn records_nothing(config: &SourceConfig) {
        assert_eq!(config.scope.rule.mode, CaptureMode::PerStream, "{config:?}");
        assert!(config.scope.streams.is_empty(), "{config:?}");
    }

    #[test]
    fn unconfigured_source_captures_all_and_follows_device_mix() {
        let config = parse(&Raw {
            device: Some(ID.mmdevice_id()),
            ..Raw::default()
        });
        assert_eq!(config.device, EndpointChoice::Fixed(ID));
        assert_eq!(config.scope, CaptureScope::default());
        assert_eq!(config.problem, None);
        assert_eq!(config.route, None);
        assert_eq!(parse(&Raw::default()).device, EndpointChoice::Default);
        assert_eq!(parse_device("garbage"), EndpointChoice::Default);
        assert_eq!(parse_device(DEFAULT_DEVICE), EndpointChoice::Default);
    }

    #[test]
    fn modes_assemble_scopes() {
        let config = parse(&Raw {
            guesses: Some(true),
            ..raw("include", &["Discord.exe", "game.exe"])
        });
        assert_eq!(config.scope.rule.mode, CaptureMode::Include);
        assert_eq!(
            config.scope.rule.apps,
            [app("discord.exe"), app("GAME.EXE")].into()
        );
        assert!(config.scope.rule.accept_guesses);
        assert_eq!(config.scope.rule, config.rule);

        let config = parse(&raw("exclude", &["<system-sounds>"]));
        assert_eq!(config.scope.rule.mode, CaptureMode::Exclude);
        assert_eq!(config.scope.rule.apps, [App::SystemSounds].into());
        assert!(!config.scope.rule.accept_guesses);

        let streams = vec![
            (stream_name(key(1)), true),
            (stream_name(key(2)), false),
            ("stream_garbage".to_owned(), true),
        ];
        let config = parse(&Raw {
            streams: streams.clone(),
            ..raw("perStream", &["a.exe"])
        });
        assert_eq!(config.scope.streams, [key(1)].into());
        assert_eq!(config.scope.rule.apps, [app("a.exe")].into());
        let config = parse(&Raw {
            streams,
            ..raw("all", &[])
        });
        assert_eq!(config.scope, CaptureScope::default());
    }

    #[test]
    fn app_entries_are_trimmed_case_folded_and_validated() {
        assert_eq!(parse_app("  Game.exe \t"), Ok(Some(app("game.exe"))));
        assert_eq!(
            parse_app(r"C:\Program Files\Discord\Discord.exe"),
            Ok(Some(app("discord.exe")))
        );
        assert_eq!(parse_app("dir/x.exe"), Ok(Some(app("x.exe"))));
        assert_eq!(parse_app("<system-sounds>"), Ok(Some(App::SystemSounds)));
        assert_eq!(parse_app("   "), Ok(None));
        for bad in [
            "a|b.exe",
            "what?.exe",
            "x\u{1}.exe",
            r"C:\dir\",
            "<SYSTEM-SOUNDS>",
        ] {
            assert_eq!(parse_app(bad), Err(()), "{bad:?}");
        }

        let config = parse(&raw("include", &["a.exe", "A.EXE ", " ", "b|c", "x.exe"]));
        assert_eq!(config.scope.rule.apps, [app("a.exe"), app("x.exe")].into());
        assert_eq!(
            config.problem,
            Some(ScopeProblem::Apps {
                invalid: vec!["b|c".into()],
                blocking: false
            })
        );

        assert_eq!(app_to_add(&["A.exe".into()], " a.EXE"), None);
        assert_eq!(app_to_add(&["A.exe".into()], "b.exe"), Some("b.exe".into()));
        assert_eq!(
            app_to_add(&[], "<system-sounds>"),
            Some("<system-sounds>".into())
        );
        assert_eq!(app_to_add(&[], ""), None);
        assert_eq!(app_to_add(&[], "a?b"), None);
    }

    #[test]
    fn damaged_settings_never_widen_the_scope() {
        for mode in ["future", "", "ALL"] {
            let config = parse(&raw(mode, &["a.exe"]));
            records_nothing(&config);
            assert_eq!(config.problem, Some(ScopeProblem::Mode));
        }
        let config = parse(&raw("exclude", &["a.exe", "b?c"]));
        records_nothing(&config);
        assert!(matches!(
            config.problem,
            Some(ScopeProblem::Apps { blocking: true, .. })
        ));
        let unreadable = |mode| {
            parse(&Raw {
                apps_unreadable: true,
                ..raw(mode, &[])
            })
        };
        for mode in ["include", "exclude"] {
            let config = unreadable(mode);
            records_nothing(&config);
            assert_eq!(
                config.problem,
                Some(ScopeProblem::Apps {
                    invalid: vec![],
                    blocking: true
                })
            );
        }
        assert_eq!(unreadable("all").scope, CaptureScope::default());
        assert_eq!(parse(&raw("all", &["b?c"])).problem, None);
    }

    #[test]
    fn route_follows_the_device_until_values_exist() {
        let custom = |route: Vec<(&'static str, Value)>| Raw {
            route_mode: Some(ROUTE_CUSTOM.into()),
            route,
            ..Raw::default()
        };
        assert_eq!(parse(&custom(Vec::new())).route, None);
        assert_eq!(
            parse(&Raw {
                route_mode: Some("bogus".into()),
                ..custom(route_values(&RouteSettings::default()).into())
            })
            .route,
            None
        );

        let route = RouteSettings {
            output_layout: OutputLayout::Surround51,
            center_gain_db: -6.0,
            surround_gain_db: -9.0,
            lfe_gain_db: Some(-12.0),
            output_gain_db: 3.5,
            limiter: LimiterSettings {
                enabled: false,
                ceiling_db: -2.0,
            },
            latency_ms: 120,
            volume_follow: VolumeFollow::MuteAndVolume,
        };
        assert_eq!(
            parse(&custom(route_values(&route).into())).route,
            Some(route)
        );
        let defaults = RouteSettings::default();
        assert_eq!(
            parse(&custom(route_values(&defaults).into())).route,
            Some(defaults)
        );

        let config = parse(&custom(vec![
            (ROUTE_GAIN, Value::Number(99.0)),
            (ROUTE_LATENCY, Value::Integer(-5)),
            (ROUTE_LAYOUT, Value::Text("9.1".into())),
            (ROUTE_CENTER, Value::Number(f64::NAN)),
            (ROUTE_LFE_FOLD, Value::Flag(true)),
            (ROUTE_FOLLOW_VOLUME, Value::Number(1.0)),
        ]));
        let route = config.route.unwrap();
        assert_eq!(route.output_gain_db, 24.0);
        assert_eq!(route.latency_ms, 10);
        assert_eq!(route.output_layout, OutputLayout::Stereo);
        assert_eq!(route.center_gain_db, defaults.center_gain_db);
        assert_eq!(route.lfe_gain_db, Some(-6.0));
        assert_eq!(route.volume_follow, VolumeFollow::Ignore);
    }

    #[test]
    fn stale_stream_selections_are_found() {
        let live = [key(1), key(2)];
        assert!(!stale_stream(&stream_name(key(1)), true, &live));
        assert!(stale_stream(&stream_name(key(2)), false, &live));
        assert!(stale_stream(&stream_name(key(3)), true, &live));
        assert!(stale_stream("stream_1-2", true, &live));
        assert_eq!(stream_of(&stream_name(key(4))), Some(key(4)));
        assert_eq!(confirmed_stream_of(&confirm_name(key(4))), Some(key(4)));
        assert_eq!(stream_of(&confirm_name(key(4))), None);
        assert!(is_stream_name("stream_x") && is_confirm_name("confirm_x"));
    }

    #[test]
    fn saved_names_are_stable() {
        assert_eq!(
            [DEVICE, SCOPE_MODE, SCOPE_APPS, SCOPE_GUESSES, ROUTE_MODE],
            [
                "device_id",
                "scope_mode",
                "scope_apps",
                "scope_guesses",
                "route_mode"
            ]
        );
        assert_eq!(
            MODES.map(|(_, v)| v),
            ["all", "include", "exclude", "perStream"]
        );
        assert_eq!(stream_name(key(1)), "stream_1-1-42-7-1001");
        // 读取按表中的类型取值，须与写入的值一致。
        let written = route_values(&RouteSettings::default());
        for ((key, kind), (name, value)) in ROUTE_KEYS.iter().zip(&written) {
            assert_eq!(key, name);
            let kind_of = match value {
                Value::Text(_) => Kind::Text,
                Value::Number(_) => Kind::Number,
                Value::Integer(_) => Kind::Integer,
                Value::Flag(_) => Kind::Flag,
            };
            assert_eq!(*kind, kind_of, "{key}");
        }
    }

    #[test]
    fn summaries_name_only_executables() {
        let config = parse(&raw("include", &[r"C:\private\game.exe"]));
        let log = scope_summary(&config);
        assert!(
            log.contains("game.exe") && !log.contains("private"),
            "{log}"
        );
        for config in [
            parse(&raw("exclude", &["a.exe", "secret|text"])),
            parse(&raw("secret", &[])),
        ] {
            let log = scope_summary(&config);
            assert!(
                !log.contains("secret") && log.contains("capturing nothing"),
                "{log}"
            );
        }
    }
}
