//! Windows 音频与部署端口适配，以及桌面应用所需的系统查询。

#[cfg(not(all(windows, target_pointer_width = "64")))]
compile_error!(
    "wavesprig-win only supports 64-bit Windows: registry tree deletion takes no view argument and relies on a 64-bit process"
);

mod apo;
mod component;
mod dll;
mod effects;
mod endpoints;
mod error;
mod http;
mod icon;
mod identity;
mod modules;
mod playback;
mod process;
mod protection;
mod registry;
mod services;
mod sessions;
mod state;
mod trust;
mod version;

pub use apo::check_apo;
pub use component::RegistryComponentRegistry;
pub use dll::replace_dll;
pub use effects::RegistryEffectStore;
pub use endpoints::{
    EndpointEvent, EndpointInfo, EndpointWatcher, Endpoints, PeakMeter, VolumeLevel, VolumeWatcher,
};
pub use error::{io_error, port_error};
pub use http::http_get;
pub use icon::{RgbaImage, shield_icon};
pub use identity::{
    ElevatedExit, ReaderSidError, current_user_sid, run_elevated, validate_reader_sid,
};
pub use modules::LoadedModules;
pub use playback::{Player, PlayerError, PlayerFeed, raw_supported};
pub use process::{
    NamedMutex, activate_window, is_elevated, local_time, music_folder, program_files,
    system_folder, ui_languages,
};
pub use protection::RegistryAudioProtection;
pub use registry::{Hive, RegistryLayout, RegistryView, read_registry_string};
pub use services::AudioServiceControl;
pub use sessions::SessionScanner;
pub use state::RegistryStateStore;
pub use trust::dll_signature;
pub use version::file_version;

/// # Safety
/// 调用方转交 COM 任务分配器分配、以 NUL 结尾的字符串。
unsafe fn take_com_string(text: windows::core::PWSTR) -> windows::core::Result<String> {
    if text.is_null() {
        return Err(windows::core::Error::from_hresult(
            windows::Win32::Foundation::E_POINTER,
        ));
    }
    // SAFETY: 按调用约定在释放前复制，包括解码失败路径。
    unsafe {
        let result = text.to_string();
        windows::Win32::System::Com::CoTaskMemFree(Some(text.0.cast()));
        Ok(result?)
    }
}
