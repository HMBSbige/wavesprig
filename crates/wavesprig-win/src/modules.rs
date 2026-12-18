//! 判断 DLL 是否仍被某个进程加载，只读。

use std::fs::OpenOptions;
use std::io::{self, ErrorKind};
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;

use wavesprig_deploy::ports::{ModuleProbe, PortError};
use windows::Win32::Foundation::ERROR_SHARING_VIOLATION;
use windows::Win32::Storage::FileSystem::{
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_DATA,
};

use crate::error::io_error;

/// 映射为映像时系统拒绝写数据访问。其他原因的共享冲突也保守地按已加载处理。
pub struct LoadedModules;

fn mapped_as_image(path: &Path) -> io::Result<bool> {
    let opened = OpenOptions::new()
        .access_mode(FILE_WRITE_DATA.0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).0)
        .open(path);
    match opened {
        Ok(_) => Ok(false),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION.0.cast_signed()) => Ok(true),
        Err(e) => Err(e),
    }
}

impl ModuleProbe for LoadedModules {
    fn is_loaded(&self, path: &str) -> Result<bool, PortError> {
        mapped_as_image(Path::new(path))
            .map_err(|e| io_error(format_args!("check whether {path} is loaded"), &e))
    }
}
