#![cfg(test)]

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use eframe::egui::{self, Key, Role, Theme};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use wavesprig_app::view::{self, Page, Tab, UiState, theme};
use wavesprig_app::{Language, Locale};
use wavesprig_control::*;
use wavesprig_core::{ProcessIdentity, Qpc};
use wavesprig_deploy::helper::{Action as HelperAction, InstallInfo};
use wavesprig_deploy::{Command as DeployCommand, Outcome, Report, RetainReason, Retained, Status};

const SPEAKERS: EndpointId = EndpointId::from_u128(0x0a00_0000_0000_4000_8000_0000_0000_0010);
const HEADSET: EndpointId = EndpointId::from_u128(0x0a00_0000_0000_4000_8000_0000_0000_0001);
const HDMI: EndpointId = EndpointId::from_u128(0x0a00_0000_0000_4000_8000_0000_0000_0002);
const DAC: EndpointId = EndpointId::from_u128(0x0a00_0000_0000_4000_8000_0000_0000_0003);
const BT: EndpointId = EndpointId::from_u128(0x0a00_0000_0000_4000_8000_0000_0000_0004);
const MONITOR: EndpointId = EndpointId::from_u128(0x0a00_0000_0000_4000_8000_0000_0000_0005);

fn effect(name: &str, clsid: &str) -> Effect {
    Effect {
        clsid: clsid.into(),
        name: Some(name.into()),
        role: EffectRole::Foreign,
    }
}

fn tap() -> Effect {
    Effect {
        clsid: "{CC6E6DB1-09D1-4C3F-A9BF-DD5F3889BCD0}".into(),
        name: Some("WaveSprig Tap".into()),
        role: EffectRole::Tap,
    }
}

fn hosting(hosted: Effect) -> Effect {
    let clsid = wavesprig_deploy::parse_clsid(&hosted.clsid).unwrap();
    Effect {
        clsid: wavesprig_deploy::format_clsid(wavesprig_deploy::proxy_clsid(clsid)),
        name: Some(format!("WaveSprig Tap hosting {}", hosted.display_name())),
        role: EffectRole::Host {
            hosted: Box::new(hosted),
        },
    }
}

const SPEAKER_SFX: &str = "{EEEE0021-0000-4000-8000-000000000021}";
const HDMI_LFX: &str = "{EEEE0023-0000-4000-8000-000000000023}";

fn speaker_sfx() -> Effect {
    effect("Speaker Effects Component", SPEAKER_SFX)
}

fn stereo(rate: u32) -> Option<StreamFormat> {
    StreamFormat::new(rate, 2, ChannelMask::STEREO).ok()
}

fn endpoint(
    id: EndpointId,
    name: &str,
    device: &str,
    deployment: Deployment,
    health: Health,
    stream: Vec<Effect>,
) -> Endpoint {
    Endpoint {
        id,
        name: name.into(),
        device: device.into(),
        state: Some(EndpointState::Active),
        is_default: false,
        format: stereo(48_000),
        chain: EffectChain {
            store_present: true,
            stream,
            ..EffectChain::default()
        },
        deployment,
        health,
        hub: None,
    }
}

fn endpoints() -> Vec<Endpoint> {
    let enabled = Deployment::Enabled;
    let ready = Deployment::Ready;
    let unsupported = Deployment::Unsupported {
        reasons: vec![Reason::NoEffectStore],
    };
    let mut speakers = endpoint(
        SPEAKERS,
        "扬声器 (Onboard Audio)",
        "Onboard Audio",
        enabled.clone(),
        Health::Receiving { streams: 2 },
        vec![hosting(speaker_sfx())],
    );
    speakers.is_default = true;
    // PID 1 也写了基础 CLSID；有新式效果时系统忽略它，界面也不显示。
    speakers.chain.lfx = Some(tap());
    speakers.chain.mode = vec![effect(
        "Speaker Mode Effects",
        "{EEEE0022-0000-4000-8000-000000000022}",
    )];
    speakers.hub = Some(HubView {
        host_pid: Some(4120),
        streams: 3,
        receiving: 2,
        streams_opened: 17,
        streams_rejected: 0,
        failures: 0,
        last_failure: None,
    });
    let headset = endpoint(
        HEADSET,
        "耳机 (Gaming Headset)",
        "Gaming Headset",
        ready.clone(),
        Health::NotEnabled { deployment: ready },
        vec![effect(
            "Virtual Surround",
            "{EEEE0001-0000-4000-8000-000000000001}",
        )],
    );
    let mut hdmi = endpoint(
        HDMI,
        "显示器 (HDMI Audio)",
        "HDMI Audio",
        enabled.clone(),
        Health::Waiting,
        Vec::new(),
    );
    hdmi.chain.lfx = Some(hosting(effect("HDMI Audio Enhancements", HDMI_LFX)));
    hdmi.chain.gfx = Some(effect(
        "HDMI Room Correction",
        "{EEEE0024-0000-4000-8000-000000000024}",
    ));
    let dac = endpoint(
        DAC,
        "扬声器 (USB DAC)",
        "USB Audio DAC",
        Deployment::Overridden,
        Health::Overridden,
        vec![speaker_sfx()],
    );
    let mut bypassed = endpoint(
        MONITOR,
        "监听音箱 (USB Audio Interface)",
        "USB Audio Interface",
        enabled,
        Health::Bypassed { hub_present: false },
        vec![tap()],
    );
    bypassed.format = StreamFormat::new(44_100, 6, ChannelMask::SURROUND_5_1_SIDE).ok();
    let mut bt = endpoint(
        BT,
        "耳机 (Bluetooth Headphones)",
        "Bluetooth Headphones Stereo",
        unsupported,
        Health::Unavailable {
            state: Some(EndpointState::Unplugged),
            deployed: false,
        },
        Vec::new(),
    );
    bt.state = Some(EndpointState::Unplugged);
    vec![speakers, headset, hdmi, dac, bypassed, bt]
}

fn snapshot() -> Snapshot {
    let mut settings = Settings::default();
    settings.endpoints.insert(
        SPEAKERS,
        RouteSettings {
            output_gain_db: -2.0,
            ..RouteSettings::default()
        },
    );
    Snapshot {
        endpoints: Arc::from(endpoints()),
        loading: false,
        inventory_errors: Vec::new(),
        system: SystemStatus {
            audio_process_protected: Some(true),
            protection_blocks: Vec::new(),
            apo_signature: Some(SignatureStatus::Microsoft),
            registered: vec![r"C:\Program Files\WaveSprig\apo\3f9a1c\wavesprig_apo.dll".into()],
            component: ComponentStatus::Current,
            install_refused: Vec::new(),
            pending: None,
        },
        task: None,
        monitor: None,
        recording: None,
        recordings_dir: r"C:\Users\用户\Music\WaveSprig".into(),
        settings: Arc::new(SettingsView {
            path: r"C:\Users\用户\AppData\Roaming\WaveSprig\settings.json".into(),
            current: settings,
            dirty: true,
            problem: None,
            changed_on_disk: false,
        }),
        obs: Arc::new(ObsView {
            installs: vec![
                ObsInstall {
                    source: ObsSource::Installer,
                    path: r"C:\Program Files\obs-studio".into(),
                    version: Some([33, 1, 2, 0]),
                    running: true,
                },
                ObsInstall {
                    source: ObsSource::Steam,
                    path: r"D:\SteamLibrary\steamapps\common\OBS Studio".into(),
                    version: Some([33, 0, 1, 0]),
                    running: false,
                },
            ],
            detection_errors: Vec::new(),
            plugin_dir: r"C:\ProgramData\obs-studio\plugins\wavesprig".into(),
            plugin: PluginState::Outdated,
            last_result: None,
        }),
        report: None,
        language: None,
        capture: CaptureView::default(),
        update: UpdateView {
            auto_check: true,
            state: UpdateState::UpToDate,
        },
        preferences_error: None,
    }
}

