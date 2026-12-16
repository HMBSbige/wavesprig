use std::sync::LazyLock;

use wavesprig_core::{ProcessIdentity, Qpc, QpcFrequency};
use windows::{
    Win32::{
        Foundation::{ERROR_INVALID_PARAMETER, FILETIME, HANDLE, STILL_ACTIVE},
        System::{
            Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
            Threading::{
                GetCurrentProcess, GetExitCodeProcess, GetProcessTimes, OpenProcess,
                PROCESS_QUERY_LIMITED_INFORMATION,
            },
        },
    },
    core::Owned,
};

/// 当前 QPC。不分配、不加锁，可在实时路径调用。
pub fn qpc_now() -> Qpc {
    let mut ticks = 0;
    // SAFETY: 输出指针有效。
    let _ = unsafe { QueryPerformanceCounter(&mut ticks) };
    Qpc::from_ticks(ticks as u64)
}

pub fn qpc_frequency() -> QpcFrequency {
    static FREQUENCY: LazyLock<QpcFrequency> = LazyLock::new(|| {
        let mut hz = 0;
        // SAFETY: 输出指针有效。
        let _ = unsafe { QueryPerformanceFrequency(&mut hz) };
        QpcFrequency::new(hz as u64).expect("QueryPerformanceFrequency is always positive")
    });
    *FREQUENCY
}

pub(crate) fn current_process() -> ProcessIdentity {
    static CURRENT: LazyLock<ProcessIdentity> = LazyLock::new(|| {
        // SAFETY: 当前进程伪句柄始终有效。
        let process = unsafe { GetCurrentProcess() };
        ProcessIdentity {
            pid: std::process::id(),
            created: creation_time(process).expect("querying the own process times cannot fail"),
        }
    });
    *CURRENT
}

/// 无权查询时按存活处理；提供创建时间时还须排除 PID 复用。
pub fn is_process_alive(pid: u32, created: Option<u64>) -> bool {
    // SAFETY: 仅申请查询权限，不允许子进程继承。
    let handle = match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
        // SAFETY: OpenProcess 成功时移交独占句柄。
        Ok(process) => unsafe { Owned::new(process) },
        Err(e) => return e.code() != ERROR_INVALID_PARAMETER.to_hresult(),
    };
    let mut code = 0;
    // SAFETY: 句柄有查询权限，输出指针有效。退出码为 STILL_ACTIVE 时保守视为存活。
    if unsafe { GetExitCodeProcess(*handle, &mut code) }.is_ok() && code != STILL_ACTIVE.0 as u32 {
        return false;
    }
    created.is_none_or(|expected| creation_time(*handle).is_none_or(|actual| actual == expected))
}

fn creation_time(process: HANDLE) -> Option<u64> {
    let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: 句柄具有查询权限，输出指针有效。
    unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) }.ok()?;
    Some(u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime))
}
