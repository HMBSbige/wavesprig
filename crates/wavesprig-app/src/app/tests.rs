use std::{
    sync::{Arc, mpsc},
    time::Duration,
};

use nsh_core::{
    element::{desktop, engine_context},
    file_dialog::FileRequest,
    platform::{ColorScheme, Idiom, Os},
    prelude::*,
};
use nsh_engine::EngineConfig;
use nsh_platform_windows::{DWriteTextEngine, Root};
use nsh_testing::{DialogAnswer, Headless};
use wavesprig_control::*;
use wavesprig_core::{ProcessIdentity, Qpc};

use super::{Language, Workspace, run, workspace_window};

const HEADSET: EndpointId = EndpointId::from_u128(1);
const SPEAKERS: EndpointId = EndpointId::from_u128(2);

fn monitoring(generation: u32) -> Snapshot {
    let format = StreamFormat::new(48_000, 2, ChannelMask::STEREO).unwrap();
    let endpoint = |id, deployment, health| Endpoint {
        id,
        name: id.to_string(),
        device: String::new(),
        state: Some(EndpointState::Active),
        is_default: id == SPEAKERS,
        format: Some(format),
        chain: EffectChain::default(),
        deployment,
        health,
        hub: None,
    };
    let endpoints = [
        endpoint(
            HEADSET,
            Deployment::Enabled,
            Health::Receiving { streams: 1 },
        ),
        endpoint(
            SPEAKERS,
            Deployment::Ready,
            Health::NotEnabled {
                deployment: Deployment::Ready,
            },
        ),
    ];
    let mut snapshot = Snapshot::default();
    let state = Arc::make_mut(&mut snapshot.state);
    state.endpoints = endpoints.into();
    state.system.audio_process_protected = Some(false);
    state.capture.rule.mode = CaptureMode::Include;
    state.monitor = Some(Monitor {
        endpoint: HEADSET,
        error: None,
        preview_support: PreviewSupport::Supported,
        preview: None,
        confirm_error: None,
    });
    let live = Arc::make_mut(&mut snapshot.live);
    live.link = LinkState::Receiving;
    live.streams.push(StreamRow {
        key: StreamKey {
            slot: 0,
            generation,
            owner: ProcessIdentity { pid: 1, created: 1 },
            opened: Qpc::from_ticks(1),
        },
        format,
        receiving: true,
        dormant: false,
        level: 0.4,
        source: Source::Unknown,
        candidates: vec!["Game.exe".parse().unwrap()],
        capture: StreamCapture::Undecided,
        stats: None,
    });
    snapshot
}

struct Fixture {
    updates: async_channel::Receiver<Snapshot>,
    events: mpsc::Sender<(u64, Command)>,
}

impl Component for Fixture {
    type Props = ();
    type Event = NoEvent;
    fn view((): (), _: Scope<NoEvent>) -> impl IntoElement {
        let fixture = engine_context::<Self>().unwrap();
        let events = fixture.events.clone();
        let ui = Workspace::new(monitoring(1), Language::English, move |seq, command| {
            events.send((seq, command)).unwrap();
        });
        spawn(run(ui, fixture.updates.clone(), || Ok(())));
        workspace_window(
            desktop::window()
                .id("main")
                .default_size(size(px(1100.), px(720.))),
            ui,
        )
    }
}

struct Ui {
    app: Headless,
    snapshots: async_channel::Sender<Snapshot>,
    commands: mpsc::Receiver<(u64, Command)>,
}

impl Ui {
    fn new() -> Self {
        let (events, commands) = mpsc::channel();
        let (snapshots, updates) = async_channel::bounded(1);
        let mut config = EngineConfig::new(Root::of::<Fixture>().tokens(crate::theme_tokens()));
        config.context = config.context.with(Fixture { updates, events });
        config.environment.os = Os::Windows;
        config.environment.idiom = Idiom::Desktop;
        config.viewport = size(px(1100.), px(720.));
        let mut app = Headless::start_with_text_engine(config, DWriteTextEngine::default).unwrap();
        app.answer_dialogs_myself();
        app.first_render().unwrap();
        Self {
            app,
            snapshots,
            commands,
        }
    }