fn release() -> Release {
    Release {
        version: Version([0, 2, 0]),
        size: 9_000_000,
        ..Release::default()
    }
}

fn updating(state: UpdateState) -> Snapshot {
    let mut snapshot = snapshot();
    snapshot.update.state = state;
    snapshot
}

fn finished(action: Action, endpoint: Option<EndpointId>, output: Output) -> Task {
    Task {
        action,
        endpoint,
        state: TaskState::Finished(TaskOutcome::Report(Box::new(output))),
    }
}

fn output(command: HelperAction, exit: Exit, report: Report) -> Output {
    Output {
        command,
        exit,
        pid: 1,
        finished_at: 1,
        error: None,
        report: Some(report),
        install: None,
        service: None,
        notes: Vec::new(),
    }
}

fn uninstall(retained: bool) -> Task {
    let report = Report {
        operation: DeployCommand::Uninstall,
        endpoint: None,
        recovered: None,
        result: Status::Succeeded {
            outcome: Outcome::Uninstalled {
                endpoints: vec![SPEAKERS],
                retained: retained.then(|| Retained {
                    server_paths: vec![
                        r"C:\Program Files\WaveSprig\apo\3f9a1c\wavesprig_apo.dll".into(),
                    ],
                    reasons: vec![RetainReason::NotRestarted],
                }),
            },
            changed: true,
        },
    };
    let exit = if retained {
        Exit::RestartRequired
    } else {
        Exit::Success
    };
    let output = output(HelperAction::Uninstall, exit, report);
    finished(Action::Uninstall, None, output)
}

fn enabled() -> Task {
    let report = Report {
        operation: DeployCommand::Enable,
        endpoint: Some(HEADSET),
        recovered: None,
        result: Status::Succeeded {
            outcome: Outcome::Enabled,
            changed: true,
        },
    };
    let mut output = output(HelperAction::Enable, Exit::Success, report);
    output.install = Some(InstallInfo {
        path: r"C:\Program Files\WaveSprig\apo\3f9a1c\wavesprig_apo.dll".into(),
        hash: "3f9a1c".into(),
        reused: false,
        signature: SignatureStatus::Microsoft,
        audio_process_protected: true,
    });
    finished(Action::Enable, Some(HEADSET), output)
}

fn unprotected(blocks: Vec<ProtectionBlock>) -> Snapshot {
    let mut snapshot = snapshot();
    snapshot.system.audio_process_protected = Some(false);
    snapshot.system.protection_blocks = blocks;
    snapshot
}

fn blocked() -> Vec<ProtectionBlock> {
    vec![
        ProtectionBlock::Deployed {
            endpoints: vec![SPEAKERS],
        },
        ProtectionBlock::NotRestarted,
    ]
}

fn protected() -> Snapshot {
    let mut snapshot = snapshot();
    let endpoints = Arc::make_mut(&mut snapshot.endpoints);
    endpoints[0].health = Health::ProtectionRestored;
    let rejected = Deployment::Unsupported {
        reasons: vec![Reason::SignatureRejected {
            signature: SignatureStatus::Unsigned,
        }],
    };
    endpoints[1].deployment = rejected.clone();
    endpoints[1].health = Health::NotEnabled {
        deployment: rejected,
    };
    snapshot.system.apo_signature = Some(SignatureStatus::Unsigned);
    snapshot
}

fn stream_key(slot: usize) -> StreamKey {
    StreamKey {
        slot,
        generation: 3,
        owner: ProcessIdentity {
            pid: 4120,
            created: 7,
        },
        opened: Qpc::from_ticks(1_000 + slot as u64),
    }
}

fn app(name: &str) -> App {
    name.parse().unwrap()
}

fn running(name: &str, active: bool) -> RunningApp {
    RunningApp {
        app: app(name),
        active,
    }
}

fn row(slot: usize, rate: u32, channels: usize, source: Source, level: f32) -> StreamRow {
    StreamRow {
        key: stream_key(slot),
        format: StreamFormat::new(rate, channels, ChannelMask::default_for(channels)).unwrap(),
        receiving: true,
        dormant: false,
        level,
        source,
        candidates: Vec::new(),
        capture: StreamCapture::Recorded,
        stats: Some(StreamStats {
            state: StreamState::Receiving,
            drift_ppm: 3.2 - slot as f64 * 5.0,
            buffered: 0.032,
            counters: Counters {
                gaps: 1,
                lost_frames: 480,
                ..Counters::default()
            },
        }),
    }
}

fn streams() -> Vec<StreamRow> {
    let mut guessed = row(3, 44_100, 6, Source::Guessed(app("Spotify.exe")), 0.3);
    guessed.candidates = vec![app("Spotify.exe"), app("chrome.exe")];
    let mut unknown = row(5, 48_000, 2, Source::Unknown, 0.05);
    unknown.candidates = vec![app("chrome.exe"), app("msedge.exe")];
    let mut idle = row(
        7,
        48_000,
        2,
        Source::Confirmed {
            app: App::SystemSounds,
            by: ConfirmedBy::Exclusion,
        },
        0.0,
    );
    idle.receiving = false;
    idle.dormant = true;
    vec![
        row(
            0,
            48_000,
            2,
            Source::Confirmed {
                app: app("Discord.exe"),
                by: ConfirmedBy::User,
            },
            0.6,
        ),
        guessed,
        unknown,
        idle,
    ]
}

fn live() -> Live {
    Live {
        link: LinkState::Receiving,
        streams: streams(),
        apps: vec![
            running("Discord.exe", true),
            running("Spotify.exe", true),
            running("chrome.exe", false),
            running("msedge.exe", true),
        ],
        undecided: 0,
        identify_errors: Vec::new(),
        layout: OutputLayout::Stereo,
        levels: vec![
            Level {
                peak: 0.71,
                rms: 0.22,
            },
            Level {
                peak: 0.995,
                rms: 0.31,
            },
        ],
        totals: Counters {
            gaps: 1,
            lost_frames: 480,
            overruns: 0,
            reanchors: 2,
            late_frames: 0,
        },
        recording: Some(RecordingProgress {
            duration: Duration::from_secs(754),
            bytes: 278_000_000,
            gaps: 1,
        }),
    }
}

/// 与真实应用相同：视图直接占满窗口，不经 kittest 的默认面板边距。
struct State {
    snapshot: Snapshot,
    live: Live,
    ui: UiState,
    locale: Locale,
    out: Vec<Command>,
}

impl eframe::App for State {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        view::show(
            ui,
            &self.snapshot,
            &self.live,
            &mut self.ui,
            &mut self.locale,
            &mut self.out,
        );
    }
}

/// 默认窗口，以及最小窗口在 150% 缩放下。
const SIZES: [(&str, egui::Vec2, f32); 2] = [
    ("", egui::vec2(1100.0, 720.0), 1.0),
    ("-min150", egui::vec2(900.0, 600.0), 1.5),
];

fn locale(language: Language) -> Locale {
    Locale::new(Some(language), Language::English)
}

fn harness(snapshot: Snapshot, ui: UiState) -> Harness<'static, State> {
    let (_, size, pixels_per_point) = SIZES[0];
    sized_harness(
        snapshot,
        ui,
        Theme::Light,
        locale(Language::SimplifiedChinese),
        size,
        pixels_per_point,
    )
}

