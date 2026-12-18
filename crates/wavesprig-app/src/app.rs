use eframe::egui;
use wavesprig_control::{Command, Config, Controller};

use crate::locale::{Language, Locale, t};
use crate::view::{self, UiState, theme};

pub struct App {
    /// 退出时先行释放，确保录音在窗口关闭前收尾。
    controller: Option<Controller>,
    startup_error: Option<String>,
    state: UiState,
    locale: Locale,
    commands: Vec<Command>,
}

impl App {
    pub fn new(ctx: &egui::Context, config: Result<Config, String>) -> Self {
        theme::install(ctx);
        let repaint = ctx.clone();
        let (controller, startup_error) = match config
            .and_then(|config| Controller::start(config, move || repaint.request_repaint()))
        {
            Ok(controller) => (Some(controller), None),
            Err(error) => (None, Some(error)),
        };
        let choice = controller.as_ref().and_then(|c| {
            c.snapshot()
                .language
                .as_deref()
                .and_then(Language::from_tag)
        });
        Self {
            controller,
            startup_error,
            state: UiState::default(),
            locale: Locale::new(
                choice,
                Language::negotiate(wavesprig_control::system_languages()),
            ),
            commands: Vec::new(),
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let Some(controller) = &self.controller else {
            egui::CentralPanel::default().show(ui, |ui| {
                ui.heading(t!(self.locale, "startup-failed"));
                ui.label(self.startup_error.as_deref().unwrap_or_default());
            });
            return;
        };
        let snapshot = controller.snapshot();
        let live = controller.live();
        view::show(
            ui,
            &snapshot,
            &live,
            &mut self.state,
            &mut self.locale,
            &mut self.commands,
        );
        for command in self.commands.drain(..) {
            controller.send(command);
        }
    }

    fn on_exit(&mut self) {
        self.controller = None;
    }
}