    fn publish(&mut self, snapshot: Snapshot) {
        self.snapshots.try_send(snapshot).unwrap();
        assert!(self.app.settle());
    }

    fn click(&mut self, id: &str) {
        self.app.press(&format!("id:{id}")).unwrap();
    }

    fn bounds(&self, selector: &str) -> Bounds<Points> {
        self.app.screen().layout(selector).unwrap().unwrap().bounds
    }

    fn disabled(&self, id: &str) {
        assert!(
            !self.app.screen().enabled(&format!("id:{id}")).unwrap(),
            "{id}"
        );
    }

    fn sent(&self) -> Vec<Command> {
        self.commands.try_iter().map(|(_, cmd)| cmd).collect()
    }

    #[track_caller]
    fn next_command(&self, expected: &Command) -> u64 {
        let (sequence, command) = self.commands.try_recv().unwrap();
        assert_eq!(&command, expected);
        sequence
    }

    #[track_caller]
    fn headset_edit(&self, edit: RouteEdit) -> u64 {
        self.next_command(&Command::EditRoute {
            endpoint: HEADSET,
            edit,
        })
    }

    fn output(&self) -> (u64, f32) {
        let Some((
            sequence,
            Command::EditRoute {
                endpoint: HEADSET,
                edit: RouteEdit::Output(gain),
            },
        )) = self.commands.try_iter().last()
        else {
            panic!("expected a headset gain edit");
        };
        (sequence, gain)
    }
}

#[test]
fn long_device_and_stream_labels_fit_beside_their_actions_at_minimum_width() {
    let mut ui = Ui::new();
    ui.app.set_viewport(size(px(900.), px(600.))).unwrap();
    let mut scene = monitoring(1);
    let headset = &mut Arc::make_mut(&mut Arc::make_mut(&mut scene.state).endpoints)[0];
    headset.is_default = true;
    headset.name = "Headphones (USB Multichannel Studio Output) ".repeat(3);
    headset.device = "High Definition 7.1 USB Studio Audio Interface ".repeat(3);
    let app = format!("{}.exe", "LongApplication".repeat(9));
    Arc::make_mut(&mut scene.live).streams[0].candidates = vec![app.parse().unwrap()];
    for (lang, label) in [("en", "Default"), ("zh-CN", "默认")] {
        Arc::make_mut(&mut scene.state).language = Some(lang.into());
        ui.publish(scene.clone());
        let stop = ui.bounds("id:monitor-stop");
        assert!(ui.bounds("id:device-name").right() < stop.left());
        assert!(ui.bounds(&format!("text:{label}")).right() < stop.left());
        let status = ui.bounds("id:capture-status");
        let listen = ui.bounds("id:stream-preview");
        assert!(status.right() < listen.left());
        assert!(status.top() >= listen.top() && status.bottom() <= listen.bottom());
        assert!(status.size.height <= px(18.));
    }
    ui.click("stream-source");
    let choice = format!("id:stream-source-app-{app}");
    assert!(ui.bounds(&format!("{choice} >> text:{app}")).right() <= ui.bounds(&choice).right());
}