fn sized_harness(
    snapshot: Snapshot,
    ui: UiState,
    theme: Theme,
    locale: Locale,
    size: egui::Vec2,
    pixels_per_point: f32,
) -> Harness<'static, State> {
    Harness::builder()
        .with_size(size)
        .with_pixels_per_point(pixels_per_point)
        .with_theme(theme)
        .with_max_steps(16)
        .wgpu()
        .build_eframe(|cc| {
            theme::install(&cc.egui_ctx);
            State {
                snapshot,
                live: live(),
                ui,
                locale,
                out: Vec::new(),
            }
        })
}

fn ui_state(selected: EndpointId, page: Page) -> UiState {
    UiState {
        selected: Some(selected),
        page,
        ..UiState::default()
    }
}

fn click(h: &mut Harness<'_, State>, label: &str) {
    h.get_by_label(label).click();
    h.run_steps(2);
}

fn take(harness: &mut Harness<'_, State>) -> Vec<Command> {
    std::mem::take(&mut harness.state_mut().out)
}

#[test]
fn select_endpoint_enable_and_confirm_restart() {
    let mut h = harness(snapshot(), UiState::default());
    h.run_steps(3);
    assert_eq!(h.state().ui.selected, Some(SPEAKERS));
    click(&mut h, "耳机 (Gaming Headset)");
    assert_eq!(h.state().ui.selected, Some(HEADSET));
    click(&mut h, "启用");
    assert_eq!(
        take(&mut h),
        [Command::Run {
            action: Action::Enable,
            endpoint: Some(HEADSET)
        }]
    );

    h.state_mut().ui.selected = Some(MONITOR);
    h.run_steps(2);
    h.get_by_label("重启音频服务…").click();
    h.run_steps(3);
    assert!(take(&mut h).is_empty(), "重启音频服务须先确认");
    assert!(h.query_by_label_contains("声音会中断几秒").is_some());
    click(&mut h, "取消");
    assert_eq!(h.state().ui.confirm, None);

    h.get_by_label("重启音频服务…").click();
    h.run_steps(3);
    click(&mut h, "确认重启音频服务");
    assert_eq!(
        take(&mut h),
        [Command::Run {
            action: Action::RestartAudio,
            endpoint: None
        }]
    );
}

#[test]
fn busy_task_disables_deployment_buttons() {
    let mut snapshot = snapshot();
    snapshot.task = Some(Task {
        action: Action::Enable,
        endpoint: Some(HEADSET),
        state: TaskState::Running {
            step: TaskStep::WaitingForApproval,
        },
    });
    let mut h = harness(snapshot, ui_state(HEADSET, Page::Endpoint(Tab::Overview)));
    h.run_steps(3);
    assert!(h.query_by_label_contains("等待管理员授权").is_some());
    click(&mut h, "启用");
    assert!(take(&mut h).is_empty());
}

#[test]
fn finished_task_offers_follow_up_and_dismiss() {
    let mut snapshot = snapshot();
    snapshot.task = Some(uninstall(true));
    let mut h = harness(snapshot, ui_state(SPEAKERS, Page::Recovery));
    h.run_steps(3);
    assert!(
        h.query_by_label_contains("重启音频服务后再次卸载")
            .is_some()
    );
    h.get_by_label("重启音频服务并完成卸载").click();
    h.run_steps(3);
    assert_eq!(h.state().ui.confirm, Some(Action::FinishUninstall));
    click(&mut h, "确认重启音频服务并完成卸载");
    click(&mut h, "关闭");
    assert_eq!(
        take(&mut h),
        [
            Command::Run {
                action: Action::FinishUninstall,
                endpoint: None
            },
            Command::DismissTask
        ]
    );
}

#[test]
fn chain_shows_each_effect_once_by_name() {
    let mut snapshot = snapshot();
    let endpoints = Arc::make_mut(&mut snapshot.endpoints);
    let unnamed = "{7E5A0000-0000-4000-8000-000000000001}";
    endpoints[0].chain.endpoint = vec![Effect {
        clsid: unnamed.into(),
        name: None,
        role: EffectRole::Foreign,
    }];
    let mut h = harness(snapshot, ui_state(SPEAKERS, Page::Endpoint(Tab::Overview)));
    h.run_steps(3);
    assert!(
        h.query_by_label("1. WaveSprig（托管 Speaker Effects Component）")
            .is_some()
    );
    assert!(h.query_by_label_contains(SPEAKER_SFX).is_none());
    assert!(h.query_by_label_contains("WaveSprig Tap").is_none());
    let path = format!(
        "应用 → WaveSprig → Speaker Effects Component → 混音 → Speaker Mode Effects → \
         {unnamed} → 设备"
    );
    assert!(h.query_by_label(&path).is_some());
    assert!(h.query_by_label(&format!("1. {unnamed}")).is_some());
    assert_eq!(h.query_all_by_label_contains(unnamed).count(), 2);
    assert_eq!(h.query_all_by_label_contains("1. WaveSprig").count(), 1);
    assert!(h.query_by_label("本地效果 LFX").is_none());
    assert!(
        h.query_by_label("混音前第 1 位（分流点在所有既有音效之前）")
            .is_some()
    );

    h.state_mut().ui.selected = Some(HDMI);
    h.run_steps(3);
    assert!(
        h.query_by_label(
            "应用 → WaveSprig → HDMI Audio Enhancements → 混音 → HDMI Room Correction → 设备"
        )
        .is_some()
    );
    assert!(h.query_by_label("本地效果 LFX").is_some());
    assert!(h.query_by_label("全局效果 GFX").is_some());
    assert!(h.query_by_label("流效果 SFX").is_none());
    assert!(
        h.query_by_label("1. WaveSprig（托管 HDMI Audio Enhancements）")
            .is_some()
    );
    assert!(h.query_by_label("1. HDMI Room Correction").is_some());
    assert!(
        h.query_by_label("混音前第 1 位（分流点在所有既有音效之前）")
            .is_some()
    );
}

#[test]
fn unnamed_endpoints_are_not_called_unlisted() {
    let l = Locale::new(
        Some(Language::SimplifiedChinese),
        Language::SimplifiedChinese,
    );
    let mut e = endpoint(
        BT,
        "",
        "Bluetooth Headphones Stereo",
        Deployment::Enabled,
        Health::Waiting,
        Vec::new(),
    );
    assert_eq!(l.endpoint_name(&e), "Bluetooth Headphones Stereo");
    e.device.clear();
    assert_eq!(l.endpoint_name(&e), "（无名称的播放端点）");
    e.state = None;
    assert_eq!(l.endpoint_name(&e), "（系统未列出的端点）");
}

#[test]
fn healthy_endpoint_offers_only_disable() {
    let mut h = harness(
        snapshot(),
        ui_state(SPEAKERS, Page::Endpoint(Tab::Overview)),
    );
    h.run_steps(3);
    assert!(h.query_by_label("修复").is_none());
    assert!(h.query_by_label("重新启用").is_none());
    click(&mut h, "停用");
    assert_eq!(
        take(&mut h),
        [Command::Run {
            action: Action::Disable,
            endpoint: Some(SPEAKERS)
        }]
    );

    h.state_mut().ui.selected = Some(DAC);
    h.run_steps(2);
    click(&mut h, "重新启用");
    assert_eq!(
        take(&mut h),
        [Command::Run {
            action: Action::Repair,
            endpoint: Some(DAC)
        }]
    );
}

#[test]
fn component_update_is_offered_only_when_content_differs() {
    let mut h = harness(
        snapshot(),
        ui_state(SPEAKERS, Page::Endpoint(Tab::Overview)),
    );
    h.run_steps(3);
    assert!(h.query_by_label_contains("有新版本组件").is_none());

    let mut outdated = snapshot();
    outdated.system.component = ComponentStatus::Outdated;
    let mut h = harness(outdated, ui_state(SPEAKERS, Page::Endpoint(Tab::Overview)));
    h.run_steps(3);
    assert!(h.query_by_label_contains("有新版本组件").is_some());
    click(&mut h, "更新组件");
    assert_eq!(
        take(&mut h),
        [Command::Run {
            action: Action::UpdateComponent,
            endpoint: None
        }]
    );
}

