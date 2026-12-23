use eframe::egui;
use wavesprig_control::{Command, Config, Controller, Instance, UpdateState};

use crate::locale::{Language, Locale, t};
use crate::view::{self, UiState, theme};

pub struct App {
    instance: Option<Instance>,
    /// 退出时先行释放，确保录音在窗口关闭前收尾。
    controller: Option<Controller>,
    /// 没有控制器可用的原因。
    error: Option<String>,
    state: UiState,
    locale: Locale,
    commands: Vec<Command>,
}

impl App {
    pub fn new(ctx: &egui::Context, instance: Instance, config: Result<Config, String>) -> Self {
        theme::install(ctx);
        let repaint = ctx.clone();
        let (controller, error) = match config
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
            instance: Some(instance),
            controller,
            error,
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
    /// 更新后重启，但不丢弃未保存的设置。窗口最小化时不会调用 `ui`，所以放在这里。
    /// 先启动新版再关闭窗口，启动失败时才能显示原因。
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let ready = self.controller.as_ref().is_some_and(|controller| {
            let snapshot = controller.snapshot();
            snapshot.update.state == UpdateState::Installed && !snapshot.settings.dirty
        });
        let Some(instance) = self.instance.take_if(|_| ready) else {
            return;
        };
        self.controller = None;
        match instance.relaunch() {
            Ok(()) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Err(error) => {
                let error = self.locale.messages.port_error(&error);
                self.error = Some(t!(self.locale, "update-relaunch-failed", error = error));
            }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let Some(controller) = &self.controller else {
            egui::CentralPanel::default().show(ui, |ui| {
                if let Some(error) = &self.error {
                    ui.heading(t!(self.locale, "startup-failed"));
                    ui.label(error);
                }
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
