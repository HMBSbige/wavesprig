use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::time::Duration;

use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW,
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateEventW, CreateWaitableTimerExW, INFINITE,
    ResetEvent, SetEvent, SetWaitableTimer, TIMER_ALL_ACCESS, WaitForMultipleObjects,
};
use windows::core::{Error, Result, w};

fn raw(handle: &OwnedHandle) -> HANDLE {
    HANDLE(handle.as_raw_handle())
}

/// 手动重置的无名事件。
pub(crate) struct Event(OwnedHandle);

impl Event {
    pub(crate) fn new() -> Result<Self> {
        // SAFETY: 无名事件，不需要安全属性；新句柄交由 OwnedHandle 关闭。
        unsafe {
            CreateEventW(None, true, false, None).map(|h| Self(OwnedHandle::from_raw_handle(h.0)))
        }
    }

    pub(crate) fn set(&self) {
        // SAFETY: self 持有有效的事件句柄。
        let _ = unsafe { SetEvent(raw(&self.0)) };
    }

    pub(crate) fn reset(&self) {
        // SAFETY: self 持有有效的事件句柄。
        let _ = unsafe { ResetEvent(raw(&self.0)) };
    }
}

/// 一次性相对定时器，避免系统时间调整影响唤醒。
pub(crate) struct Timer(OwnedHandle);

impl Timer {
    pub(crate) fn new() -> Result<Self> {
        // SAFETY: 无名定时器不需要安全属性，新句柄由 OwnedHandle 独占。
        unsafe {
            CreateWaitableTimerExW(
                None,
                None,
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
            .map(|h| Self(OwnedHandle::from_raw_handle(h.0)))
        }
    }

    /// 等待 `delay` 到期或 `stop` 置位；后者返回 `true`。
    pub(crate) fn wait(&self, delay: Duration, stop: &Event) -> Result<bool> {
        // 负值表示相对时间，单位 100 ns。
        let due = -i64::try_from(delay.as_nanos() / 100).unwrap_or(i64::MAX);
        // SAFETY: 句柄有效；不使用完成例程。
        unsafe { SetWaitableTimer(raw(&self.0), &raw const due, 0, None, None, false) }?;
        let handles = [raw(&stop.0), raw(&self.0)];
        // SAFETY: 两个句柄在等待期间都有效。
        let result = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
        match result.0.wrapping_sub(WAIT_OBJECT_0.0) {
            0 => Ok(true),
            1 => Ok(false),
            _ => Err(Error::from_thread()),
        }
    }
}

pub(crate) struct Mmcss(HANDLE);

impl Mmcss {
    pub(crate) fn join() -> Result<Self> {
        let mut index = 0;
        // SAFETY: 任务名是系统预置的以 NUL 结尾的字符串，输出指针有效。
        unsafe { AvSetMmThreadCharacteristicsW(w!("Audio"), &raw mut index) }.map(Self)
    }
}

impl Drop for Mmcss {
    fn drop(&mut self) {
        // SAFETY: 句柄来自本线程的 AvSetMmThreadCharacteristicsW，只退出一次。
        let _ = unsafe { AvRevertMmThreadCharacteristics(self.0) };
    }
}

/// 初始化成功（含 S_FALSE）才在同一线程上配对注销。
pub(crate) struct ComApartment(bool);

impl ComApartment {
    pub(crate) fn multithreaded() -> Self {
        // SAFETY: 在本线程初始化 COM，不传保留参数。
        Self(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: 与本线程成功的 CoInitializeEx 配对；COM 对象已先于本对象释放。
            unsafe { CoUninitialize() };
        }
    }
}