#[test]
fn tabs_monitor_and_recording_commands() {
    let mut h = harness(
        snapshot(),
        ui_state(SPEAKERS, Page::Endpoint(Tab::Overview)),
    );
    h.run_steps(3);
    click(&mut h, "监测");
    assert_eq!(h.state().ui.page, Page::Endpoint(Tab::Monitor));
    click(&mut h, "开始监测");
    assert_eq!(take(&mut h), [Command::StartMonitor(SPEAKERS)]);

    click(&mut h, "录制混音");
    h.get_by_label("开始录音").scroll_to_me();
    // 等滚动动画结束，按钮停在可见位置。
    h.run_steps(10);
    click(&mut h, "开始录音");
    let commands = take(&mut h);
    assert!(
        commands.contains(&Command::StartRecording {
            endpoint: SPEAKERS,
            mix: true,
            raw: false
        }),
        "{commands:?}"
    );
    click(&mut h, "保存");
    assert_eq!(take(&mut h), [Command::SaveSettings]);

    h.key_press(Key::F5);
    h.run_steps(1);
    assert_eq!(take(&mut h), [Command::Refresh]);
}

#[test]
fn obs_and_recovery_pages() {
    let mut h = harness(snapshot(), ui_state(SPEAKERS, Page::Obs));
    h.run_steps(3);
    assert!(h.query_by_label_contains("OBS 正在运行").is_some());
    click(&mut h, "更新插件");
    assert_eq!(take(&mut h), [Command::InstallObsPlugin]);

    click(&mut h, "诊断与恢复");
    assert!(h.query_by_label("内嵌 APO").is_some());
    assert!(h.query_by_label("微软签名").is_some());
    h.get_by_label("卸载 WaveSprig…").click();
    h.run_steps(3);
    assert!(
        h.query_by_label_contains("需要再重启一次音频服务")
            .is_some()
    );
    h.key_press(Key::Escape);
    h.run_steps(3);
    assert_eq!(h.state().ui.confirm, None);
    assert!(take(&mut h).is_empty());
    click(&mut h, "导出诊断报告");
    assert_eq!(take(&mut h), [Command::ExportDiagnostics]);
}

#[test]
fn new_version_is_highlighted_and_installed_on_request() {
    let mut h = harness(snapshot(), ui_state(SPEAKERS, Page::Update));
    h.run_steps(3);
    assert!(h.query_by_label("已是最新版本").is_some());
    assert!(h.query_by_label("更新并重启").is_none());
    click(&mut h, "立即检查");
    click(&mut h, "自动检查更新");
    assert_eq!(
        take(&mut h),
        [Command::CheckForUpdates, Command::SetAutoUpdateCheck(false)]
    );

    let available = updating(UpdateState::Available(release()));
    let mut h = harness(
        available.clone(),
        ui_state(SPEAKERS, Page::Endpoint(Tab::Overview)),
    );
    h.run_steps(3);
    click(&mut h, "可更新到 0.2.0");
    assert_eq!(h.state().ui.page, Page::Update);
    click(&mut h, "查看更新内容");
    click(&mut h, "更新并重启");
    assert_eq!(
        take(&mut h),
        [Command::OpenReleasePage, Command::InstallUpdate]
    );

    let mut recording = available;
    recording.recording = Some(Recording {
        endpoint: SPEAKERS,
        state: RecordingState::Recording,
    });
    h.state_mut().snapshot = recording;
    h.run_steps(2);
    assert!(h.query_by_label("正在录音，停止后才能更新。").is_some());
    click(&mut h, "更新并重启");
    assert!(take(&mut h).is_empty());
}

#[test]
fn update_in_progress_blocks_recording_and_deployment() {
    let downloading = updating(UpdateState::Downloading {
        release: release(),
        received: 3_000_000,
    });
    let mut h = harness(downloading, ui_state(SPEAKERS, Page::Update));
    h.run_steps(3);
    click(&mut h, "立即检查");
    click(&mut h, "取消");
    assert_eq!(take(&mut h), [Command::CancelUpdate]);

    h.state_mut().ui = ui_state(HEADSET, Page::Endpoint(Tab::Overview));
    h.run_steps(2);
    click(&mut h, "启用");
    click(&mut h, "录制混音");
    h.get_by_label("开始录音").scroll_to_me();
    h.run_steps(10);
    click(&mut h, "开始录音");
    assert!(take(&mut h).is_empty());
}

#[test]
fn update_failures_explain_what_to_do() {
    let failed = |error| {
        updating(UpdateState::InstallFailed {
            release: release(),
            error,
        })
    };
    let read_only = failed(UpdateError::NotWritable {
        dir: r"C:\Program Files\WaveSprig".into(),
    });
    let mut h = harness(read_only, ui_state(SPEAKERS, Page::Update));
    h.run_steps(3);
    assert!(
        h.query_by_label_contains(r"无法写入 C:\Program Files\WaveSprig")
            .is_some()
    );
    click(&mut h, "打开下载页");
    click(&mut h, "重试");
    assert_eq!(
        take(&mut h),
        [Command::OpenReleasePage, Command::InstallUpdate]
    );

    h.state_mut().snapshot = failed(UpdateError::Download(PortError::other("timed out")));
    h.run_steps(2);
    assert!(h.query_by_label_contains("timed out").is_none());
    h.get_by_label_contains("下载失败").hover();
    h.run_steps(10);
    assert!(h.query_by_label_contains("timed out").is_some());

    h.state_mut().snapshot = failed(UpdateError::NotRestored {
        backup: r"D:\wavesprig.exe.replaced".into(),
        error: PortError::other("rename"),
    });
    h.run_steps(2);
    assert!(
        h.query_by_label_contains(r"D:\wavesprig.exe.replaced")
            .is_some()
    );
    click(&mut h, "立即检查");
    click(&mut h, "重试");
    assert_eq!(take(&mut h), [Command::InstallUpdate]);
}

#[test]
fn settings_edits_and_corrupt_file() {
    let mut corrupt = snapshot();
    corrupt.settings = Arc::new(SettingsView {
        problem: Some(SettingsProblem::Corrupt("expected value at line 1".into())),
        dirty: false,
        ..(*corrupt.settings).clone()
    });
    let mut h = harness(corrupt, ui_state(SPEAKERS, Page::Endpoint(Tab::Recording)));
    h.run_steps(3);
    click(&mut h, "重置设置（备份原文件）");
    assert_eq!(take(&mut h), [Command::ResetSettings]);
    click(&mut h, "恢复默认");
    assert_eq!(
        take(&mut h),
        [Command::EditRoute {
            endpoint: SPEAKERS,
            route: RouteSettings::default()
        }]
    );
}

