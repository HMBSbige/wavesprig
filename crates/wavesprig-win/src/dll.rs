use std::fs;
use std::io::{self, Write};
use std::path::Path;

use tempfile::NamedTempFile;
use wavesprig_deploy::ports::PortError;

use crate::io_error;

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