#[test]
fn system_colors_follow_windows_without_recreating_the_open_panel() {
    let mut ui = Ui::new();
    ui.click("output-mix");
    let mut snapshot = monitoring(1);
    Arc::make_mut(&mut Arc::make_mut(&mut snapshot.state).settings).dirty = true;
    ui.publish(snapshot);
    let panel = ui.app.screen().id("id:dialog").unwrap();
    for (scheme, dark, fill, text) in [
        (ColorScheme::Light, 0x80_c0_ff, 0x00_44_88_ff, 0xff_ff_ff_ff),
        (ColorScheme::Dark, 0x80_c0_ff, 0x80_c0_ff_ff, 0x00_00_00_ff),
        (ColorScheme::Dark, 0x77_dd_99, 0x77_dd_99_ff, 0x00_00_00_ff),
    ] {
        ui.app
            .set_environment("Windows colors", |env| {
                env.color_scheme = scheme;
                env.accent_color = Some(AdaptiveColor::rgb(0x00_44_88, dark));
            })
            .unwrap();
        let screen = ui.app.screen();
        assert_eq!(screen.id("id:dialog").unwrap(), panel);
        let save = screen.view_style("id:mix-save").unwrap().unwrap();
        let label = screen.span_style("id:mix-save >> text:Save").unwrap();
        assert_eq!(save.background_color, Some(fill));
        assert_eq!(label.color.0, text);
    }
}

#[test]
fn meter_ticks_preserve_the_active_stream_and_refresh_shortcut() {
    let mut ui = Ui::new();
    let before = ui.app.screen().id("id:stream-preview").unwrap();
    let mut scene = monitoring(1);
    Arc::make_mut(&mut scene.live).streams[0].level = 0.9;
    ui.publish(scene);
    assert_eq!(ui.app.screen().id("id:stream-preview").unwrap(), before);
    ui.app.press_key("F5").unwrap();
    assert_eq!(ui.sent(), [Command::Refresh]);
}

#[test]
fn copying_and_revealing_diagnostics_use_the_latest_report() {
    let mut ui = Ui::new();
    ui.app.on_open_dialog(vec![]).unwrap();
    ui.click("nav-recovery");
    let mut requests = Vec::new();
    for (text, path) in [
        ("Initial report", r"C:\Reports\initial report.txt"),
        ("新报告", r"\\?\UNC\server\reports\新报告.txt"),
    ] {
        let mut scene = monitoring(1);
        Arc::make_mut(&mut scene.state).report = Some(Arc::new(Ok(ReportView {
            text_path: path.into(),
            json_path: "report.json".into(),
            text: text.into(),
        })));
        ui.publish(scene);
        ui.click("recovery-copy-report");
        assert_eq!(ui.app.screen().clipboard(), Some(text));
        ui.click("recovery-reveal-report");
        requests.push(FileRequest::RevealPath(path.into()));
        assert_eq!(ui.app.screen().file_requests(), requests);
    }
}

#[test]
fn recording_navigation_recovers_from_failure_and_distinguishes_directories_from_files() {
    let mut ui = Ui::new();
    let mut snapshot = monitoring(1);
    let directory = r"\\?\UNC\server\share\新录音";
    let file = format!(r"\\?\C:\{}混音.wav", "录音文件夹\\".repeat(60));
    let state = Arc::make_mut(&mut snapshot.state);
    state.recordings_dir = directory.into();
    state.recording = Some(Recording {
        endpoint: HEADSET,
        state: RecordingState::Stopped {
            files: vec![file.clone().into()],
            progress: RecordingProgress::default(),
            error: None,
        },
    });
    ui.publish(snapshot.clone());
    ui.click("recording-options");
    for id in ["recording-open-folder", "recording-choose-folder"] {
        ui.click(id);
        ui.app
            .answer_dialog(DialogAnswer::Press("Close".into()))
            .unwrap();
    }
    ui.click("recording-show-file-0");
    ui.app
        .answer_dialog(DialogAnswer::Press("Copy path".into()))
        .unwrap();
    assert!(ui.app.settle());
    assert_eq!(ui.app.screen().clipboard(), Some(file.as_str()));
    let chosen = r"C:\新录音";
    ui.app.on_open_dialog(vec![chosen.into()]).unwrap();
    ui.click("recording-choose-folder");
    assert_eq!(ui.sent(), [Command::SetRecordingsDir(chosen.into())]);
    ui.click("recording-open-folder");
    ui.click("recording-show-file-0");
    assert!(ui.app.screen().file_requests().ends_with(&[
        FileRequest::OpenPath(directory.into()),
        FileRequest::RevealPath(file.into()),
    ]));
    Arc::make_mut(&mut snapshot.state).recordings_dir = chosen.into();
    ui.publish(snapshot.clone());
    ui.click("recording-open-folder");
    assert_eq!(
        ui.app.screen().file_requests().last(),
        Some(&FileRequest::OpenPath(chosen.into()))
    );
    Arc::make_mut(&mut snapshot.state).close = CloseState::Confirm;
    ui.publish(snapshot);
    for id in [
        "recording-open-folder",
        "recording-show-file-0",
        "recording-choose-folder",
    ] {
        ui.disabled(id);
    }
}

