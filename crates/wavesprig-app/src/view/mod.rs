mod banner;
mod fonts;
mod monitor;
mod obs;
mod overview;
mod recording;
mod recovery;
mod sidebar;
pub mod theme;
mod update;
mod widgets;

use std::time::Duration;

use eframe::egui::{self, CentralPanel, Key, Margin, Modal, Panel, RichText, ScrollArea, Ui};
use wavesprig_control::{Action, Command, Endpoint, EndpointId, Live, Snapshot};

use crate::locale::{Locale, t};
use theme::Palette;
use widgets::{admin_button, badge};

const LIVE_REPAINT: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Endpoint(Tab),
    Obs,
    Recovery,
    Update,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Overview,
    Recording,
    Monitor,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiState {
    pub selected: Option<EndpointId>,
    pub page: Page,
    pub confirm: Option<Action>,
    pub record_mix: bool,
    pub record_raw: bool,
    /// 录音文件夹输入框的内容；为空时取快照中的目录。
    pub recordings_dir: String,
    pub app_input: String,
    pub app_input_invalid: bool,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            selected: None,
            page: Page::Endpoint(Tab::Overview),
            confirm: None,
            record_mix: true,
            record_raw: false,
            recordings_dir: String::new(),
            app_input: String::new(),
            app_input_invalid: false,
        }
    }
}

pub fn show(
    ui: &mut Ui,
    snapshot: &Snapshot,
    live: &Live,
    state: &mut UiState,
    locale: &mut Locale,
    out: &mut Vec<Command>,
) {
    if state
        .selected
        .is_none_or(|id| snapshot.endpoint(id).is_none())
    {
        state.selected = snapshot.endpoints.first().map(|e| e.id);
    }
    if ui.input(|i| i.key_pressed(Key::F5)) {
        out.push(Command::Refresh);
    }
    let before = state.clone();
    let sent = out.len();

    let p = Palette::of(ui);
    Panel::left("sidebar")
        .exact_size(theme::SIDEBAR_WIDTH)
        .resizable(false)
        .frame(
            egui::Frame::NONE
                .fill(p.sidebar)
                .inner_margin(Margin::symmetric(10, 14)),
        )
        .show(ui, |ui| sidebar::show(ui, snapshot, state, locale, out));
    let l = &*locale;

    CentralPanel::default()
        .frame(
            egui::Frame::NONE
                .fill(p.background)
                .inner_margin(Margin::symmetric(28, 20)),
        )
        .show(ui, |ui| {
            if snapshot.loading {
                return empty(ui, snapshot, l);
            }
            banner::show(ui, snapshot, state, l, out);
            match state.page {
                Page::Endpoint(_) => match state.selected.and_then(|id| snapshot.endpoint(id)) {
                    Some(endpoint) => endpoint_page(ui, snapshot, live, endpoint, state, l, out),
                    None => empty(ui, snapshot, l),
                },
                Page::Obs => scroll(ui, |ui| obs::show(ui, snapshot, l, out)),
                Page::Recovery => scroll(ui, |ui| recovery::show(ui, snapshot, state, l, out)),
                Page::Update => scroll(ui, |ui| update::show(ui, snapshot, l, out)),
            }
        });

    confirm_dialog(ui, snapshot, state, l, out);

    // 绘制中途可能切页或改选端点，下一帧同步先画的部分。
    if *state != before || out.len() != sent {
        ui.ctx().request_repaint();
    }
}

fn scroll(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
        add(ui);
        ui.add_space(8.0);
    });
}

fn empty(ui: &mut Ui, snapshot: &Snapshot, l: &Locale) {
    let p = Palette::of(ui);
    ui.add_space(40.0);
    ui.vertical_centered(|ui| {
        if snapshot.loading {
            ui.add(egui::Spinner::new());
            ui.label(t!(l, "loading-endpoints"));
        } else {
            ui.label(RichText::new(t!(l, "no-endpoints")).size(18.0).strong());
            ui.label(RichText::new(t!(l, "empty-hint")).color(p.weak));
        }
    });
}

fn endpoint_page(
    ui: &mut Ui,
    snapshot: &Snapshot,
    live: &Live,
    endpoint: &Endpoint,
    state: &mut UiState,
    l: &Locale,
    out: &mut Vec<Command>,
) {
    let Page::Endpoint(tab) = state.page else {
        return;
    };
    header(ui, endpoint, l);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        for (t, label) in [
            (Tab::Overview, t!(l, "tab-overview")),
            (Tab::Recording, t!(l, "tab-recording")),
            (Tab::Monitor, t!(l, "tab-monitor")),
        ] {
            if widgets::tab(ui, tab == t, &label).clicked() {
                state.page = Page::Endpoint(t);
            }
        }
    });
    ui.separator();
    ui.add_space(4.0);
    scroll(ui, |ui| match tab {
        Tab::Overview => overview::show(ui, snapshot, endpoint, state, l, out),
        Tab::Recording => recording::show(ui, snapshot, live, endpoint, state, l, out),
        Tab::Monitor => monitor::show(ui, snapshot, live, endpoint, state, l, out),
    });
}

fn header(ui: &mut Ui, endpoint: &Endpoint, l: &Locale) {
    let p = Palette::of(ui);
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(l.endpoint_name(endpoint)).heading().strong());
        if endpoint.is_default {
            badge(ui, &t!(l, "default"), p.accent);
        }
        let tone = if endpoint.deployment.entry_present() {
            p.good
        } else {
            p.neutral
        };
        badge(ui, &l.deployment(&endpoint.deployment), tone);
    });
    let mut facts = Vec::new();
    if !endpoint.device.is_empty() {
        facts.push(endpoint.device.clone());
    }
    if let Some(format) = endpoint.format {
        facts.push(l.stream_format(format));
    }
    if !facts.is_empty() {
        ui.label(RichText::new(facts.join("  ·  ")).color(p.weak));
    }
}

fn request(
    action: Action,
    endpoint: Option<EndpointId>,
    state: &mut UiState,
    out: &mut Vec<Command>,
) {
    let endpoint = endpoint.filter(|_| action.targets_endpoint());
    if action.needs_confirmation() {
        debug_assert!(endpoint.is_none());
        state.confirm = Some(action);
    } else {
        out.push(Command::Run { action, endpoint });
    }
}

fn confirm_dialog(
    ui: &mut Ui,
    snapshot: &Snapshot,
    state: &mut UiState,
    l: &Locale,
    out: &mut Vec<Command>,
) {
    let Some(action) = state.confirm else {
        return;
    };
    let (title, impact, confirm_label) = l.confirmation(action);
    let frame = egui::Frame::window(ui.style()).inner_margin(22);
    let response = Modal::new(egui::Id::unique("wavesprig-confirm"))
        .frame(frame)
        .show(ui.ctx(), |ui| {
            ui.set_width(440.0);
            ui.label(RichText::new(title).size(18.0).strong());
            ui.add_space(4.0);
            ui.label(impact);
            ui.add_space(12.0);
            let mut decided = None;
            ui.horizontal(|ui| {
                if admin_button(ui, l, &confirm_label, true, snapshot.can_run_task()).clicked() {
                    decided = Some(true);
                }
                if ui.button(t!(l, "cancel")).clicked() {
                    decided = Some(false);
                }
            });
            decided
        });
    match response.inner {
        Some(true) => {
            out.push(Command::Run {
                action,
                endpoint: None,
            });
            state.confirm = None;
        }
        Some(false) => state.confirm = None,
        None if response.should_close() => state.confirm = None,
        None => {}
    }
}
