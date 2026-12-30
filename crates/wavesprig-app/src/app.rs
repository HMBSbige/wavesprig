#[cfg(test)]
mod tests;

use std::sync::Arc;

use nsh_base::alert_dialog;
use nsh_core::{
    desktop::{QuitRequestOptions, WindowAttributes, WindowPosition},
    element::desktop,
    prelude::*,
};
use wavesprig_control::{
    CloseState, Command, Config, ControlState, Controller, ObsResult, Snapshot,
};

use crate::locale::{Language, Locale, t};
use crate::view::{Workspace, surface};

pub fn window(config: Result<Config, String>) -> desktop::Window {
    let mut attributes = WindowAttributes::default();
    attributes.min_size = Some(Some(size(px(900.), px(600.))));
    let window = desktop::window()
        .id("main")
        .title("WaveSprig")
        .default_size(size(px(1100.), px(720.)))
        .default_position(WindowPosition::Center)
        .attributes(attributes);
    let system = Language::negotiate(wavesprig_control::system_languages());
    let (tx, updates) = async_channel::bounded(1);
    let controller = config.and_then(|config| {
        Controller::start(config, move |snapshot| {
            let _ = tx.force_send(snapshot);
        })
    });
    let mut controller = match controller {
        Ok(controller) => controller,
        Err(error) => {
            let l = Locale::new(None, system);
            let message = format!("{}\n{error}", t!(l, "startup-failed"));
            return content(window, move || surface().p_6().child(text(message.clone())));
        }
    };
    let initial = updates.try_recv().unwrap_or_default();
    let ui = Workspace::new(initial, system, controller.sender());
    spawn(run(ui, updates, move || controller.shutdown()));
    workspace_window(window, ui)
}

async fn run(
    ui: Workspace,
    updates: async_channel::Receiver<Snapshot>,
    shutdown: impl FnOnce() -> std::thread::Result<()>,
) {
    let mut before_close = None;
    while let Ok(snapshot) = updates.recv().await {
        if snapshot.state.close == CloseState::Quit {
            before_close.get_or_insert_with(|| ui.state.get_untracked());
        }
        apply_snapshot(ui, snapshot);
    }
    // 通道在文件队列排空后才断开。若系统提前销毁界面，Controller::drop 也会等待收尾。
    let error = match shutdown() {
        Err(_) => Some(t!(ui.locale(), "worker-failed")),
        // 更新安装与录音互斥，不能让之前一次录音的错误阻止新版本启动。
        Ok(()) if ui.state.with_untracked(|s| s.close == CloseState::Restart) => {
            nsh_core::restart::spawn_after_exit()
                .err()
                .map(|e| t!(ui.locale(), "update-relaunch-failed", error = e.to_string()))
        }
        Ok(()) => shutdown_error(ui, before_close.as_deref()),
    };
    if let Some(message) = error {
        desktop::cancel_quit_request();
        ui.error.set(Some(message));
    } else {
        desktop::quit();
    }
}

fn shutdown_error(ui: Workspace, previous: Option<&ControlState>) -> Option<String> {
    // 每次文件操作独立产生结果；刷新和快照合并复用原 Arc。重试可以返回相同错误。
    fn arrived<'a, T>(previous: Option<&Arc<T>>, current: Option<&'a Arc<T>>) -> Option<&'a T> {
        let current = current?;
        previous
            .is_none_or(|p| !Arc::ptr_eq(p, current))
            .then_some(current)
    }

    fn obs_result(state: &ControlState) -> Option<&Arc<ObsResult>> {
        state.obs.as_ref()?.last_result.as_ref()
    }

    let state = ui.state.get_untracked();
    let l = ui.locale();
    let update = state
        .update
        .state
        .recovery_error()
        .map(|e| l.update_error(e));
    let recording = state
        .recording
        .as_ref()
        .and_then(|r| ui.recording_failure(r));
    let report = arrived(
        previous.and_then(|s| s.report.as_ref()),
        state.report.as_ref(),
    )
    .and_then(|r| r.as_ref().err())
    .map(|e| t!(l, "report-failed", error = l.messages.port_error(e)));
    let obs = arrived(previous.and_then(obs_result), obs_result(&state))
        .filter(|result| !result.succeeded())
        .map(|result| l.obs_result(result));
    [update, recording, report, obs]
        .into_iter()
        .flatten()
        .reduce(|a, b| format!("{a}\n\n{b}"))
}

fn content(window: desktop::Window, render: impl Fn() -> View + 'static) -> desktop::Window {
    window.content(move || {
        let window = desktop::current_window();
        desktop::on_reopen(move || window.focus());
        render()
    })
}

fn workspace_window(window: desktop::Window, ui: Workspace) -> desktop::Window {
    let request = move || {
        if ui.error.get_untracked().is_some() {
            desktop::quit();
        } else if ui.state.with_untracked(|s| s.close == CloseState::Open) {
            ui.send(Command::RequestClose);
        }
    };
    desktop::set_quit_request_options(QuitRequestOptions::default().system(true));
    desktop::on_quit_request(request);
    let mut attrs = WindowAttributes::default();
    attrs.close_on_press = Some(false);
    content(
        window.attributes(attrs).on_close_press(move |_| request()),
        move || ui.view(),
    )
}

fn apply_snapshot(ui: Workspace, snapshot: Snapshot) {
    let state = &snapshot.state;
    let confirm = state.close == CloseState::Confirm
        && ui
            .state
            .with_untracked(|previous| previous.close != CloseState::Confirm);
    // 快照可能合并。控制线程会在排队的编辑之后复核，不能只在首次就绪时请求。
    if state.ready_to_restart() {
        ui.send(Command::RestartAfterUpdate);
    }
    ui.sync(snapshot);
    if confirm {
        let l = ui.locale();
        let detail = ui.state.with_untracked(|s| {
            [
                s.is_recording().then(|| t!(l, "exit-recording")),
                s.settings.dirty.then(|| t!(l, "exit-unsaved")),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("\n")
        });
        let answer = alert_dialog()
            .title(t!(l, "exit-title"))
            .description(detail)
            .cancel("cancel", t!(l, "cancel"))
            .destructive("quit", t!(l, "exit-app"))
            .close_on_escape(true)
            .show();
        spawn(async move {
            let quit = answer
                .await
                .is_ok_and(|a| a.action.as_deref() == Some("quit"));
            if !quit {
                desktop::cancel_quit_request();
            }
            ui.send(Command::AnswerClose(quit));
        });
    }
}
