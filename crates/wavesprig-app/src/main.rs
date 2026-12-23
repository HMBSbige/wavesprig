#![forbid(unsafe_code)]
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::process::ExitCode;

use eframe::egui::ViewportBuilder;
use eframe::egui_wgpu::{WgpuConfiguration, WgpuSetup, WgpuSetupCreateNew};
use eframe::wgpu::{Backends, PowerPreference};
use wavesprig_app::{App, logo};
use wavesprig_control::{Config, Instance, WINDOW_TITLE};
use wavesprig_setup::SETUP_ARG;

static APO: &[u8] = include_bytes!(env!("WAVESPRIG_APO_DLL", "请使用 cargo xtask build 构建"));
static OBS: &[u8] = include_bytes!(env!("WAVESPRIG_OBS_DLL", "请使用 cargo xtask build 构建"));

fn main() -> eframe::Result<ExitCode> {
    // 提权子进程必须在 GUI 单实例检查之前分流。
    let mut args = std::env::args_os();
    if args.nth(1).is_some_and(|arg| arg == SETUP_ARG) {
        return Ok(wavesprig_setup::run(args, APO));
    }
    let Some(instance) = Instance::acquire() else {
        return Ok(ExitCode::SUCCESS);
    };
    // 只初始化一套图形后端，避免额外加载驱动或唤醒独显。
    let mut wgpu = WgpuSetupCreateNew::without_display_handle();
    wgpu.instance_descriptor.backends = Backends::from_env().unwrap_or(Backends::DX12);
    wgpu.power_preference = PowerPreference::from_env().unwrap_or(PowerPreference::LowPower);
    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title(WINDOW_TITLE)
            .with_inner_size([1100.0, 720.0])
            .with_min_inner_size([900.0, 600.0])
            .with_icon(logo::icon()),
        // 字体回退由界面按简体中文自行安装。
        system_font_fallback: false,
        wgpu_options: WgpuConfiguration {
            wgpu_setup: WgpuSetup::CreateNew(wgpu),
            ..Default::default()
        },
        ..Default::default()
    };
    eframe::run_native(
        WINDOW_TITLE,
        options,
        Box::new(|cc| {
            Ok(Box::new(App::new(
                &cc.egui_ctx,
                instance,
                Config::system(APO, OBS),
            )))
        }),
    )?;
    Ok(ExitCode::SUCCESS)
}
