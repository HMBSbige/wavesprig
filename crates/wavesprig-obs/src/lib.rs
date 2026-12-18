//! OBS 音源插件。单元测试不链接 obs.dll，宿主集成由 libobs 测试覆盖。

use std::ffi::CString;
use std::num::NonZeroU8;

fn cstring(text: impl Into<Vec<u8>>) -> CString {
    CString::new(text).unwrap_or_else(|e| {
        let bytes: Vec<_> = e
            .into_vec()
            .into_iter()
            .filter_map(NonZeroU8::new)
            .collect();
        CString::from(bytes)
    })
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
mod text;

#[cfg(not(test))]
mod exports {
    use std::ffi::{CStr, c_char, c_int};
    use std::panic::{self, AssertUnwindSafe};

    use crate::ffi::{self, ObsModule};
    use crate::{cstring, source, text};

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
        guard((), || log(ffi::LOG_INFO, "unloaded"));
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

    /// 各语言的文字缓存到进程结束，交出的指针始终有效，不在这里释放。
    #[unsafe(no_mangle)]
    pub(crate) extern "C" fn obs_module_free_locale() {}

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
