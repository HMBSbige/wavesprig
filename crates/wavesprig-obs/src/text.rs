//! OBS 音源名称、属性选项和状态说明，跟随宿主语言。

use std::collections::BTreeSet;
use std::ffi::CString;
use std::sync::{LazyLock, PoisonError, RwLock};
use std::time::Duration;

use i18n_embed_fl::fl;
use rust_embed::RustEmbed;
use wavesprig_core::{App, EndpointState, StreamFormat};
use wavesprig_i18n::{FluentLanguageLoader, Language};
use wavesprig_identify::CaptureMode;
use wavesprig_messages::Messages;
use wavesprig_session::{
    AttributionStatus, Candidates, ConfirmedBy, EndpointChoice, Phase, RunningApp,
};
use wavesprig_settings::VolumeFollow;
use wavesprig_win::EndpointInfo;

use crate::cstring;
use crate::scene::{self, DEFAULT_DEVICE, ScopeProblem};
use crate::status::Status;

#[derive(RustEmbed)]
#[folder = "i18n"]
struct Localizations;

pub(crate) struct Texts {
    pub loader: FluentLanguageLoader,
    pub messages: Messages,
    pub source_name: CString,
    pub module_description: CString,
}

/// 每种语言只建一次且从不释放：交给 OBS 的 C 字符串在切换语言后仍然有效。
static ENGLISH: LazyLock<Texts> = LazyLock::new(|| Texts::new(Language::English));
static SIMPLIFIED_CHINESE: LazyLock<Texts> =
    LazyLock::new(|| Texts::new(Language::SimplifiedChinese));
static CURRENT: RwLock<Option<&'static Texts>> = RwLock::new(None);

pub(crate) fn set_locale(locale: &str) {
    let texts = Texts::get(Language::negotiate([locale]));
    *CURRENT.write().unwrap_or_else(PoisonError::into_inner) = Some(texts);
}

pub(crate) fn current() -> &'static Texts {
    CURRENT
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .unwrap_or_else(|| Texts::get(Language::FALLBACK))
}

/// 按严重程度排序。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Severity {
    Normal,
    Warning,
    Error,
}

/// 下拉列表的一项：`(显示名, 设置值)`。
pub(crate) type Item = (String, String);