#[test]
fn audio_protection_toggle_on_the_maintenance_page() {
    let mut unknown = snapshot();
    unknown.system.audio_process_protected = None;
    let mut h = harness(unknown, ui_state(SPEAKERS, Page::Recovery));
    h.run_steps(3);
    assert!(h.query_by_label("音频保护：未知").is_some());
    assert!(h.query_by_label("开启音频保护").is_none());
    assert!(h.query_by_label("关闭音频保护…").is_none());

    let mut h = harness(snapshot(), ui_state(SPEAKERS, Page::Recovery));
    h.run_steps(3);
    assert!(
        h.query_by_label("音频保护：已开启（Windows 默认）")
            .is_some()
    );
    assert_eq!(h.query_all_by_label_contains("音频保护：").count(), 1);
    assert!(h.query_by_label_contains("音频引擎进程").is_none());
    h.get_by_label("关闭音频保护…").click();
    h.run_steps(3);
    assert!(take(&mut h).is_empty(), "关闭须先确认");
    assert!(
        h.query_by_label_contains("对整台电脑生效：音频引擎不再只加载带微软签名的组件")
            .is_some()
    );
    assert!(
        h.query_by_label_contains("部分受版权保护的内容可能无法播放")
            .is_some()
    );
    assert!(h.query_by_label_contains("端点：").is_none(), "不针对端点");
    click(&mut h, "确认关闭音频保护");
    assert_eq!(
        take(&mut h),
        [Command::Run {
            action: Action::UnprotectAudio,
            endpoint: None
        }]
    );

    let mut h = harness(unprotected(Vec::new()), ui_state(SPEAKERS, Page::Recovery));
    h.run_steps(3);
    assert!(h.query_by_label("音频保护：已关闭").is_some());
    assert!(
        h.query_by_label_contains("依赖关闭保护的其他未签名音频软件会停止工作")
            .is_some()
    );
    assert!(h.query_by_label_contains("不能开启").is_none());
    click(&mut h, "开启音频保护");
    assert_eq!(
        take(&mut h),
        [Command::Run {
            action: Action::ProtectAudio,
            endpoint: None
        }]
    );

    let mut h = harness(unprotected(blocked()), ui_state(SPEAKERS, Page::Recovery));
    h.run_steps(3);
    assert!(
        h.query_by_label("· 不能开启：仍有 1 个播放端点启用了 WaveSprig，需要先停用")
            .is_some()
    );
    assert!(h.query_by_label_contains("需要先重启音频服务").is_some());
    click(&mut h, "开启音频保护");
    assert!(take(&mut h).is_empty(), "不满足前提时不可用");
}

#[test]
fn audio_protection_on_the_overview() {
    let mut h = harness(
        protected(),
        ui_state(HEADSET, Page::Endpoint(Tab::Overview)),
    );
    h.run_steps(3);
    assert!(
        h.query_all_by_label_contains("Windows 的音频保护只允许加载带微软签名的组件")
            .next()
            .is_some()
    );
    click(&mut h, "前往诊断与恢复");
    assert_eq!(h.state().ui.page, Page::Recovery);

    h.state_mut().ui.page = Page::Endpoint(Tab::Overview);
    h.state_mut().ui.selected = Some(SPEAKERS);
    h.run_steps(2);
    assert!(h.query_by_label("前往诊断与恢复").is_none());
    assert!(
        h.query_by_label_contains("音频服务下次重启后 WaveSprig 会加载失败")
            .is_some()
    );
    click(&mut h, "停用");
    assert_eq!(
        take(&mut h),
        [Command::Run {
            action: Action::Disable,
            endpoint: Some(SPEAKERS)
        }]
    );
    h.get_by_label("关闭音频保护…").click();
    h.run_steps(3);
    assert_eq!(h.state().ui.confirm, Some(Action::UnprotectAudio));
}

#[test]
fn finished_uninstall_mentions_audio_protection() {
    let hint = "音频保护仍处于关闭状态，可以在“诊断与恢复”中重新开启。";
    let mut done = unprotected(Vec::new());
    done.task = Some(uninstall(false));
    let mut h = harness(done.clone(), ui_state(SPEAKERS, Page::Recovery));
    h.run_steps(3);
    assert!(h.query_by_label(hint).is_some());

    done.system.audio_process_protected = Some(true);
    let mut h = harness(done, ui_state(SPEAKERS, Page::Recovery));
    h.run_steps(3);
    assert!(h.query_by_label(hint).is_none());

    let mut retained = unprotected(Vec::new());
    retained.task = Some(uninstall(true));
    let mut h = harness(retained, ui_state(SPEAKERS, Page::Recovery));
    h.run_steps(3);
    assert!(h.query_by_label(hint).is_none(), "推迟的卸载不提示");
}

fn monitor_info() -> Monitor {
    Monitor {
        endpoint: SPEAKERS,
        error: None,
        preview_support: PreviewSupport::Supported,
        preview: None,
        confirm_error: None,
    }
}

fn monitoring() -> Snapshot {
    let mut snapshot = snapshot();
    snapshot.monitor = Some(monitor_info());
    snapshot
}

fn monitor_page() -> UiState {
    ui_state(SPEAKERS, Page::Endpoint(Tab::Monitor))
}

fn tall_harness(snapshot: Snapshot) -> Harness<'static, State> {
    sized_harness(
        snapshot,
        monitor_page(),
        Theme::Light,
        locale(Language::SimplifiedChinese),
        egui::vec2(1100.0, 1600.0),
        1.0,
    )
}

fn with_rule(mut snapshot: Snapshot, mode: CaptureMode, apps: &[&str]) -> Snapshot {
    snapshot.capture.rule = CaptureRule {
        mode,
        apps: apps.iter().map(|n| app(n)).collect(),
        accept_guesses: false,
    };
    snapshot
}

fn include_live() -> Live {
    let mut live = live();
    live.streams[1].capture = StreamCapture::Undecided;
    live.streams[2].capture = StreamCapture::Undecided;
    live.streams[3].capture = StreamCapture::OutOfScope;
    let mut silent = row(9, 48_000, 2, Source::Unknown, 0.0);
    silent.capture = StreamCapture::Silent;
    live.streams.insert(3, silent);
    for row in &mut live.streams[1..] {
        row.stats = None;
    }
    live.undecided = 2;
    live.link = LinkState::Receiving;
    live
}

fn include_settled_live() -> Live {
    let mut live = live();
    live.streams.truncate(1);
    let mut chrome = row(
        2,
        48_000,
        2,
        Source::Confirmed {
            app: app("chrome.exe"),
            by: ConfirmedBy::Exclusion,
        },
        0.2,
    );
    chrome.capture = StreamCapture::OutOfScope;
    chrome.stats = None;
    live.streams.push(chrome);
    live
}

fn crowded_live() -> Live {
    let mut live = live();
    let sources = streams();
    live.streams = (0..64)
        .map(|slot| {
            let mut row = sources[slot % 3].clone();
            row.key = stream_key(slot);
            row.level = (slot % 7) as f32 / 7.0;
            row.receiving = slot < 48;
            row.dormant = slot >= 48;
            row
        })
        .collect();
    live
}

#[test]
fn monitor_lists_idle_streams_as_idle() {
    let mut h = tall_harness(monitoring());
    let live = &mut h.state_mut().live;
    live.link = LinkState::Idle;
    for row in &mut live.streams {
        row.receiving = true;
    }
    live.streams[1].receiving = false;
    h.run_steps(3);
    let count = |h: &Harness<'_, State>, text| h.query_all_by_label_contains(text).count();
    assert_eq!((count(&h, "接收中"), count(&h, "空闲")), (3, 1));
    assert!(h.query_by_label_contains("已连接，等待播放").is_some());

    for row in &mut h.state_mut().live.streams {
        row.receiving = false;
    }
    h.state_mut().live.link = LinkState::OutOfScope;
    h.run_steps(2);
    assert_eq!((count(&h, "接收中"), count(&h, "空闲")), (0, 4));
    assert!(h.query_by_label("正在播放的声音都不在采集范围内").is_some());
}

#[test]
fn stream_list_ends_right_after_the_last_row() {
    let gap = |rows: usize| {
        let mut h = tall_harness(monitoring());
        h.state_mut().live.streams.truncate(rows);
        h.run_steps(3);
        let last = h.query_all_by_label("试听").last().unwrap().rect();
        h.get_by_label("详细统计").rect().top() - last.bottom()
    };
    assert_eq!(gap(1), gap(4));
}

