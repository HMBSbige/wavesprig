use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;

use tempfile::NamedTempFile;
use wavesprig_deploy::ports::PortError;

use crate::io_error;

/// 注册路径不一定指向预期的 DLL；多读一个字节即可排除前缀相同的更大文件。
pub fn dll_matches(path: &Path, expected: &[u8]) -> io::Result<bool> {
    let mut file = fs::File::open(path)?.take(expected.len() as u64 + 1);
    let mut actual = Vec::with_capacity(expected.len() + 1);
    file.read_to_end(&mut actual)?;
    Ok(actual == expected)
}

pub fn replace_dll(path: &Path, data: &[u8]) -> Result<(), PortError> {
    let dir = path
        .parent()
        .ok_or_else(|| PortError::other("missing DLL directory"))?;
    let fail = |e: io::Error| io_error(format_args!("write {}", path.display()), &e);
    fs::create_dir_all(dir).map_err(fail)?;
    let mut temp = NamedTempFile::new_in(dir).map_err(fail)?;
    temp.write_all(data).map_err(fail)?;
    temp.as_file().sync_all().map_err(fail)?;
    temp.persist(path).map_err(|e| fail(e.error))?;
    Ok(())
}