#[test]
fn release_navigation_tracks_the_current_release_and_is_blocked_while_closing() {
    let mut ui = Ui::new();
    ui.click("nav-settings");
    let mut snapshot = monitoring(1);
    let mut urls = Vec::new();
    for (version, failed) in [(Version([0, 3, 0]), false), (Version([0, 4, 0]), true)] {
        let release = Release {
            version,
            ..Release::default()
        };
        Arc::make_mut(&mut snapshot.state).update.state = if failed {
            UpdateState::CheckFailed {
                known: Some(release.clone()),
                error: PortError::other("offline"),
            }
        } else {
            UpdateState::Available(release.clone())
        };
        ui.publish(snapshot.clone());
        if failed {
            ui.app.fail_open_urls("*").unwrap();
        }
        ui.click("update-release-page");
        urls.push(release.page());
        assert_eq!(ui.app.screen().opened_urls(), urls);
        if failed {
            ui.app
                .answer_dialog(DialogAnswer::Press("Close".into()))
                .unwrap();
        }
    }
    assert!(ui.sent().is_empty());
    Arc::make_mut(&mut snapshot.state).close = CloseState::Confirm;
    ui.publish(snapshot);
    ui.disabled("update-release-page");
}

#[test]
fn uninstall_requires_an_explicit_and_current_confirmation() {
    let mut ui = Ui::new();
    ui.click("nav-recovery");
    ui.click("recovery-uninstall");
    assert!(ui.sent().is_empty());
    ui.click("cancel");
    assert!(ui.sent().is_empty());
    ui.click("recovery-uninstall");
    ui.click("confirm");
    assert_eq!(ui.sent(), [Command::Run(Action::Uninstall)]);
}

#[test]
fn a_stale_protection_prompt_cannot_request_elevation() {
    let mut ui = Ui::new();
    let mut snapshot = monitoring(1);
    Arc::make_mut(&mut snapshot.state)
        .system
        .audio_process_protected = Some(true);
    ui.publish(snapshot);
    ui.click("nav-recovery");
    ui.click("recovery-protection");
    ui.publish(monitoring(1));
    ui.disabled("confirm");
    assert!(ui.sent().is_empty());
}

#[test]
fn monitoring_and_enabling_target_the_selected_device_independently() {
    let mut ui = Ui::new();
    ui.click(&SPEAKERS.to_string());
    ui.click("monitor-start");
    ui.click("overview-action");
    assert_eq!(
        ui.sent(),
        [
            Command::StartMonitor(SPEAKERS),
            Command::Run(Action::Enable(SPEAKERS))
        ]
    );
}

#[test]
fn plugin_install_waits_for_obs_detection() {
    let mut ui = Ui::new();
    ui.click("nav-obs");
    assert!(!ui.app.screen().matches("id:obs-install-plugin").unwrap());
    let mut snapshot = monitoring(1);
    Arc::make_mut(&mut snapshot.state).obs = Some(Arc::default());
    ui.publish(snapshot);
    ui.click("obs-install-plugin");
    assert_eq!(ui.sent(), [Command::Obs(ObsAction::Install)]);
}