impl Texts {
    fn get(language: Language) -> &'static Self {
        match language {
            Language::English => &ENGLISH,
            Language::SimplifiedChinese => &SIMPLIFIED_CHINESE,
        }
    }

    fn new(language: Language) -> Self {
        let loader = wavesprig_i18n::loader(&Localizations, env!("CARGO_PKG_NAME"), language);
        Self {
            source_name: cstring(fl!(loader, "source-name")),
            module_description: cstring(fl!(loader, "module-description")),
            messages: Messages::new(language),
            loader,
        }
    }

    fn with_note(&self, name: &str, note: &str) -> String {
        fl!(self.loader, "with-note", name = name, note = note)
    }

    // 保留已选但不可用的端点，防止 OBS 自动选中默认设备。
    pub(crate) fn device_items(&self, endpoints: &[EndpointInfo], saved: &str) -> Vec<Item> {
        let mut items = vec![(
            fl!(self.loader, "default-device"),
            DEFAULT_DEVICE.to_owned(),
        )];
        let mut active: Vec<_> = endpoints
            .iter()
            .filter(|e| e.state == EndpointState::Active)
            .collect();
        active.sort_by(|a, b| a.friendly_name.cmp(&b.friendly_name));
        items.extend(
            active
                .iter()
                .map(|e| (e.friendly_name.clone(), e.id.mmdevice_id())),
        );
        if let EndpointChoice::Fixed(id) = scene::parse_device(saved)
            && !active.iter().any(|e| e.id == id)
        {
            let label = match endpoints.iter().find(|e| e.id == id) {
                Some(e) => fl!(
                    self.loader,
                    "device-with-state",
                    name = e.friendly_name.as_str(),
                    state = self.messages.endpoint_state(e.state)
                ),
                None => fl!(self.loader, "device-not-found", id = id.to_string()),
            };
            items.push((label, saved.to_owned()));
        }
        items
    }

    /// 采集模式。保存的值无法识别时另列一项，免得 OBS 把它悄悄改成第一项（全部声音）。
    pub(crate) fn mode_items(&self, saved: Option<&str>) -> Vec<Item> {
        let mut items: Vec<_> = scene::MODES
            .iter()
            .map(|(mode, value)| {
                let label = match mode {
                    CaptureMode::All => fl!(self.loader, "scope-mode-all"),
                    CaptureMode::Include => fl!(self.loader, "scope-mode-include"),
                    CaptureMode::Exclude => fl!(self.loader, "scope-mode-exclude"),
                    CaptureMode::PerStream => fl!(self.loader, "scope-mode-per-stream"),
                };
                (label, (*value).to_owned())
            })
            .collect();
        if let Some(saved) = saved.filter(|s| scene::parse_mode(s).is_none()) {
            items.push((fl!(self.loader, "scope-mode-invalid"), saved.to_owned()));
        }
        items
    }

    pub(crate) fn route_mode_items(&self) -> [Item; 2] {
        [
            (
                fl!(self.loader, "route-follow"),
                scene::ROUTE_FOLLOW.to_owned(),
            ),
            (
                fl!(self.loader, "route-custom"),
                scene::ROUTE_CUSTOM.to_owned(),
            ),
        ]
    }

    pub(crate) fn layout_items(&self) -> [Item; 3] {
        scene::LAYOUTS
            .map(|(layout, value)| (self.messages.output_layout(layout), value.to_owned()))
    }

    pub(crate) fn volume_follow_items(&self) -> [Item; 3] {
        scene::VOLUME_FOLLOWS.map(|(follow, value)| {
            let label = match follow {
                VolumeFollow::Ignore => fl!(self.loader, "follow-ignore"),
                VolumeFollow::Mute => fl!(self.loader, "follow-mute"),
                VolumeFollow::MuteAndVolume => fl!(self.loader, "follow-mute-and-volume"),
            };
            (label, value.to_owned())
        })
    }

    pub(crate) fn running_items(&self, apps: &[RunningApp], listed: &BTreeSet<App>) -> Vec<Item> {
        let mut items = vec![(fl!(self.loader, "scope-running-pick"), String::new())];
        items.extend(apps.iter().filter(|a| !listed.contains(&a.app)).map(|a| {
            let name = self.messages.app_name(&a.app);
            let label = if a.active {
                self.with_note(&name, &fl!(self.loader, "app-playing"))
            } else {
                name
            };
            (label, a.app.to_string())
        }));
        items
    }

    pub(crate) fn stream_label(
        &self,
        source: AttributionStatus<'_>,
        format: StreamFormat,
        receiving: bool,
        age: Duration,
    ) -> String {
        let m = &self.messages;
        let source = match source {
            AttributionStatus::Confirmed {
                app,
                by: ConfirmedBy::User,
            } => self.with_note(&m.app_name(app), &m.attribution_basis(source)),
            AttributionStatus::Confirmed { app, .. } | AttributionStatus::Guessed(app) => {
                self.with_note(&m.app_name(app), &m.attribution_status(source))
            }
            AttributionStatus::Unknown => m.attribution_status(source),
        };
        let format = fl!(
            self.loader,
            "stream-format",
            rate = (f64::from(format.sample_rate()) / 1000.0).to_string(),
            channels = format.channels()
        );
        let activity = if receiving {
            fl!(self.loader, "stream-receiving")
        } else {
            fl!(self.loader, "stream-idle")
        };
        let minutes = age.as_secs() / 60;
        let (hours, rest) = (minutes / 60, minutes % 60);
        let age = match minutes {
            0 => fl!(self.loader, "stream-age-new"),
            1..60 => fl!(self.loader, "stream-age-minutes", minutes = minutes),
            _ => fl!(
                self.loader,
                "stream-age-hours",
                hours = hours,
                minutes = rest
            ),
        };
        fl!(
            self.loader,
            "stream-label",
            source = source,
            format = format,
            activity = activity,
            age = age
        )
    }

    pub(crate) fn confirm_items<'a>(
        &self,
        candidates: &'a Candidates,
        guess: Option<&App>,
        confirmed: Option<&'a App>,
        others: impl IntoIterator<Item = &'a App>,
    ) -> Vec<Item> {
        let remaining = match candidates {
            Candidates::Among { apps, .. } => Some(apps),
            Candidates::Any => None,
        };
        let mut seen = BTreeSet::new();
        let apps = remaining
            .into_iter()
            .flatten()
            .chain(others)
            .chain(confirmed)
            .filter(|app| seen.insert(*app));
        let mut items = vec![(fl!(self.loader, "confirm-auto"), String::new())];
        items.extend(apps.map(|app| {
            let name = self.messages.app_name(app);
            let label = if Some(app) == guess {
                self.with_note(
                    &name,
                    &self
                        .messages
                        .attribution_status(AttributionStatus::Guessed(app)),
                )
            } else if remaining.is_some_and(|r| !r.contains(app)) {
                self.with_note(&name, &fl!(self.loader, "confirm-ruled-out"))
            } else {
                name
            };
            (label, app.to_string())
        }));
        items
    }

    pub(crate) fn status(
        &self,
        status: &Status,
        problem: Option<&ScopeProblem>,
    ) -> (String, Severity) {
        let mut severity = Severity::Normal;
        let mut lines = Vec::new();
        match status {
            Status::Idle => lines.push(fl!(self.loader, "status-idle")),
            Status::Starting => lines.push(fl!(
                self.loader,
                "status",
                phase = self.messages.phase(&Phase::Starting)
            )),
            Status::Failed(error) => {
                severity = Severity::Error;
                lines.push(fl!(
                    self.loader,
                    "status-start-failed",
                    error = error.as_str()
                ));
            }
            Status::Running(session) | Status::Stopped(session) => {
                let phase = session.phase();
                severity = match phase {
                    Phase::NoEndpoint | Phase::NotEnabled => Severity::Warning,
                    Phase::Error(_) => Severity::Error,
                    _ => Severity::Normal,
                };
                lines.push(fl!(
                    self.loader,
                    "status",
                    phase = self.messages.phase(&phase)
                ));
                if phase == Phase::NotEnabled {
                    lines.push(fl!(self.loader, "enable-hint"));
                }
                if matches!(status, Status::Stopped(_)) {
                    severity = Severity::Error;
                    lines.push(fl!(self.loader, "status-retry"));
                }
            }
        }
        let mut warn = |line| {
            lines.push(line);
            severity = severity.max(Severity::Warning);
        };
        match problem {
            Some(ScopeProblem::Mode) => warn(fl!(self.loader, "scope-invalid-mode")),
            Some(ScopeProblem::Apps { invalid, .. }) if invalid.is_empty() => {
                warn(fl!(self.loader, "scope-unreadable-apps"));
            }
            Some(ScopeProblem::Apps { invalid, blocking }) => {
                let names = self.messages.list(invalid.iter().map(String::as_str));
                warn(if *blocking {
                    fl!(self.loader, "scope-invalid-apps-blocking", names = names)
                } else {
                    fl!(self.loader, "scope-invalid-apps", names = names)
                });
            }
            None => {}
        }
        let Some(status) = status.session() else {
            return (lines.join("\n"), severity);
        };
        if status.scope.undecided != 0 {
            warn(self.messages.undecided_streams(status.scope.undecided));
        }
        for error in &status.scope.errors {
            warn(self.messages.identify_error(error));
        }
        if let Some(failure) = status.hub.and_then(|hub| hub.last_failure) {
            lines.push(fl!(
                self.loader,
                "apo-report",
                failure = self.messages.apo_failure(failure.code, failure.hresult)
            ));
        }
        if let Some(error) = &status.settings_error {
            lines.push(fl!(self.loader, "settings-error", error = error.as_str()));
        }
        if let Some(error) = &status.volume.error {
            lines.push(fl!(self.loader, "volume-error", error = error.as_str()));
        }
        if let Some(error) = &status.control_error {
            lines.push(fl!(self.loader, "control-error", error = error.as_str()));
        }
        (lines.join("\n"), severity)
    }
}