#[test]
fn stream_rows_show_sources_and_confirm_them() {
    let mut h = tall_harness(monitoring());
    h.run_steps(3);
    let count = |h: &Harness<'_, State>, text| h.query_all_by_label(text).count();
    assert_eq!(
        [count(&h, "已确认"), count(&h, "推测"), count(&h, "未知")],
        [2, 1, 1]
    );
    assert!(h.query_by_label("可能是 chrome.exe、msedge.exe").is_some());
    assert!(h.query_by_label("系统提示音").is_some());
    assert_eq!(h.query_all_by_label("已录入").count(), 4);
    assert!(h.query_by_label_contains("对本程序和 OBS 都生效").is_some());

    h.get_all_by_label("确认来源").nth(1).unwrap().click();
    h.run_steps(3);
    assert!(h.query_by_label("Spotify.exe（推测）").is_some());
    assert!(h.query_by_label("清除确认，恢复自动识别").is_none());
    h.get_by_role_and_label(Role::Button, "msedge.exe").click();
    h.run_steps(3);
    assert_eq!(
        take(&mut h),
        [Command::ConfirmSource {
            stream: stream_key(3),
            app: Some(app("msedge.exe"))
        }]
    );

    h.get_all_by_label("确认来源").next().unwrap().click();
    h.run_steps(3);
    h.get_by_label("清除确认，恢复自动识别").click();
    h.run_steps(3);
    assert_eq!(
        take(&mut h),
        [Command::ConfirmSource {
            stream: stream_key(0),
            app: None
        }]
    );

    h.state_mut().snapshot.monitor = Some(Monitor {
        confirm_error: Some(ConfirmFailure::Ended),
        ..monitor_info()
    });
    h.run_steps(2);
    assert!(h.query_by_label("这条流已结束，无法确认。").is_some());
}

#[test]
fn preview_buttons() {
    let mut playing = monitoring();
    playing.monitor = Some(Monitor {
        preview: Some(Preview {
            stream: stream_key(3),
            state: PreviewState::Playing,
        }),
        ..monitor_info()
    });
    let mut h = tall_harness(playing);
    h.run_steps(3);
    assert_eq!(h.query_all_by_label("试听").count(), 3);
    click(&mut h, "停止");
    assert_eq!(take(&mut h), [Command::Preview(None)]);
    h.get_all_by_label("试听").next().unwrap().click();
    h.run_steps(2);
    assert_eq!(take(&mut h), [Command::Preview(Some(stream_key(0)))]);

    let error = PortError::other("the device was removed");
    h.state_mut().snapshot.monitor = Some(Monitor {
        preview: Some(Preview {
            stream: stream_key(3),
            state: PreviewState::Failed(error),
        }),
        ..monitor_info()
    });
    h.run_steps(2);
    assert!(
        h.query_by_label("试听失败：the device was removed")
            .is_some()
    );

    h.state_mut().snapshot.monitor = Some(Monitor {
        preview_support: PreviewSupport::Unsupported,
        ..monitor_info()
    });
    h.run_steps(2);
    assert!(h.query_by_label_contains("不支持 RAW 播放").is_some());
    h.get_all_by_label("试听").next().unwrap().click();
    h.run_steps(2);
    assert!(take(&mut h).is_empty(), "禁用的试听按钮不应发出命令");
}

#[test]
fn capture_scope_edits_are_sent_immediately() {
    let mut h = tall_harness(monitoring());
    h.run_steps(3);
    assert!(h.query_by_label_contains("不需要识别来源").is_some());
    click(&mut h, "模式");
    click(&mut h, "指定应用");
    let include = |apps: &[&str], accept_guesses| {
        Command::SetCaptureRule(CaptureRule {
            mode: CaptureMode::Include,
            apps: apps.iter().map(|n| app(n)).collect(),
            accept_guesses,
        })
    };
    assert_eq!(take(&mut h), [include(&[], false)]);

    h.state_mut().snapshot = with_rule(monitoring(), CaptureMode::Include, &[]);
    h.run_steps(2);
    assert!(h.query_by_label("名单为空，不会录入任何声音。").is_some());

    let saved = ["Discord.exe", "obs64.exe"];
    h.state_mut().snapshot = with_rule(monitoring(), CaptureMode::Include, &saved);
    h.run_steps(2);
    assert!(
        h.query_by_role_and_label(Role::CheckBox, "obs64.exe")
            .is_some()
    );
    assert_eq!(h.query_all_by_label("未运行").count(), 1);
    assert_eq!(h.query_all_by_label("● 正在发声").count(), 3);
    h.get_by_role_and_label(Role::CheckBox, "Spotify.exe")
        .click();
    h.run_steps(2);
    assert_eq!(
        take(&mut h),
        [include(&["Discord.exe", "obs64.exe", "Spotify.exe"], false)]
    );
    h.get_by_role_and_label(Role::CheckBox, "obs64.exe").click();
    h.run_steps(2);
    assert_eq!(take(&mut h), [include(&["Discord.exe"], false)]);

    let input = h.get_by_role(Role::TextInput);
    input.focus();
    h.run_steps(1);
    h.get_by_role(Role::TextInput)
        .type_text(r"C:\Games\game.exe");
    h.run_steps(1);
    click(&mut h, "添加");
    assert!(take(&mut h).is_empty());
    assert!(h.query_by_label_contains("不能含路径").is_some());
    h.get_by_role(Role::TextInput).focus();
    h.run_steps(1);
    h.key_press_modifiers(egui::Modifiers::COMMAND, Key::A);
    h.get_by_role(Role::TextInput).type_text("Game.exe");
    h.run_steps(1);
    click(&mut h, "添加");
    assert_eq!(
        take(&mut h),
        [include(&[saved[0], saved[1], "Game.exe"], false)]
    );
    assert!(h.query_by_label_contains("不能含路径").is_none());

    h.get_by_role_and_label(Role::CheckBox, "采用推测结果")
        .click();
    h.run_steps(2);
    assert_eq!(take(&mut h), [include(&saved, true)]);
}

#[test]
fn undecided_streams_offer_guesses() {
    let snapshot = with_rule(
        monitoring(),
        CaptureMode::Include,
        &["Discord.exe", "Spotify.exe"],
    );
    let mut h = tall_harness(snapshot);
    h.state_mut().live = include_live();
    h.run_steps(3);
    assert!(
        h.query_by_label_contains("有 2 条流来源未确认，未录入")
            .is_some()
    );
    // 还没出过声的流不算来源未定，与上面的计数一致。
    assert_eq!(h.query_all_by_label("来源未定，未录入").count(), 2);
    assert_eq!(h.query_all_by_label("尚未出声").count(), 1);
    assert_eq!(h.query_all_by_label("不在范围").count(), 1);
    h.get_by_role_and_label(Role::Button, "采用推测结果")
        .click();
    h.run_steps(2);
    assert_eq!(
        take(&mut h),
        [Command::SetCaptureRule(CaptureRule {
            mode: CaptureMode::Include,
            apps: [app("Discord.exe"), app("Spotify.exe")].into(),
            accept_guesses: true,
        })]
    );

    h.state_mut().live = include_settled_live();
    h.run_steps(2);
    assert!(h.query_by_label_contains("条流来源未确认").is_none());
    assert!(
        h.query_by_role_and_label(Role::Button, "采用推测结果")
            .is_none()
    );
}