#[test]
fn recording_requires_a_format_and_blocks_stopping_its_monitor() {
    let mut ui = Ui::new();
    ui.click("recording-options");
    ui.click("recording-mix");
    ui.click("close-panel");
    ui.disabled("recording-start");
    assert!(ui.sent().is_empty());
    ui.click("recording-options");
    ui.click("recording-raw");
    ui.click("close-panel");
    ui.click("recording-start");
    assert_eq!(
        ui.sent(),
        [Command::StartRecording {
            endpoint: HEADSET,
            mix: false,
            raw: true
        }]
    );
    let mut snapshot = monitoring(1);
    Arc::make_mut(&mut snapshot.state).recording = Some(Recording {
        endpoint: HEADSET,
        state: RecordingState::Recording,
    });
    ui.publish(snapshot);
    ui.disabled("monitor-stop");
    ui.click("recording-stop");
    assert_eq!(ui.sent(), [Command::StopRecording]);
}

#[test]
fn mix_preserves_newer_keyboard_input_then_saves_after_device_removal() {
    let mut ui = Ui::new();
    ui.click("output-mix");
    ui.app.press_keys(&["Tab"; 5]).unwrap();
    ui.app.press_keys(&["End", "Left"]).unwrap();
    let (sequence, old) = ui.output();
    ui.app.press_key("Left").unwrap();
    let (_, latest) = ui.output();
    let mut snapshot = monitoring(1);
    let state = Arc::make_mut(&mut snapshot.state);
    state.applied_command = sequence;
    let settings = Arc::make_mut(&mut state.settings);
    settings
        .current
        .endpoints
        .entry(HEADSET)
        .or_default()
        .output_gain_db = old;
    settings.dirty = true;
    ui.publish(snapshot);
    ui.app.press_key("Left").unwrap();
    let (sequence, gain) = ui.output();
    assert!(gain < latest && latest < old, "{old} -> {latest} -> {gain}");
    let mut snapshot = Snapshot::default();
    let state = Arc::make_mut(&mut snapshot.state);
    state.applied_command = sequence;
    let settings = Arc::make_mut(&mut state.settings);
    settings.dirty = true;
    settings.disk_revision = 7;
    state.update.state = UpdateState::Installed;
    ui.publish(snapshot);
    ui.click("mix-save");
    assert_eq!(ui.sent(), [Command::SaveSettings(7)]);
}

#[test]
fn mix_dependencies_share_pending_edits_and_recover_after_rejection() {
    let mut ui = Ui::new();
    let mut snapshot = monitoring(1);
    Arc::make_mut(&mut Arc::make_mut(&mut snapshot.state).settings)
        .current
        .endpoints
        .entry(HEADSET)
        .or_default()
        .lfe_gain_db = Some(LFE_FOLD_DEFAULT_DB);
    ui.publish(snapshot.clone());
    ui.click("output-mix");
    ui.app.press_keys(&["Tab"; 5]).unwrap();
    ui.app.press_key("Right").unwrap();
    ui.headset_edit(RouteEdit::Lfe(Some(-5.9)));
    ui.click("mix-lfe-enabled");
    ui.disabled("mix-lfe");
    let canceled = ui.headset_edit(RouteEdit::Lfe(None));
    ui.click("mix-lfe-enabled");
    let selected = ui.headset_edit(RouteEdit::Lfe(Some(LFE_FOLD_DEFAULT_DB)));
    let mut snapshot = monitoring(1);
    Arc::make_mut(&mut snapshot.state).applied_command = canceled;
    ui.publish(snapshot.clone());
    assert!(ui.app.screen().enabled("id:mix-lfe").unwrap());
    Arc::make_mut(&mut snapshot.state).applied_command = selected;
    ui.publish(snapshot.clone());
    ui.disabled("mix-lfe");
    ui.click("mix-lfe-enabled");
    ui.headset_edit(RouteEdit::Lfe(Some(LFE_FOLD_DEFAULT_DB)));
    ui.click("mix-limiter-enabled");
    ui.headset_edit(RouteEdit::Limiter(false));
    ui.click("mix-layout-1");
    let sequence = ui.headset_edit(RouteEdit::Layout(OutputLayout::Surround51));
    let dependencies = [
        "mix-ceiling",
        "mix-center",
        "mix-surround",
        "mix-lfe-enabled",
    ];
    for id in dependencies {
        ui.disabled(id);
    }
    Arc::make_mut(&mut snapshot.state).applied_command = sequence;
    ui.publish(snapshot);
    for id in dependencies {
        assert!(
            ui.app.screen().enabled(&format!("id:{id}")).unwrap(),
            "{id}"
        );
    }
    ui.click("mix-lfe-enabled");
    ui.click("close-panel");
    ui.click(&SPEAKERS.to_string());
    ui.click("mix");
    ui.disabled("mix-lfe");
    ui.click("mix-lfe-enabled");
    assert_eq!(
        ui.sent(),
        [HEADSET, SPEAKERS].map(|endpoint| Command::EditRoute {
            endpoint,
            edit: RouteEdit::Lfe(Some(LFE_FOLD_DEFAULT_DB)),
        })
    );
    ui.click("close-panel");
    ui.click(&HEADSET.to_string());
    ui.click("output-mix");
    ui.click("mix-lfe-enabled");
    ui.headset_edit(RouteEdit::Lfe(None));
}

