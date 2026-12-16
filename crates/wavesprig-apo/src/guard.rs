//! FFI 边界的 panic 兜底。

use std::{
    any::Any,
    cell::Cell,
    panic::{self, AssertUnwindSafe},
    sync::Once,
};

use windows::Win32::Foundation::E_UNEXPECTED;

use crate::etw::{self, Level};

thread_local! {
    static REALTIME: Cell<bool> = const { Cell::new(false) };
}

/// 仅替换 DLL 静态链接的 std 钩子，避免实时回调 panic 时格式化和写输出。
pub(crate) fn install_hook() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let previous = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            if !REALTIME.get() {
                previous(info);
            }
        }));
    });
}

pub(crate) fn control<R>(fallback: R, f: impl FnOnce() -> R) -> R {
    panic::catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|payload| {
        etw::write(
            Level::Error,
            "Panic",
            None,
            E_UNEXPECTED,
            message(&*payload),
        );
        fallback
    })
}

pub(crate) fn realtime<R>(fallback: R, f: impl FnOnce() -> R) -> R {
    let outer = REALTIME.replace(true);
    let result = panic::catch_unwind(AssertUnwindSafe(f)).unwrap_or(fallback);
    REALTIME.set(outer);
    result
}

fn message(payload: &(dyn Any + Send)) -> &str {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("non-string panic")
}
