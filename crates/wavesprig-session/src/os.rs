use std::os::windows::io::{AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::time::Duration;

use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateEventW, CreateWaitableTimerExW, INFINITE,
    SetEvent, SetWaitableTimer, TIMER_ALL_ACCESS, WaitForMultipleObjects,
};
use windows::core::{Error, Result};

fn raw(handle: &OwnedHandle) -> HANDLE {
    HANDLE(handle.as_raw_handle())
}

/// 每个事件只唤醒一个工作线程。
pub(crate) struct Event(OwnedHandle);

impl Event {
    pub(crate) fn new() -> Result<Self> {
        // SAFETY: 无名事件，不需要安全属性；新句柄交由 OwnedHandle 关闭。
        unsafe {
            CreateEventW(None, false, false, None).map(|h| Self(OwnedHandle::from_raw_handle(h.0)))
        }
    }

    pub(crate) fn set(&self) {
        // SAFETY: self 持有有效的事件句柄。
        let _ = unsafe { SetEvent(raw(&self.0)) };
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

    /// 计时器到期或任一事件触发时返回；只有消费外部通知才返回 true。
    pub(crate) fn wait(
        &self,
        delay: Duration,
        wake: &Event,
        notification: Option<BorrowedHandle<'_>>,
    ) -> Result<bool> {
        // 负值表示相对时间，单位 100 ns。
        let due = -i64::try_from(delay.as_nanos() / 100).unwrap_or(i64::MAX);
        // SAFETY: 句柄有效；不使用完成例程。
        unsafe { SetWaitableTimer(raw(&self.0), &raw const due, 0, None, None, false) }?;
        let wake = raw(&wake.0);
        let timer = raw(&self.0);
        // SAFETY: 所有句柄都借用至等待结束。
        let result = unsafe {
            if let Some(event) = notification {
                WaitForMultipleObjects(
                    &[wake, timer, HANDLE(event.as_raw_handle())],
                    false,
                    INFINITE,
                )
            } else {
                WaitForMultipleObjects(&[wake, timer], false, INFINITE)
            }
        };
        match result.0.wrapping_sub(WAIT_OBJECT_0.0) {
            0 | 1 => Ok(false),
            2 => Ok(true),
            _ => Err(Error::from_thread()),
        }
    }
}