#[test]
fn app_edits_keep_focus_across_reordering_and_exit_until_the_last_receipt() {
    let mut ui = Ui::new();
    let mut snapshot = monitoring(1);
    let game: App = "Game.exe".parse().unwrap();
    let select = |selected| Command::SelectApp {
        app: game.clone(),
        selected,
    };
    Arc::make_mut(&mut snapshot.live).apps.push(RunningApp {
        app: game.clone(),
        active: true,
    });
    ui.publish(snapshot.clone());
    ui.click("capture-scope");
    for key in ["Tab", "Right", "Left", "Tab"] {
        ui.app.press_key(key).unwrap();
    }
    ui.app.press_keys(&["Space", "Space"]).unwrap();
    ui.next_command(&Command::SetCaptureMode(CaptureMode::Exclude));
    ui.next_command(&Command::SetCaptureMode(CaptureMode::Include));
    let selected = ui.next_command(&select(true));
    ui.next_command(&select(false));
    let state = Arc::make_mut(&mut snapshot.state);
    state.applied_command = selected;
    state.capture.rule.apps.insert(game.clone());
    Arc::make_mut(&mut snapshot.live).apps.push(RunningApp {
        app: "Chat.exe".parse().unwrap(),
        active: true,
    });
    ui.publish(snapshot.clone());
    ui.app.press_key("Space").unwrap();
    ui.next_command(&select(true));
    Arc::make_mut(&mut snapshot.live).apps.clear();
    ui.publish(snapshot.clone());
    ui.app.press_keys(&["Space", "Space"]).unwrap();
    let canceled = ui.next_command(&select(false));
    ui.next_command(&select(true));
    let state = Arc::make_mut(&mut snapshot.state);
    state.applied_command = canceled;
    state.capture.rule.apps.clear();
    ui.publish(snapshot.clone());
    ui.app.press_keys(&["Space", "Space"]).unwrap();
    ui.next_command(&select(false));
    let selected = ui.next_command(&select(true));
    Arc::make_mut(&mut snapshot.state).applied_command = selected;
    ui.publish(snapshot);
    assert!(!ui.app.screen().matches("id:scope-app-Game.exe").unwrap());
    assert!(ui.sent().is_empty());
}

