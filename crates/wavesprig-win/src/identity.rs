//! 当前用户 SID、读者 SID 校验与提权启动。

use std::iter::repeat_n;
use std::mem::size_of;
use std::path::Path;

use windows::Win32::Foundation::{
    ERROR_CANCELLED, ERROR_INSUFFICIENT_BUFFER, HLOCAL, WAIT_OBJECT_0,
};
use windows::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSidToSidW};
use windows::Win32::Security::{GetTokenInformation, IsValidSid, PSID, TOKEN_USER, TokenUser};
use windows::Win32::System::Registry::KEY_QUERY_VALUE;
use windows::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessId, INFINITE, WaitForSingleObject,
};
use windows::Win32::UI::Shell::{
    SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::{HSTRING, Owned, PCWSTR, PWSTR, w};

use wavesprig_deploy::ports::PortError;

use crate::error::port_error;
use crate::registry::{Hive, open_optional};

fn sid_to_string(sid: PSID) -> windows::core::Result<String> {
    let mut text = PWSTR::null();
    // SAFETY: sid 有效；输出字符串由 LocalFree 释放。
    unsafe {
        ConvertSidToStringSidW(sid, &raw mut text)?;
        let _allocation = Owned::new(HLOCAL(text.0.cast()));
        Ok(text.to_string()?)
    }
}

pub fn current_user_sid() -> windows::core::Result<String> {
    let token = crate::process::process_token()?;
    let mut needed = 0;
    // SAFETY: 先以空缓冲区查询所需大小。
    match unsafe { GetTokenInformation(*token, TokenUser, None, 0, &raw mut needed) } {
        Err(e) if e.code() == ERROR_INSUFFICIENT_BUFFER.to_hresult() => {}
        other => other?,
    }
    let mut buffer = vec![0u64; (needed as usize).div_ceil(size_of::<u64>())];
    // SAFETY: 缓冲区足够大且对齐；TOKEN_USER 中的 SID 指向缓冲区内部，在 buffer 存活期间有效。
    unsafe {
        GetTokenInformation(
            *token,
            TokenUser,
            Some(buffer.as_mut_ptr().cast()),
            needed,
            &raw mut needed,
        )?;
        sid_to_string((*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReaderSidError {
    #[error("malformed SID: {0}")]
    Malformed(String),
    #[error("{0} is not a user account SID")]
    NotUserAccount(String),
    #[error("{0} has no user profile on this computer")]
    NoLocalProfile(String),
    #[error("cannot read the profile list: {0}")]
    Registry(PortError),
}

const PROFILE_LIST: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList";

/// 只允许有配置文件的本地、域或 Entra ID 用户 SID，拒绝别名和非规范写法。
pub fn validate_reader_sid(sid: &str) -> Result<(), ReaderSidError> {
    let mut raw = PSID::default();
    // SAFETY: 输入为以 NUL 结尾的宽字符串；输出 SID 由 LocalFree 释放。
    let canonical = unsafe {
        ConvertStringSidToSidW(&HSTRING::from(sid), &raw mut raw)
            .map_err(|_| ReaderSidError::Malformed(sid.into()))?;
        let _allocation = Owned::new(HLOCAL(raw.0));
        if !IsValidSid(raw).as_bool() {
            return Err(ReaderSidError::Malformed(sid.into()));
        }
        sid_to_string(raw).map_err(|_| ReaderSidError::Malformed(sid.into()))?
    };
    if canonical != sid {
        return Err(ReaderSidError::Malformed(sid.into()));
    }
    if !["S-1-5-21-", "S-1-12-1-"]
        .iter()
        .any(|p| sid.starts_with(p))
    {
        return Err(ReaderSidError::NotUserAccount(sid.into()));
    }
    let profile = open_optional(
        Hive::LocalMachine,
        &format!(r"{PROFILE_LIST}\{sid}"),
        KEY_QUERY_VALUE,
    )
    .map_err(|e| ReaderSidError::Registry(port_error(PROFILE_LIST, &e)))?;
    profile
        .map(drop)
        .ok_or_else(|| ReaderSidError::NoLocalProfile(sid.into()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElevatedExit {
    /// `pid` 用于核对该进程保存的结果（如部署助手的 `LastOperation`）确属这一次启动。
    Exited { pid: u32, code: u32 },
    /// 用户在 UAC 提示中取消。
    Cancelled,
}

pub fn run_elevated<S: AsRef<str>>(
    program: &Path,
    args: &[S],
) -> windows::core::Result<ElevatedExit> {
    let file = HSTRING::from(program);
    let parameters = HSTRING::from(command_line(args));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(parameters.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    // SAFETY: info 及其引用的字符串在调用期间有效；结构大小已填写。
    match unsafe { ShellExecuteExW(&raw mut info) } {
        Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => return Ok(ElevatedExit::Cancelled),
        other => other?,
    }
    // SAFETY: SEE_MASK_NOCLOSEPROCESS 将可同步、查询的进程句柄交给调用方。
    unsafe {
        let process = Owned::new(info.hProcess);
        let pid = GetProcessId(*process);
        if pid == 0 || WaitForSingleObject(*process, INFINITE) != WAIT_OBJECT_0 {
            return Err(windows::core::Error::from_thread());
        }
        let mut code = 0;
        GetExitCodeProcess(*process, &raw mut code)?;
        Ok(ElevatedExit::Exited { pid, code })
    }
}

/// 按 `CommandLineToArgvW` 的规则拼接参数。
fn command_line<S: AsRef<str>>(args: &[S]) -> String {
    let mut line = String::new();
    for arg in args {
        if !line.is_empty() {
            line.push(' ');
        }
        let arg = arg.as_ref();
        if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\u{b}', '"']) {
            line.push_str(arg);
            continue;
        }
        line.push('"');
        let mut backslashes = 0;
        for c in arg.chars() {
            match c {
                '\\' => backslashes += 1,
                '"' => {
                    line.extend(repeat_n('\\', backslashes * 2 + 1));
                    line.push('"');
                    backslashes = 0;
                }
                _ => {
                    line.extend(repeat_n('\\', backslashes));
                    line.push(c);
                    backslashes = 0;
                }
            }
        }
        line.extend(repeat_n('\\', backslashes * 2));
        line.push('"');
    }
    line
}

#[cfg(test)]
mod tests {
    use windows::Win32::UI::Shell::CommandLineToArgvW;

    use super::*;

    fn parse(line: &str) -> Vec<String> {
        // 首个参数按程序名规则解析，故前置一个占位程序名。
        let line = HSTRING::from(format!("x.exe {line}"));
        let mut count = 0;
        // SAFETY: 输入以 NUL 结尾；返回的数组由 LocalFree 释放。
        unsafe {
            let argv = CommandLineToArgvW(&line, &raw mut count);
            assert!(!argv.is_null());
            let _allocation = Owned::new(HLOCAL(argv.cast()));
            (1..count as usize)
                .map(|i| (*argv.add(i)).to_string().unwrap())
                .collect()
        }
    }

    #[test]
    fn command_line_round_trips_through_the_system_parser() {
        let args = [
            "plain",
            "",
            "with space",
            r"C:\Program Files\x\",
            r#"quote"inside"#,
            r#"back\\"slash"#,
            r"trailing\\",
            "{0.0.0.00000000}.{abcdef01-2345-4678-9abc-def012345678}",
        ];
        assert_eq!(parse(&command_line(&args)), args);
    }

    #[test]
    fn current_user_sid_is_a_valid_reader() {
        let sid = current_user_sid().unwrap();
        assert!(sid.starts_with("S-1-"), "{sid}");
        // 服务账户等环境下当前用户可能没有配置文件，此时只校验格式之外的错误类型。
        match validate_reader_sid(&sid) {
            Ok(()) | Err(ReaderSidError::NotUserAccount(_) | ReaderSidError::NoLocalProfile(_)) => {
            }
            Err(e) => panic!("{e}"),
        }
    }

    #[test]
    fn reader_sid_rejects_non_users() {
        use ReaderSidError::*;
        for (sid, error) in [
            ("garbage", Malformed as fn(String) -> ReaderSidError),
            ("s-1-5-18", Malformed),
            ("S-1-5-18", NotUserAccount),
            ("S-1-5-32-544", NotUserAccount),
            ("S-1-5-21-1-2-3-424242", NoLocalProfile),
        ] {
            assert_eq!(validate_reader_sid(sid), Err(error(sid.into())), "{sid}");
        }
    }
}
