#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use eframe::egui::ViewportBuilder;
use eframe::egui_wgpu::{WgpuConfiguration, WgpuSetup, WgpuSetupCreateNew};
use eframe::wgpu::{Backends, PowerPreference};
use wavesprig_app::{App, icon};
use wavesprig_control::{Config, Instance, WINDOW_TITLE};

fn main() -> eframe::Result {
    let Some(_instance) = Instance::acquire() else {
        return Ok(());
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
            .with_icon(icon::icon()),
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
        Box::new(|cc| Ok(Box::new(App::new(&cc.egui_ctx, Config::system())))),
    )
}