#[test]
fn scope_edits_survive_early_receipts_and_mode_changes() {
    let mut ui = Ui::new();
    let mut snapshot = monitoring(1);
    let game: App = "Game.exe".parse().unwrap();
    let select = |selected| Command::SelectApp {
        app: game.clone(),
        selected,
    };
    let state = Arc::make_mut(&mut snapshot.state);
    state.capture.rule.accept_guesses = false;
    state.capture.rule.apps.insert(game.clone());
    ui.publish(snapshot.clone());
    ui.click("capture-scope");
    ui.app.type_text("id:input-state", "Game.exe").unwrap();
    ui.click("scope-app-Game.exe");
    let canceled = ui.next_command(&select(false));
    ui.click("scope-add-app");
    ui.next_command(&select(true));
    let state = Arc::make_mut(&mut snapshot.state);
    state.applied_command = canceled;
    state.capture.rule.apps.clear();
    ui.publish(snapshot.clone());
    ui.click("scope-guesses");
    ui.next_command(&Command::SetAcceptGuesses(true));
    ui.click("scope-mode-0");
    let all = ui.next_command(&Command::SetCaptureMode(CaptureMode::All));
    assert!(!ui.app.screen().matches("id:input-state").unwrap());
    ui.click("scope-mode-1");
    let include = ui.next_command(&Command::SetCaptureMode(CaptureMode::Include));
    ui.click("scope-app-Game.exe");
    ui.next_command(&select(false));
    ui.click("scope-guesses");
    ui.next_command(&Command::SetAcceptGuesses(false));
    let state = Arc::make_mut(&mut snapshot.state);
    state.applied_command = all;
    state.capture.rule.mode = CaptureMode::All;
    state.capture.rule.accept_guesses = true;
    state.capture.rule.apps.insert(game);
    ui.publish(snapshot.clone());
    assert!(ui.app.screen().matches("id:input-state").unwrap());
    Arc::make_mut(&mut snapshot.state).applied_command = include;
    ui.publish(snapshot);
    assert!(!ui.app.screen().matches("id:input-state").unwrap());
    assert!(ui.sent().is_empty());
}

#[test]
fn scope_rejects_invalid_names_and_enter_submits_once() {
    let mut ui = Ui::new();
    ui.click("capture-scope");
    ui.app.type_text("id:input-state", "Bad?.exe").unwrap();
    ui.disabled("scope-add-app");
    assert!(ui.sent().is_empty());
    ui.app.clear("id:input-state").unwrap();
    ui.app.type_text("id:input-state", "Music.exe").unwrap();
    ui.app.press_keys(&["Enter", "Enter"]).unwrap();
    assert!(
        matches!(ui.sent().as_slice(),[Command::SelectApp{app:App::Process(name),selected:true}] if name.as_str()=="Music.exe")
    );
}

#[test]
fn a_reused_stream_slot_does_not_inherit_the_open_confirmation() {
    let mut ui = Ui::new();
    ui.click("stream-source");
    ui.publish(monitoring(2));
    assert!(
        !ui.app
            .screen()
            .matches("id:stream-source-app-Game.exe")
            .unwrap()
    );
    ui.app.press_key("Escape").unwrap();
    ui.click("stream-source");
    ui.click("stream-source-app-Game.exe");
    assert!(
        matches!(ui.sent().as_slice(),[Command::ConfirmSource{stream,app:Some(_)}] if stream.generation==2)
    );
}

#[test]
fn closing_waits_for_the_worker_and_prompts_once_per_request() {
    let mut ui = Ui::new();
    let mut snapshot = monitoring(1);
    Arc::make_mut(&mut snapshot.state).recording = Some(Recording {
        endpoint: HEADSET,
        state: RecordingState::Recording,
    });
    for (answer, confirmed) in [("Cancel", false), ("Quit", true)] {
        ui.app.press_window_close("main").unwrap();
        assert_eq!(ui.sent(), [Command::RequestClose]);
        Arc::make_mut(&mut snapshot.state).close = CloseState::Confirm;
        ui.publish(snapshot.clone());
        ui.publish(snapshot.clone());
        ui.app.press_window_close("main").unwrap();
        assert!(ui.app.pending_dialog().is_some());
        ui.app
            .answer_dialog(DialogAnswer::Press(answer.into()))
            .unwrap();
        assert_eq!(
            ui.commands.recv_timeout(Duration::from_secs(1)).unwrap().1,
            Command::AnswerClose(confirmed)
        );
        assert!(ui.sent().is_empty());
        if !confirmed {
            Arc::make_mut(&mut snapshot.state).close = CloseState::Open;
            ui.publish(snapshot.clone());
        }
    }
}