#[test]
fn per_stream_mode_ticks_streams() {
    let mut snapshot = with_rule(monitoring(), CaptureMode::PerStream, &[]);
    let mut h = tall_harness(snapshot.clone());
    h.run_steps(3);
    assert!(h.query_by_label_contains("还没有勾选任何流").is_some());
    h.get_all_by_label("录入").nth(2).unwrap().click();
    h.run_steps(2);
    assert_eq!(
        take(&mut h),
        [Command::SelectStream {
            stream: stream_key(5),
            selected: true
        }]
    );
    snapshot.capture.streams = BTreeSet::from([stream_key(5)]);
    h.state_mut().snapshot = snapshot;
    h.run_steps(2);
    assert!(h.query_by_label_contains("还没有勾选任何流").is_none());
    h.get_all_by_label("录入").nth(2).unwrap().click();
    h.run_steps(2);
    assert_eq!(
        take(&mut h),
        [Command::SelectStream {
            stream: stream_key(5),
            selected: false
        }]
    );
}

#[test]
fn recorder_shows_the_capture_scope() {
    let mut include = with_rule(snapshot(), CaptureMode::Include, &["Discord.exe"]);
    include.capture.rule.accept_guesses = true;
    let mut h = harness(include, ui_state(SPEAKERS, Page::Endpoint(Tab::Recording)));
    h.run_steps(3);
    let summary = "采集范围：指定应用 · Discord.exe · 采用推测";
    h.get_by_label(summary).scroll_to_me();
    h.run_steps(10);
    click(&mut h, "更改范围");
    assert_eq!(h.state().ui.page, Page::Endpoint(Tab::Monitor));

    let many = with_rule(
        snapshot(),
        CaptureMode::Exclude,
        &["a.exe", "b.exe", "c.exe", "d.exe", "e.exe"],
    );
    h.state_mut().snapshot = many;
    h.state_mut().ui.page = Page::Endpoint(Tab::Recording);
    h.run_steps(3);
    assert!(
        h.query_by_label("采集范围：排除应用 · a.exe、b.exe、c.exe 及其他 2 个")
            .is_some()
    );
    h.state_mut().snapshot = with_rule(snapshot(), CaptureMode::PerStream, &[]);
    h.run_steps(2);
    assert!(
        h.query_by_label("采集范围：逐流选择 · 已勾选 0 条流")
            .is_some()
    );
    assert!(h.query_by_label("当前范围不会录入任何声音。").is_some());
}

#[test]
fn renders_every_page_in_both_themes() {
    let dir = std::env::var_os("WAVESPRIG_SCREENSHOTS").map(PathBuf::from);
    if let Some(dir) = &dir {
        std::fs::create_dir_all(dir).unwrap();
    }
    let mut previewing = monitoring();
    previewing.monitor = Some(Monitor {
        preview: Some(Preview {
            stream: stream_key(0),
            state: PreviewState::Playing,
        }),
        ..monitor_info()
    });
    let mut recording = monitoring();
    recording.recording = Some(Recording {
        endpoint: SPEAKERS,
        state: RecordingState::Recording,
    });
    let mut outdated = snapshot();
    outdated.system.component = ComponentStatus::Outdated;
    let mut retained = snapshot();
    retained.task = Some(uninstall(true));
    let mut busy = snapshot();
    busy.task = Some(enabled());
    busy.system.pending = Some(Operation::Enable);
    let mut loading = Snapshot {
        loading: true,
        ..Snapshot::default()
    };
    loading.settings = snapshot().settings;
    let confirm = UiState {
        confirm: Some(Action::RestartAudio),
        ..ui_state(MONITOR, Page::Endpoint(Tab::Overview))
    };
    let include = with_rule(
        monitoring(),
        CaptureMode::Include,
        &["Discord.exe", "Spotify.exe", "obs64.exe"],
    );
    let mut exclude = with_rule(monitoring(), CaptureMode::Exclude, &[]);
    exclude.capture.rule.accept_guesses = true;
    let mut per_stream = with_rule(monitoring(), CaptureMode::PerStream, &[]);
    per_stream.capture.streams = BTreeSet::from([stream_key(0), stream_key(5)]);
    let mut no_raw = monitoring();
    no_raw.monitor = Some(Monitor {
        preview_support: PreviewSupport::Unsupported,
        ..monitor_info()
    });
    let stopped = with_rule(
        snapshot(),
        CaptureMode::Include,
        &["Discord.exe", "obs64.exe"],
    );
    let mut recording_scope = with_rule(monitoring(), CaptureMode::Include, &["Discord.exe"]);
    recording_scope.capture.rule.accept_guesses = true;
    let pages = vec![
        (
            "overview-receiving",
            snapshot(),
            ui_state(SPEAKERS, Page::Endpoint(Tab::Overview)),
            live(),
        ),
        (
            "overview-ready",
            busy,
            ui_state(HEADSET, Page::Endpoint(Tab::Overview)),
            live(),
        ),
        (
            "overview-bypassed",
            snapshot(),
            ui_state(MONITOR, Page::Endpoint(Tab::Overview)),
            live(),
        ),
        (
            "overview-overridden",
            outdated,
            ui_state(DAC, Page::Endpoint(Tab::Overview)),
            live(),
        ),
        (
            "overview-unavailable",
            snapshot(),
            ui_state(BT, Page::Endpoint(Tab::Overview)),
            live(),
        ),
        (
            "overview-legacy",
            snapshot(),
            ui_state(HDMI, Page::Endpoint(Tab::Overview)),
            live(),
        ),
        ("confirm-restart-audio", snapshot(), confirm, live()),
        (
            "recording",
            recording,
            ui_state(SPEAKERS, Page::Endpoint(Tab::Recording)),
            live(),
        ),
        (
            "recording-scope",
            recording_scope,
            ui_state(SPEAKERS, Page::Endpoint(Tab::Recording)),
            include_live(),
        ),
        ("monitor", previewing, monitor_page(), live()),
        ("monitor-include", include, monitor_page(), include_live()),
        (
            "monitor-include-settled",
            with_rule(monitoring(), CaptureMode::Include, &["Discord.exe"]),
            monitor_page(),
            include_settled_live(),
        ),
        ("monitor-exclude", exclude, monitor_page(), live()),
        ("monitor-per-stream", per_stream, monitor_page(), live()),
        ("monitor-64", monitoring(), monitor_page(), crowded_live()),
        ("monitor-no-raw", no_raw, monitor_page(), live()),
        ("monitor-stopped", stopped, monitor_page(), Live::default()),
        ("obs", snapshot(), ui_state(SPEAKERS, Page::Obs), live()),
        (
            "recovery",
            retained,
            ui_state(SPEAKERS, Page::Recovery),
            live(),
        ),
        (
            "recovery-protected",
            protected(),
            ui_state(SPEAKERS, Page::Recovery),
            live(),
        ),
        (
            "recovery-unprotected",
            unprotected(Vec::new()),
            ui_state(SPEAKERS, Page::Recovery),
            live(),
        ),
        (
            "recovery-blocked",
            unprotected(blocked()),
            ui_state(SPEAKERS, Page::Recovery),
            live(),
        ),
        (
            "confirm-unprotect",
            protected(),
            UiState {
                confirm: Some(Action::UnprotectAudio),
                ..ui_state(SPEAKERS, Page::Recovery)
            },
            live(),
        ),
        (
            "overview-signature-rejected",
            protected(),
            ui_state(HEADSET, Page::Endpoint(Tab::Overview)),
            live(),
        ),
        (
            "overview-protection-restored",
            protected(),
            ui_state(SPEAKERS, Page::Endpoint(Tab::Overview)),
            live(),
        ),
        (
            "update-available",
            updating(UpdateState::Available(release())),
            ui_state(SPEAKERS, Page::Update),
            live(),
        ),
        (
            "update-downloading",
            updating(UpdateState::Downloading {
                release: release(),
                received: 3_000_000,
            }),
            ui_state(SPEAKERS, Page::Update),
            live(),
        ),
        ("loading", loading, UiState::default(), live()),
    ];
    for (name, snapshot, ui, live) in pages {
        let heading = |language: Language| match (ui.page, language) {
            (Page::Endpoint(Tab::Monitor), Language::SimplifiedChinese) => Some("音频流"),
            (Page::Endpoint(Tab::Monitor), _) => Some("Audio streams"),
            (Page::Endpoint(Tab::Recording), Language::SimplifiedChinese) => Some("录音"),
            (Page::Endpoint(Tab::Recording), _) => Some("Record"),
            _ => None,
        };
        for language in Language::ALL {
            for theme in [Theme::Light, Theme::Dark] {
                for (size_name, size, pixels_per_point) in SIZES {
                    let mut h = sized_harness(
                        snapshot.clone(),
                        ui.clone(),
                        theme,
                        locale(language),
                        size,
                        pixels_per_point,
                    );
                    h.state_mut().live = live.clone();
                    h.run_steps(4);
                    if name == "overview-receiving" {
                        let path = h.get_by_role(Role::Figure).rect();
                        assert!(path.right() <= size.x, "{language:?} {size:?}: {path:?}");
                    }
                    let suffix = if theme == Theme::Dark {
                        "dark"
                    } else {
                        "light"
                    };
                    let save = |h: &mut Harness<'_, State>, part: &str| {
                        let image = h.render().expect("渲染失败");
                        if let Some(dir) = &dir {
                            let file =
                                format!("{name}{part}{size_name}-{suffix}-{}.png", language.tag());
                            image.save(dir.join(file)).unwrap();
                        }
                    };
                    save(&mut h, "");
                    if let Some(heading) = heading(language)
                        && let Some(node) = h.query_by_label(heading)
                    {
                        node.scroll_to_me();
                        h.run_steps(10);
                        save(&mut h, "-scrolled");
                    }
                }
            }
        }
    }
}

