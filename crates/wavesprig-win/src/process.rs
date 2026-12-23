use std::path::PathBuf;
use std::time::Duration;

use windows::Win32::Foundation::{
    E_UNEXPECTED, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Globalization::{GetUserPreferredUILanguages, MUI_LANGUAGE_NAME};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, OpenProcessToken, ReleaseMutex, WaitForSingleObject,
};
use windows::Win32::UI::Shell::{
    FOLDERID_Music, FOLDERID_ProgramFiles, FOLDERID_System, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindow,
};
use windows::core::{GUID, HSTRING, Owned, PWSTR};

pub(super) fn process_token() -> windows::core::Result<Owned<HANDLE>> {
    let mut token = Owned::default();
    // SAFETY: 进程伪句柄仅借用；返回的查询令牌由 Owned 关闭。
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut *token)? };
    Ok(token)
}

pub fn is_elevated() -> windows::core::Result<bool> {
    let token = process_token()?;
    let mut elevation = TOKEN_ELEVATION::default();
    let mut needed = 0;
    // SAFETY: 令牌有查询权限，输出缓冲匹配 TOKEN_ELEVATION。
    unsafe {
        GetTokenInformation(
            *token,
            TokenElevation,
            Some((&raw mut elevation).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &raw mut needed,
        )?;
    }
    Ok(elevation.TokenIsElevated != 0)
}

pub struct NamedMutex(Owned<HANDLE>);

impl NamedMutex {
    /// 超时返回 None；上一持有者异常退出时已获得所有权。
    pub fn acquire(name: &str, timeout: Duration) -> windows::core::Result<Option<Self>> {
        // SAFETY: 默认安全描述符；名称为以 NUL 结尾的宽字符串。
        let handle = unsafe { Owned::new(CreateMutexW(None, false, &HSTRING::from(name))?) };
        let millis = timeout.as_millis().min(u128::from(u32::MAX - 1)) as u32;
        // SAFETY: 句柄有效；超时为有限值。
        match unsafe { WaitForSingleObject(*handle, millis) } {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Some(Self(handle))),
            WAIT_TIMEOUT => Ok(None),
            _ => Err(windows::core::Error::from_thread()),
        }
    }
}

impl Drop for NamedMutex {
    fn drop(&mut self) {
        // SAFETY: 本线程持有该互斥量；释放后关闭句柄。
        _ = unsafe { ReleaseMutex(*self.0) };
    }
}

/// 查询真实位置，不读取可被调用方篡改的环境变量。
fn known_folder(id: &GUID) -> windows::core::Result<PathBuf> {
    // SAFETY: SHGetKnownFolderPath 返回 COM 分配的字符串并转交所有权。
    unsafe {
        crate::take_com_string(SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None)?).map(PathBuf::from)
    }
}

pub fn program_files() -> windows::core::Result<PathBuf> {
    known_folder(&FOLDERID_ProgramFiles)
}

pub fn system_folder() -> windows::core::Result<PathBuf> {
    known_folder(&FOLDERID_System)
}

pub fn music_folder() -> windows::core::Result<PathBuf> {
    known_folder(&FOLDERID_Music)
}

/// 本地时间，形如 `20260131-235959`，可用于文件名。
pub fn local_timestamp() -> String {
    // SAFETY: 只填写返回的结构体。
    let t = unsafe { GetLocalTime() };
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    )
}

pub fn ui_languages() -> windows::core::Result<Vec<String>> {
    let (mut count, mut len) = (0, 0);
    // SAFETY: 先以空缓冲区查询所需长度（含结尾的两个 NUL）。
    unsafe { GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &raw mut count, None, &raw mut len)? };
    let mut buffer = vec![0u16; len as usize];
    // SAFETY: 缓冲区长度如实给出。
    unsafe {
        GetUserPreferredUILanguages(
            MUI_LANGUAGE_NAME,
            &raw mut count,
            Some(PWSTR(buffer.as_mut_ptr())),
            &raw mut len,
        )?;
    }
    Ok(buffer
        .get(..len as usize)
        .ok_or(E_UNEXPECTED)?
        .split(|&c| c == 0)
        .filter(|tag| !tag.is_empty())
        .map(String::from_utf16_lossy)
        .collect())
}

pub fn activate_window(title: &str) {
    // SAFETY: 标题为以 NUL 结尾的宽字符串；窗口句柄只用于本次调用，失效时各函数返回失败。
    unsafe {
        let Ok(window) = FindWindowW(None, &HSTRING::from(title)) else {
            return;
        };
        if IsIconic(window).as_bool() {
            _ = ShowWindow(window, SW_RESTORE);
        }
        _ = SetForegroundWindow(window);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mutex_is_exclusive_across_handles() {
        let name = format!(r"Local\WaveSprigTest-{}", std::process::id());
        let held = NamedMutex::acquire(&name, Duration::ZERO).unwrap().unwrap();
        let other = std::thread::spawn(move || {
            NamedMutex::acquire(&name, Duration::from_millis(10))
                .unwrap()
                .is_none()
        });
        assert!(other.join().unwrap());
        drop(held);
    }

    #[test]
    fn known_folders_exist() {
        assert!(program_files().unwrap().is_dir());
        assert!(system_folder().unwrap().join("ntdll.dll").is_file());
        assert!(music_folder().unwrap().is_absolute());
    }
}