#[test]
fn restart_retries_even_if_the_dirty_snapshot_was_skipped() {
    let mut ui = Ui::new();
    for sequence in [0, 2] {
        let mut snapshot = Snapshot::default();
        let state = Arc::make_mut(&mut snapshot.state);
        state.update.state = UpdateState::Installed;
        state.applied_command = sequence;
        ui.publish(snapshot);
        assert_eq!(ui.sent(), [Command::RestartAfterUpdate]);
    }
}

#[test]
fn coalesced_shutdown_surfaces_final_failures_without_repeating_old_file_errors() {
    let failed = || {
        let mut snapshot = monitoring(1);
        let state = Arc::make_mut(&mut snapshot.state);
        state.report = Some(Arc::new(Err(PortError::other("late report"))));
        state.obs = Some(Arc::new(ObsView {
            last_result: Some(Arc::new(ObsResult::Failed(ObsError::InUse {
                path: "late.dll".into(),
            }))),
            ..ObsView::default()
        }));
        snapshot
    };
    for retry in [false, true] {
        let mut ui = Ui::new();
        let mut snapshot = failed();
        // 重试的错误内容相同，但不是控制器先前交付过的那次结果。
        ui.publish(if retry { failed() } else { snapshot.clone() });
        let state = Arc::make_mut(&mut snapshot.state);
        state.close = CloseState::Quit;
        state.recording = Some(Recording {
            endpoint: HEADSET,
            state: RecordingState::Stopped {
                files: vec![],
                progress: RecordingProgress::default(),
                error: Some(RecordingError::NoMonitor),
            },
        });
        state.update.state = UpdateState::InstallFailed {
            release: Release::default(),
            error: UpdateError::NotRestored {
                backup: "backup.exe.replaced".into(),
                error: PortError::other("rename failed"),
            },
        };
        ui.snapshots.force_send(snapshot).unwrap();
        ui.snapshots.close();
        assert!(ui.app.settle());
        let texts = ui.app.screen().texts();
        for (expected, visible) in [
            ("stopped early", true),
            ("backup.exe.replaced", true),
            ("late report", retry),
            ("late.dll", retry),
        ] {
            assert_eq!(
                texts.iter().any(|t| t.contains(expected)),
                visible,
                "{expected} in {texts:?}"
            );
        }
    }
}

#[test]
fn keyboard_focus_follows_the_language_choice_across_translation() {
    let mut ui = Ui::new();
    ui.click("nav-settings");
    ui.app.press_keys(&["Tab"; 7]).unwrap();
    for (key, tag) in [("Right", "en"), ("Right", "zh-CN"), ("Left", "en")] {
        ui.app.press_key(key).unwrap();
        let (sequence, command) = ui.commands.try_recv().unwrap();
        assert_eq!(command, Command::SetLanguage(Some(tag.to_owned())));
        let mut s = monitoring(1);
        let state = Arc::make_mut(&mut s.state);
        state.applied_command = sequence;
        state.language = Some(tag.into());
        ui.publish(s);
        assert!(
            ui.app
                .screen()
                .shows(if tag == "en" { "Language" } else { "语言" })
        );
    }
}

#[test]
fn an_unrelated_update_keeps_the_unsaved_mix_actions_mounted() {
    let mut ui = Ui::new();
    let mut s = monitoring(1);
    Arc::make_mut(&mut Arc::make_mut(&mut s.state).settings).dirty = true;
    ui.publish(s.clone());
    let save = ui.app.screen().id("id:mix-save").unwrap();
    Arc::make_mut(&mut s.state).update.state = UpdateState::Installed;
    ui.publish(s);
    assert_eq!(ui.app.screen().id("id:mix-save").unwrap(), save);
}
