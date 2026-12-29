use std::fs;
use std::io::{self, Write};
use std::marker::PhantomData;
use std::path::{Path, PathBuf};

use serde::Serialize;
use tempfile::NamedTempFile;

use crate::Settings;

#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error("read {}: {}", path.display(), io_detail(source))]
    Read { path: PathBuf, source: io::Error },
    #[error("{} is corrupt and was left unchanged: {source}", path.display())]
    Corrupt {
        path: PathBuf,
        source: serde_json::Error,
    },
    #[error("{} has unsupported version {found} (supported: {supported})", path.display())]
    UnsupportedVersion {
        path: PathBuf,
        found: serde_json::Value,
        supported: u32,
    },
    #[error("write {}: {}", path.display(), io_detail(source))]
    Write { path: PathBuf, source: io::Error },
    #[error("lock {}: {}", path.display(), io_detail(source))]
    Lock { path: PathBuf, source: io::Error },
}

pub trait Document: Default + Serialize + serde::de::DeserializeOwned {
    const VERSION: u32;

    fn normalize(&mut self) {}

    fn load_from(path: &Path) -> Result<Self, SettingsError> {
        let data = read(path).map_err(|source| read_error(path, source))?;
        Self::decode(path, data.as_deref())
    }

    fn decode(path: &Path, data: Option<&[u8]>) -> Result<Self, SettingsError> {
        let Some(bytes) = data else {
            return Ok(Self::default());
        };
        let corrupt = |source| SettingsError::Corrupt {
            path: path.to_owned(),
            source,
        };
        // 先检查版本，避免把未知格式当作损坏文件重建。
        let document: serde_json::Value = serde_json::from_slice(bytes).map_err(corrupt)?;
        let version = document.get("version").unwrap_or(&serde_json::Value::Null);
        if *version != Self::VERSION {
            return Err(SettingsError::UnsupportedVersion {
                path: path.to_owned(),
                found: version.clone(),
                supported: Self::VERSION,
            });
        }
        let mut parsed: Self = serde_json::from_value(document).map_err(corrupt)?;
        parsed.normalize();
        Ok(parsed)
    }

    fn save_to(&self, path: &Path) -> Result<Vec<u8>, SettingsError> {
        let fail = |source| SettingsError::Write {
            path: path.to_owned(),
            source,
        };
        let json = serde_json::to_vec_pretty(self).map_err(|e| fail(e.into()))?;
        write_atomic(path, &json).map_err(fail)?;
        Ok(json)
    }
}

fn read_error(path: &Path, source: io::Error) -> SettingsError {
    SettingsError::Read {
        path: path.to_owned(),
        source,
    }
}

fn read(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

// 系统错误只显示类别与错误码，避免混入系统语言。
fn io_detail(error: &io::Error) -> String {
    match error.raw_os_error() {
        Some(code) => format!("{} (os error {code})", error.kind()),
        None => error.to_string(),
    }
}

pub(super) fn ensure_parent(path: &Path) -> io::Result<&Path> {
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(dir)?;
    Ok(dir)
}

pub fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    let dir = ensure_parent(path)?;
    let mut temp = NamedTempFile::new_in(dir)?;
    temp.write_all(data)?;
    temp.as_file().sync_all()?;
    let temp = temp.into_temp_path().keep()?;
    // Windows 目标正被读取时 persist 会失败，fs::rename 可用 POSIX 语义替换。
    fs::rename(&temp, path).inspect_err(|_| _ = fs::remove_file(&temp))
}

#[derive(Debug)]
pub struct Watcher<T> {
    path: PathBuf,
    content: Result<Option<Vec<u8>>, io::ErrorKind>,
    document: PhantomData<T>,
}

impl<T: Document> Watcher<T> {
    /// 监视基线和返回的文档始终来自同一次读取，包括读取失败的情况。
    pub fn load(path: impl Into<PathBuf>) -> (Self, Result<T, SettingsError>) {
        let mut watcher = Self {
            path: path.into(),
            content: Ok(None),
            document: PhantomData,
        };
        let loaded = watcher.reload();
        (watcher, loaded)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn reload(&mut self) -> Result<T, SettingsError> {
        self.observe(read(&self.path))
    }

    /// 外部覆盖可以保留原时间戳和长度。比较小文件的原文，内容改变时才解析。
    pub fn poll(&mut self) -> Option<Result<T, SettingsError>> {
        let data = read(&self.path);
        if data.as_ref().map_err(io::Error::kind) == self.content.as_ref().map_err(|kind| *kind) {
            return None;
        }
        Some(self.observe(data))
    }

    fn observe(&mut self, data: io::Result<Option<Vec<u8>>>) -> Result<T, SettingsError> {
        let bytes = data.map_err(|error| {
            self.content = Err(error.kind());
            read_error(&self.path, error)
        })?;
        let value = T::decode(&self.path, bytes.as_deref());
        self.content = Ok(bytes);
        value
    }
}

impl Watcher<Settings> {
    pub fn save(&mut self, settings: &Settings) -> Result<(), SettingsError> {
        // 只接收本次写出的内容，不能吞掉随后发生的外部替换。
        self.content = Ok(Some(settings.save_to(&self.path)?));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::os::windows::fs::OpenOptionsExt;

    use super::*;

    #[test]
    fn retries_locked_files_and_reports_recovery_even_when_content_is_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let (mut watcher, settings) = Watcher::<Settings>::load(&path);
        let settings = settings.unwrap();
        watcher.save(&settings).unwrap();
        assert!(watcher.poll().is_none());
        let held = File::options()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        assert!(matches!(
            watcher.poll(),
            Some(Err(SettingsError::Read { .. }))
        ));
        assert!(watcher.poll().is_none());
        drop(held);
        assert_eq!(watcher.poll().unwrap().unwrap(), settings);
        assert!(watcher.poll().is_none());
    }
}