#[cfg(test)]
mod tests {
    use wavesprig_core::{AppName, ChannelMask, EndpointId};

    use super::*;

    const ACTIVE: EndpointId = EndpointId::from_u128(0x1111_1111_1111_1111_1111_1111_1111_1111);
    const UNPLUGGED: EndpointId = EndpointId::from_u128(0x2222_2222_2222_2222_2222_2222_2222_2222);
    const GONE: EndpointId = EndpointId::from_u128(0x3333_3333_3333_3333_3333_3333_3333_3333);

    fn info(id: EndpointId, name: &str, state: EndpointState) -> EndpointInfo {
        EndpointInfo {
            id,
            friendly_name: name.into(),
            device_name: String::new(),
            state,
            is_default: false,
            mix_format: None,
        }
    }

    fn app(name: &str) -> App {
        App::Process(AppName::new(name).unwrap())
    }

    fn values(items: impl IntoIterator<Item = Item>) -> Vec<String> {
        items.into_iter().map(|(_, value)| value).collect()
    }

    fn zh() -> &'static Texts {
        Texts::get(Language::SimplifiedChinese)
    }

    fn en() -> &'static Texts {
        Texts::get(Language::English)
    }

    #[test]
    fn translations_match_english() {
        wavesprig_i18n::testing::assert_consistent(&Localizations, env!("CARGO_PKG_NAME"));
    }

    #[test]
    fn device_list_keeps_unavailable_saved_device() {
        let endpoints = [
            info(UNPLUGGED, "耳机", EndpointState::Unplugged),
            info(ACTIVE, "扬声器", EndpointState::Active),
        ];
        let items_for = |saved: &str| zh().device_items(&endpoints, saved);

        let items = items_for(DEFAULT_DEVICE);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].1, "default");
        assert_eq!(items[1], ("扬声器".into(), ACTIVE.mmdevice_id()));
        assert_eq!(items_for(&ACTIVE.mmdevice_id()).len(), 2);
        let items = items_for(&UNPLUGGED.mmdevice_id());
        assert_eq!(items[2], ("耳机（未插入）".into(), UNPLUGGED.mmdevice_id()));
        let items = items_for(&GONE.mmdevice_id());
        assert_eq!(items[2], (format!("{GONE}（未找到）"), GONE.mmdevice_id()));
    }

    #[test]
    fn lists_keep_saved_values_selectable() {
        let items = zh().mode_items(Some("future"));
        assert_eq!(
            values(items),
            ["all", "include", "exclude", "perStream", "future"]
        );
        assert_eq!(values(zh().route_mode_items()), ["device", "custom"]);
        assert_eq!(values(en().layout_items()), ["stereo", "5.1", "7.1"]);
        assert_eq!(
            values(en().volume_follow_items()),
            ["ignore", "mute", "muteAndVolume"]
        );

        let running = [
            RunningApp {
                app: app("Discord.exe"),
                active: true,
            },
            RunningApp {
                app: app("game.exe"),
                active: false,
            },
            RunningApp {
                app: App::SystemSounds,
                active: false,
            },
        ];
        let items = zh().running_items(&running, &[app("GAME.EXE")].into());
        assert!(items[1].0.contains("正在播放"));
        assert_eq!(values(items), ["", "Discord.exe", "<system-sounds>"]);
    }

    #[test]
    fn stream_labels_state_the_source_plainly() {
        let format = StreamFormat::new(44_100, 2, ChannelMask::STEREO).unwrap();
        let discord = app("Discord.exe");
        let label = |status, receiving, secs| {
            zh().stream_label(status, format, receiving, Duration::from_secs(secs))
        };
        let user = AttributionStatus::Confirmed {
            app: &discord,
            by: ConfirmedBy::User,
        };
        let excluded = AttributionStatus::Confirmed {
            app: &discord,
            by: ConfirmedBy::Exclusion,
        };
        assert!(label(user, true, 5).starts_with("Discord.exe（由你确认）"));
        assert!(label(excluded, true, 5).starts_with("Discord.exe（已确认）"));
        let guessed = label(AttributionStatus::Guessed(&discord), false, 125);
        for part in ["Discord.exe", "推测", "44.1 kHz", "空闲", "2 分钟"] {
            assert!(guessed.contains(part), "{guessed}");
        }
        let unknown = label(AttributionStatus::Unknown, true, 3 * 3600 + 61);
        assert!(
            unknown.contains("正在接收") && unknown.contains("3 小时 1 分钟"),
            "{unknown}"
        );
        assert!(!unknown.contains('%') && !guessed.contains('%'));
        let english = en().stream_label(AttributionStatus::Unknown, format, true, Duration::ZERO);
        assert!(english.contains("just opened"), "{english}");
    }

    #[test]
    fn confirm_items_put_candidates_first_and_keep_every_app_selectable() {
        let (a, b, c, d) = (app("a.exe"), app("b.exe"), app("c.exe"), app("d.exe"));
        let among = |apps: &[&App]| Candidates::Among {
            apps: apps.iter().map(|&x| x.clone()).collect(),
            unidentified: false,
        };
        let others = [&c, &a, &d, &c];
        let confirmed = app("e.exe");
        let items = zh().confirm_items(&among(&[&a, &b]), Some(&b), Some(&confirmed), others);
        assert_eq!(
            items,
            [
                ("自动识别".into(), String::new()),
                ("a.exe".into(), "a.exe".into()),
                ("b.exe（推测）".into(), "b.exe".into()),
                ("c.exe（已排除）".into(), "c.exe".into()),
                ("d.exe（已排除）".into(), "d.exe".into()),
                ("e.exe（已排除）".into(), "e.exe".into()),
            ]
        );
        let sole = zh().confirm_items(&among(&[&d]), None, None, others);
        assert_eq!(values(sole), ["", "d.exe", "c.exe", "a.exe"]);
        let none = en().confirm_items(&among(&[]), None, None, [&a]);
        assert_eq!(none[1], ("a.exe (ruled out)".into(), "a.exe".into()));
        let any = zh().confirm_items(&Candidates::Any, None, Some(&a), [&c, &a]);
        assert_eq!(
            any,
            [
                ("自动识别".into(), String::new()),
                ("c.exe".into(), "c.exe".into()),
                ("a.exe".into(), "a.exe".into()),
            ]
        );
    }

    #[test]
    fn status_reports_scope_problems() {
        let (text, severity) = zh().status(&Status::Idle, None);
        assert!(text.starts_with("状态：未使用"), "{text}");
        assert_eq!(severity, Severity::Normal);

        let blocking = ScopeProblem::Apps {
            invalid: vec!["a|b".into(), "c?".into()],
            blocking: true,
        };
        let (text, severity) = zh().status(&Status::Idle, Some(&blocking));
        assert!(text.contains("a|b；c?"), "{text}");
        assert!(text.contains("不录任何声音"), "{text}");
        assert_eq!(severity, Severity::Warning);
        let (text, _) = en().status(&Status::Idle, Some(&ScopeProblem::Mode));
        assert!(text.contains("nothing is captured"), "{text}");
    }

    #[test]
    fn startup_failure_is_not_idle_and_explains_recovery() {
        let failure = Status::Failed("unsupported output sample rate 4000 Hz".into());
        assert!(failure.retryable());
        for texts in [zh(), en()] {
            let (text, severity) = texts.status(&failure, None);
            assert!(text.contains("4000 Hz"), "{text}");
            assert_eq!(severity, Severity::Error);
            assert!(!text.contains(&fl!(texts.loader, "status-idle")), "{text}");
        }
        let (text, _) = zh().status(&failure, None);
        assert!(text.contains("刷新"), "{text}");
        let (text, severity) = zh().status(&Status::Starting, None);
        assert!(!text.contains("未使用"), "{text}");
        assert_eq!(severity, Severity::Normal);
    }

    #[test]
    fn session_errors_only_offer_restart_after_capture_stops() {
        use wavesprig_session::{
            CaptureState, EngineStatus, HubState, SourceError, StopReason, StreamCounters,
        };

        let mut session = wavesprig_session::SessionStatus {
            endpoint: Some(ACTIVE),
            route: wavesprig_settings::RouteSettings::default(),
            settings_error: Some("bad settings".into()),
            deployed: None,
            engine: None,
            hub: None,
            volume: wavesprig_session::VolumeStatus {
                level: None,
                gain: 1.0,
                error: None,
            },
            scope: wavesprig_session::ScopeStatus::default(),
            capture: wavesprig_session::CaptureHealth::default(),
            control_error: None,
            pending: true,
        };
        let status = Status::from(session.clone());
        assert!(!status.retryable());
        let (text, _) = zh().status(&status, None);
        assert!(text.contains("读取设置失败，沿用上次的设置"), "{text}");
        assert!(text.contains("bad settings"), "{text}");
        assert!(
            !text.contains("启动接收失败") && !text.contains("未使用"),
            "{text}"
        );

        session.pending = false;
        session.capture.state = CaptureState::Running;
        session.engine = Some(EngineStatus {
            hub: HubState::Failed {
                reason: SourceError::Missing,
            },
            host: None,
            streams: Vec::new(),
            unselected_receiving: 0,
            totals: StreamCounters::default(),
        });
        assert!(!Status::from(session.clone()).retryable(), "断连由会话恢复");
        session.capture.stalled = true;
        assert!(
            !Status::from(session.clone()).retryable(),
            "卡住不等于已退出"
        );

        for reason in [
            StopReason::Requested,
            StopReason::Timer("timer failed".into()),
        ] {
            session.capture.state = CaptureState::Stopped(reason);
            let status = Status::from(session.clone());
            assert!(status.retryable() && status.settled());
            for texts in [zh(), en()] {
                let (text, severity) = texts.status(&status, None);
                assert_eq!(severity, Severity::Error);
                assert!(text.contains(&fl!(texts.loader, "status-retry")), "{text}");
            }
        }
    }

    /// 当前语言是进程级状态，依赖它的断言放在同一个测试里。
    #[test]
    fn locale_switches_shared_texts() {
        set_locale("zh-CN");
        let name = current().source_name.as_ptr();
        let description = current().module_description.as_ptr();
        assert!(std::ptr::eq(current(), zh()));

        set_locale("en-US");
        assert!(std::ptr::eq(current(), en()));
        assert!(zh().source_name.to_str().unwrap().contains("分流"));

        set_locale("zh");
        assert_eq!(current().source_name.as_ptr(), name);
        assert_eq!(current().module_description.as_ptr(), description);
    }
}
