use std::path::Path;

use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW,
};
use windows::core::{HSTRING, w};

const FIXED_SIGNATURE: u32 = 0xfeef_04bd;

pub fn file_version(path: &Path) -> windows::core::Result<Option<[u16; 4]>> {
    let name = HSTRING::from(path);
    // SAFETY: 名称以 NUL 结尾；不需要句柄参数。
    let size = unsafe { GetFileVersionInfoSizeW(&name, None) };
    if size == 0 {
        // 文件不存在等错误与“没有版本资源”都返回 0，前者需要报告。
        std::fs::metadata(path)?;
        return Ok(None);
    }
    let mut data = vec![0u8; size as usize];
    let mut fixed: *mut VS_FIXEDFILEINFO = std::ptr::null_mut();
    let mut len = 0;
    // SAFETY: 缓冲区长 size；返回指针指向其中，检查长度后再读。
    unsafe {
        GetFileVersionInfoW(&name, None, size, data.as_mut_ptr().cast())?;
        if !VerQueryValueW(
            data.as_ptr().cast(),
            w!("\\"),
            (&raw mut fixed).cast(),
            &raw mut len,
        )
        .as_bool()
            || fixed.is_null()
            || (len as usize) < size_of::<VS_FIXEDFILEINFO>()
        {
            return Ok(None);
        }
        let info = fixed.read_unaligned();
        if info.dwSignature != FIXED_SIGNATURE {
            return Ok(None);
        }
        let (ms, ls) = (info.dwFileVersionMS, info.dwFileVersionLS);
        Ok(Some([
            (ms >> 16) as u16,
            ms as u16,
            (ls >> 16) as u16,
            ls as u16,
        ]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_system_dll_version_and_rejects_missing_file() {
        let system = std::env::var_os("SystemRoot").unwrap();
        let kernel = Path::new(&system).join(r"System32\kernel32.dll");
        let version = file_version(&kernel).unwrap().unwrap();
        assert!(version[0] >= 6 && version[2] >= 9200, "{version:?}");
        assert!(file_version(Path::new(r"C:\does\not\exist.dll")).is_err());
    }
}
