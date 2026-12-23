//! 系统错误转为部署端口的 [`PortError`]：上下文与系统说明都用英文，附系统错误码。

use std::fmt::Display;
use std::io;

use wavesprig_deploy::ports::{PortError, PortErrorKind};
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, HMODULE, WIN32_ERROR};
use windows::Win32::System::Diagnostics::Debug::{
    FORMAT_MESSAGE_FROM_HMODULE, FORMAT_MESSAGE_FROM_SYSTEM, FORMAT_MESSAGE_IGNORE_INSERTS,
    FormatMessageW,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::core::{HRESULT, PWSTR, w};

/// `MAKELANGID(LANG_ENGLISH, SUBLANG_ENGLISH_US)`。
const ENGLISH: u32 = 0x0409;

fn english_message(code: HRESULT) -> Option<String> {
    let code = code.0.cast_unsigned();
    format_message(None, code).or_else(|| {
        // WinINet 的错误说明不在系统消息表中；能产生这类错误时该模块已加载。
        // SAFETY: 模块名为以 NUL 结尾的常量宽字符串。
        let module = unsafe { GetModuleHandleW(w!("wininet.dll")) }.ok()?;
        format_message(Some(module), code & 0xffff)
    })
}

fn format_message(module: Option<HMODULE>, id: u32) -> Option<String> {
    let source = module.map_or(FORMAT_MESSAGE_FROM_SYSTEM, |_| FORMAT_MESSAGE_FROM_HMODULE);
    let mut buffer = [0u16; 512];
    // SAFETY: 模块在调用期间保持加载；缓冲区可写且长度如实给出；IGNORE_INSERTS 时不读取插入参数。
    let len = unsafe {
        FormatMessageW(
            source | FORMAT_MESSAGE_IGNORE_INSERTS,
            module.map(|module| module.0.cast_const()),
            id,
            ENGLISH,
            PWSTR(buffer.as_mut_ptr()),
            buffer.len() as u32,
            None,
        )
    };
    let text = String::from_utf16_lossy(buffer.get(..len as usize)?);
    let text = text.trim_end();
    (!text.is_empty()).then(|| text.trim_end_matches('.').to_owned())
}

pub fn port_error(context: impl Display, error: &windows::core::Error) -> PortError {
    let code = error.code();
    let kind = if code == ERROR_ACCESS_DENIED.to_hresult() {
        PortErrorKind::AccessDenied
    } else {
        PortErrorKind::Other
    };
    let detail = match english_message(code) {
        Some(message) => format!("{context}: {message}"),
        None => context.to_string(),
    };
    PortError::new(kind, detail).with_code(code.0.cast_unsigned())
}

pub fn io_error(context: impl Display, error: &io::Error) -> PortError {
    let kind = match error.kind() {
        io::ErrorKind::PermissionDenied => PortErrorKind::AccessDenied,
        io::ErrorKind::TimedOut => PortErrorKind::Timeout,
        _ => PortErrorKind::Other,
    };
    match error.raw_os_error() {
        Some(code) => {
            let code = WIN32_ERROR(code.cast_unsigned()).to_hresult();
            let message = english_message(code).unwrap_or_else(|| error.kind().to_string());
            PortError::new(kind, format!("{context}: {message}")).with_code(code.0.cast_unsigned())
        }
        None => PortError::new(kind, format!("{context}: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_carry_english_detail_and_code() {
        let denied = io_error("write x", &io::Error::from_raw_os_error(5));
        assert_eq!(denied.kind, PortErrorKind::AccessDenied);
        assert_eq!(denied.code, Some(0x8007_0005));
        assert!(denied.message.starts_with("write x"), "{denied}");
        assert!(denied.message.is_ascii(), "{denied}");
        let custom = io_error("read y", &io::Error::other("bad header"));
        assert_eq!(
            (custom.code, custom.message.as_str()),
            (None, "read y: bad header")
        );
        let error = port_error(
            "open AudioSrv",
            &windows::core::Error::from_hresult(ERROR_ACCESS_DENIED.to_hresult()),
        );
        assert_eq!(error.kind, PortErrorKind::AccessDenied);
        assert!(error.to_string().ends_with("(0x80070005)"), "{error}");
    }
}
