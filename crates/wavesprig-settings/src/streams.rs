//! GUI 与 OBS 共用流来源确认。写入方用独立锁文件串行读改写，读取方依靠原子替换免锁。

use std::fs::{self, File};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use wavesprig_core::{App, EndpointId, ProcessIdentity, Qpc, StreamKey};

use crate::watch::FileWatch;
use crate::{Document, SettingsError, data_dir, read};
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Confirmations {
    version: u32,
    #[serde(default)]
    pub streams: Vec<Confirmation>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Confirmation {
    pub endpoint: EndpointId,
    pub stream: StreamKey,
    pub app: App,
}

#[derive(Clone, Copy, Debug)]
pub struct Present<'a> {
    pub host: ProcessIdentity,
    pub streams: &'a [StreamKey],
    /// 此时及之后打开的流可能还没出现在列表里，不能清掉其他进程对它们的确认。
    pub observed: Qpc,
}

impl Present<'_> {
    fn stale(&self, key: &StreamKey) -> bool {
        key.owner != self.host || (key.opened < self.observed && !self.streams.contains(key))
    }
}

impl Default for Confirmations {
    fn default() -> Self {
        Self {
            version: Self::VERSION,
            streams: Vec::new(),
        }
    }
}

impl Document for Confirmations {
    const VERSION: u32 = 1;
}

impl Confirmations {
    pub fn default_path() -> Option<PathBuf> {
        data_dir().map(|dir| dir.join("streams.json"))
    }

    pub fn load(path: &Path) -> Result<Self, SettingsError> {
        Self::from_read(read(path), path)
    }

    /// 损坏的确认仅影响当前流代次，允许重建；未知版本和读取错误不得覆盖。
    pub fn update(
        path: &Path,
        endpoint: EndpointId,
        present: &Present<'_>,
        stream: StreamKey,
        app: Option<App>,
    ) -> Result<(), SettingsError> {
        let _lock = lock(path)?;
        let mut confirmations = match Self::load(path) {
            Err(SettingsError::Corrupt { .. }) => Self::default(),
            loaded => loaded?,
        };
        confirmations.streams.retain(|c| {
            c.endpoint != endpoint || (c.stream != stream && !present.stale(&c.stream))
        });
        if let Some(app) = app {
            confirmations.streams.push(Confirmation {
                endpoint,
                stream,
                app,
            });
        }
        confirmations.save_to(path)
    }
}

// 锁文件始终保留，避免删除与其他进程加锁竞争。
fn lock(path: &Path) -> Result<File, SettingsError> {
    let lock_path = path.with_added_extension("lock");
    let fail = |source| SettingsError::Lock {
        path: lock_path.clone(),
        source,
    };
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::create_dir_all(dir).map_err(fail)?;
    }
    let file = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(fail)?;
    file.lock().map_err(fail)?;
    Ok(file)
}

#[derive(Debug)]
pub struct ConfirmationsWatcher(FileWatch);

impl ConfirmationsWatcher {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self(FileWatch::new(path.into()))
    }

    pub fn path(&self) -> &Path {
        &self.0.path
    }

    pub fn poll(&mut self) -> Option<Result<Confirmations, SettingsError>> {
        self.0.poll()
    }
}

#[cfg(test)]
mod tests;
