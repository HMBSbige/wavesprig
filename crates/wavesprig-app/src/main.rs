#![forbid(unsafe_code)]
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::{process::ExitCode, time::Duration};

use nsh_core::{
    element::{cleanup, desktop},
    prelude::*,
};
use nsh_platform_windows::{AppOptions, AppSource, Root, run_app};
use wavesprig_control::Config;
use wavesprig_setup::SETUP_ARG;
use wavesprig_win::NamedMutex;

const APP_ID: &str = "WaveSprig";

static APO: &[u8] = include_bytes!(env!("WAVESPRIG_APO_DLL", "请使用 cargo xtask build 构建"));
static OBS: &[u8] = include_bytes!(env!("WAVESPRIG_OBS_DLL", "请使用 cargo xtask build 构建"));

struct WaveSprig;

impl Component for WaveSprig {
    type Props = ();
    type Event = NoEvent;

    fn view((): (), _: Scope<NoEvent>) -> impl IntoElement {
        // NSH 转交激活请求失败时会放行新实例；不能让两个控制器同时写设置、部署或更新。
        let config = match NamedMutex::acquire(r"Local\WaveSprig.App", Duration::ZERO) {
            Ok(Some(guard)) => {
                cleanup(move || drop(guard));
                Config::system(APO, OBS)
            }
            Ok(None) => {
                desktop::quit();
                return view().into_element();
            }
            Err(error) => Err(error.to_string()),
        };
        wavesprig_app::window(config).into_element()
    }
}

fn main() -> ExitCode {
    // 提权子进程必须在 GUI 单实例检查之前分流。
    let mut args = std::env::args_os();
    if args.nth(1).is_some_and(|arg| arg == SETUP_ARG) {
        return wavesprig_setup::run(args, APO);
    }
    run_app(
        AppSource::Rust(
            Root::of::<WaveSprig>()
                .app_id(APP_ID)
                .tokens(wavesprig_app::theme_tokens()),
        ),
        AppOptions {
            app_id: APP_ID.into(),
            title: APP_ID.into(),
            single_instance: true,
            ..Default::default()
        },
    )
}