const README_HEADSET: EndpointId = EndpointId::from_u128(0x0a00_0000_0000_4000_8000_0000_0000_0011);

fn readme_snapshot(language: Language) -> Snapshot {
    let zh = language == Language::SimplifiedChinese;
    let ready = Deployment::Ready;
    let idle = |id, zh_name, en_name, device, sfx: Effect| {
        let name = if zh { zh_name } else { en_name };
        let health = Health::NotEnabled {
            deployment: ready.clone(),
        };
        endpoint(id, name, device, ready.clone(), health, vec![sfx])
    };
    let mut speakers = idle(
        SPEAKERS,
        "扬声器 (USB Audio Device)",
        "Speakers (USB Audio Device)",
        "USB Audio Device",
        effect(
            "Audio Enhancements",
            "{0A000000-0000-4000-8000-000000000101}",
        ),
    );
    speakers.is_default = true;
    let headset = endpoint(
        README_HEADSET,
        if zh {
            "耳机 (Gaming Headset)"
        } else {
            "Headphones (Gaming Headset)"
        },
        "Gaming Headset",
        Deployment::Enabled,
        Health::Receiving { streams: 4 },
        vec![hosting(effect(
            "Virtual Surround",
            "{0A000000-0000-4000-8000-000000000102}",
        ))],
    );
    let display = idle(
        HDMI,
        "显示器 (HDMI Audio)",
        "Monitor (HDMI Audio)",
        "HDMI Audio",
        effect(
            "Audio Enhancements",
            "{0A000000-0000-4000-8000-000000000103}",
        ),
    );
    let mut snapshot = with_rule(
        snapshot(),
        CaptureMode::Include,
        &["Game.exe", "Discord.exe"],
    );
    snapshot.endpoints = Arc::from([speakers, headset, display]);
    snapshot.system.audio_process_protected = Some(false);
    snapshot.monitor = Some(Monitor {
        endpoint: README_HEADSET,
        ..monitor_info()
    });
    snapshot
}

fn readme_live() -> Live {
    let streams = [
        (
            "Game.exe",
            48_000,
            ConfirmedBy::Start,
            StreamCapture::Recorded,
            0.46,
        ),
        (
            "Discord.exe",
            48_000,
            ConfirmedBy::Start,
            StreamCapture::Recorded,
            0.22,
        ),
        (
            "Spotify.exe",
            44_100,
            ConfirmedBy::Exclusion,
            StreamCapture::OutOfScope,
            0.18,
        ),
        (
            "chrome.exe",
            48_000,
            ConfirmedBy::Exclusion,
            StreamCapture::OutOfScope,
            0.06,
        ),
    ];
    Live {
        link: LinkState::Receiving,
        streams: streams
            .into_iter()
            .enumerate()
            .map(|(slot, (name, rate, by, capture, level))| StreamRow {
                capture,
                stats: None,
                ..row(
                    slot,
                    rate,
                    2,
                    Source::Confirmed { app: app(name), by },
                    level,
                )
            })
            .collect(),
        apps: ["Game.exe", "Discord.exe", "Spotify.exe", "chrome.exe"]
            .map(|name| running(name, true))
            .into(),
        layout: OutputLayout::Stereo,
        levels: vec![
            Level {
                peak: 0.47,
                rms: 0.19,
            },
            Level {
                peak: 0.42,
                rms: 0.15,
            },
        ],
        ..Live::default()
    }
}

// 默认写入 docs/images；设置 WAVESPRIG_SCREENSHOTS 可另存。
#[test]
#[ignore = "生成 README 图片，按需手动运行"]
fn readme_images() {
    let dir = std::env::var_os("WAVESPRIG_SCREENSHOTS").map_or_else(
        || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/images"),
        PathBuf::from,
    );
    std::fs::create_dir_all(&dir).unwrap();
    for language in Language::ALL {
        let tag = match language {
            Language::SimplifiedChinese => "zh",
            Language::English => "en",
        };
        for (page, tab, height) in [
            ("monitor", Tab::Monitor, 1190.0),
            ("overview", Tab::Overview, 780.0),
        ] {
            for (theme, suffix) in [(Theme::Light, "light"), (Theme::Dark, "dark")] {
                let mut h = sized_harness(
                    readme_snapshot(language),
                    ui_state(README_HEADSET, Page::Endpoint(tab)),
                    theme,
                    locale(language),
                    egui::vec2(1080.0, height),
                    2.0,
                );
                h.state_mut().live = readme_live();
                h.run_steps(4);
                let image = h.render().expect("渲染失败");
                image
                    .save(dir.join(format!("{page}-{tag}-{suffix}.png")))
                    .unwrap();
            }
        }
    }
}

#[test]
fn language_switch_takes_effect_immediately() {
    let mut h = harness(
        snapshot(),
        ui_state(SPEAKERS, Page::Endpoint(Tab::Overview)),
    );
    h.run_steps(3);
    assert!(h.query_by_label("概览").is_some());
    click(&mut h, "语言");
    h.get_by_label("English").click();
    h.run_steps(3);
    assert_eq!(take(&mut h), [Command::SetLanguage(Some("en".into()))]);
    assert!(h.query_by_label("概览").is_none());
    assert!(h.query_by_label("Overview").is_some());
    assert!(h.query_by_label("Receiving").is_some());

    h.get_by_role_and_label(Role::Button, "Disable").click();
    h.run_steps(2);
    assert_eq!(
        take(&mut h),
        [Command::Run {
            action: Action::Disable,
            endpoint: Some(SPEAKERS)
        }]
    );

    click(&mut h, "Language");
    h.get_by_label("System default").click();
    h.run_steps(3);
    assert_eq!(take(&mut h), [Command::SetLanguage(None)]);
    assert_eq!(h.state().locale.choice(), None);
    assert!(h.query_by_label("Overview").is_some());
}
