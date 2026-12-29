//! Windows 音频与部署端口适配，以及桌面应用所需的系统查询。

#[cfg(not(all(windows, target_pointer_width = "64")))]
compile_error!(
    "wavesprig-win only supports 64-bit Windows: registry access relies on the native 64-bit view"
);

mod apo;
mod component;
mod confirmations;
mod dll;
mod effects;
mod endpoints;
mod error;
mod http;
mod identity;
mod mmcss;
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
pub use confirmations::StreamConfirmations;
#[cfg(any(test, feature = "testing"))]
pub use confirmations::testing::TestEndpoint;
pub use dll::{dll_matches, replace_dll};
pub use endpoints::{
    EndpointEvent, EndpointInfo, EndpointWatcher, Endpoints, PeakMeter, VolumeLevel, VolumeWatcher,
};
pub use error::{io_error, port_error};
pub use http::http_get;
pub use identity::{
    ElevatedExit, ReaderSidError, current_user_sid, run_elevated, validate_reader_sid,
};
pub use mmcss::Mmcss;
pub use modules::LoadedModules;
pub use playback::{Player, PlayerError, PlayerFeed, raw_supported};
pub use process::{
    NamedMutex, is_elevated, local_timestamp, music_folder, program_files, system_folder,
    ui_languages,
};
pub use registry::{Hive, RegistryStore, RegistryView, read_registry_string};
pub use services::AudioServiceControl;
pub use sessions::SessionScanner;
pub use trust::dll_signature;
pub use version::file_version;

/// # Safety
/// 调用方转交 COM 任务分配器分配、以 NUL 结尾的字符串。
unsafe fn take_com_string(text: windows::core::PWSTR) -> windows::core::Result<String> {
    if text.is_null() {
        return Err(windows::Win32::Foundation::E_POINTER.into());
    }
    // SAFETY: 按调用约定在释放前复制，包括解码失败路径。
    unsafe {
        let result = text.to_string();
        windows::Win32::System::Com::CoTaskMemFree(Some(text.0.cast()));
        Ok(result?)
    }
}
