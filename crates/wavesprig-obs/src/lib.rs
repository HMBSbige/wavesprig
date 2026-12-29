//! OBS 音源插件。单元测试不链接 obs.dll，宿主集成由 libobs 测试覆盖。

use std::ffi::CString;

fn cstring(text: impl Into<Vec<u8>>) -> CString {
    let mut bytes = text.into();
    bytes.retain(|&b| b != 0);
    CString::new(bytes).unwrap_or_default()
}

#[cfg(not(test))]
mod data;
#[cfg(not(test))]
mod ffi;
#[cfg(not(test))]
mod page;
mod scene;
#[cfg(not(test))]
mod source;
mod status;
mod text;

#[cfg(not(test))]
mod exports {
    use std::ffi::{CStr, c_char, c_int};
    use std::panic::{self, AssertUnwindSafe};

    use crate::ffi::{self, ObsModule};
    use crate::{cstring, page, source, text};

    pub(super) fn log(level: c_int, message: &str) {
        let text = cstring(format!("[wavesprig] {message}"));
        // SAFETY: 格式串只含一个 %s，对应以 NUL 结尾的字符串。
        unsafe { ffi::blog(level, c"%s".as_ptr(), text.as_ptr()) };
    }

    // panic 不得越过 C 回调边界。
    pub(super) fn guard<T>(fallback: T, body: impl FnOnce() -> T) -> T {
        panic::catch_unwind(AssertUnwindSafe(body)).unwrap_or_else(|payload| {
            let message = payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                .unwrap_or_default();
            let _ =
                panic::catch_unwind(|| log(ffi::LOG_ERROR, &format!("internal error: {message}")));
            fallback
        })
    }

    /// libobs 要求导出；本插件不需要模块指针。
    #[unsafe(no_mangle)]
    pub(crate) extern "C" fn obs_module_set_pointer(_module: *mut ObsModule) {}

    #[unsafe(no_mangle)]
    pub(crate) extern "C" fn obs_module_ver() -> u32 {
        ffi::LIBOBS_API_VER
    }

    #[unsafe(no_mangle)]
    pub(crate) extern "C" fn obs_module_load() -> bool {
        guard(false, || {
            if let Err(error) = page::start_release_worker() {
                log(
                    ffi::LOG_ERROR,
                    &format!("can't start observer release worker: {error}"),
                );
                return false;
            }
            source::register();
            log(
                ffi::LOG_INFO,
                concat!("loaded, version ", env!("CARGO_PKG_VERSION")),
            );
            true
        })
    }

    #[unsafe(no_mangle)]
    pub(crate) extern "C" fn obs_module_unload() {
        guard((), || {
            page::stop_release_worker();
            log(ffi::LOG_INFO, "unloaded");
        });
    }

    /// # Safety
    ///
    /// `locale` 为空或是以 NUL 结尾的字符串（libobs 传入当前语言，如 `zh-CN`）。
    #[unsafe(no_mangle)]
    pub(crate) unsafe extern "C" fn obs_module_set_locale(locale: *const c_char) {
        guard((), || {
            if !locale.is_null() {
                // SAFETY: libobs 的非空语言标签以 NUL 结尾，在回调期间有效。
                text::set_locale(&unsafe { CStr::from_ptr(locale) }.to_string_lossy());
            }
        });
    }

    #[unsafe(no_mangle)]
    pub(crate) extern "C" fn obs_module_name() -> *const c_char {
        c"WaveSprig".as_ptr()
    }

    #[unsafe(no_mangle)]
    pub(crate) extern "C" fn obs_module_description() -> *const c_char {
        guard(c"WaveSprig".as_ptr(), || {
            text::current().module_description.as_ptr()
        })
    }

    #[unsafe(no_mangle)]
    pub(crate) extern "C" fn obs_module_author() -> *const c_char {
        c"WaveSprig".as_ptr()
    }
}

#[cfg(not(test))]
use exports::{guard, log};

#[test]
fn interior_nuls_do_not_truncate_obs_text() {
    assert_eq!(cstring("\0扬声器\0USB\0").as_c_str(), c"扬声器USB");
}
