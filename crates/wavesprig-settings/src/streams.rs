//! GUI 与 OBS 共用流来源确认。写入方用独立锁文件串行读改写，读取方依靠原子替换免锁。

use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use wavesprig_core::{App, EndpointId, ProcessIdentity, Qpc, StreamKey};

use crate::{Document, SettingsError, data_dir, file::ensure_parent};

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

#[derive(Debug, thiserror::Error)]
pub enum ConfirmationError {
    #[error(transparent)]
    Unavailable(#[from] SettingsError),
    /// 写入失败时，用本次读到的值判定其他进程是否更改了同一条确认。
    #[error("{source}")]
    NotSaved {
        source: SettingsError,
        previous: Option<App>,
    },
}

#[derive(Clone, Copy, Debug)]
pub struct Present<'a> {
    pub host: ProcessIdentity,
    pub streams: &'a [StreamKey],
    /// 本宿主此时及之后打开的流可能还没出现在列表里，不能清掉其他进程对它们的确认。
    pub observed: Qpc,
}

impl Present<'_> {
    fn stale(&self, key: &StreamKey) -> bool {
        if key.owner != self.host {
            // QPC 不能跨启动比较；旧宿主的快照也无权清理较新宿主的确认。
            return key.owner.created < self.host.created;
        }
        key.opened < self.observed && !self.streams.contains(key)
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
        Self::load_from(path)
    }

    /// 损坏的确认仅影响当前流代次，允许重建；未知版本和读取错误不得覆盖。
    pub fn update(
        path: &Path,
        endpoint: EndpointId,
        present: &Present<'_>,
        stream: StreamKey,
        app: Option<App>,
    ) -> Result<(), ConfirmationError> {
        let guard = lock(path);
        let (mut confirmations, readable) = match Self::load(path) {
            Err(SettingsError::Corrupt { .. }) => (Self::default(), false),
            loaded => (loaded?, true),
        };
        let previous = confirmations
            .streams
            .extract_if(.., |c| {
                c.endpoint == endpoint && (c.stream == stream || present.stale(&c.stream))
            })
            .filter_map(|c| (c.stream == stream).then_some(c.app))
            .last();
        if let Some(app) = app {
            confirmations.streams.push(Confirmation {
                endpoint,
                stream,
                app,
            });
        }
        guard
            .and_then(|_lock| confirmations.save_to(path).map(drop))
            .map_err(|source| {
                if readable {
                    ConfirmationError::NotSaved { source, previous }
                } else {
                    ConfirmationError::Unavailable(source)
                }
            })
    }
}

// 锁文件始终保留，避免删除与其他进程加锁竞争。
fn lock(path: &Path) -> Result<File, SettingsError> {
    let lock_path = path.with_added_extension("lock");
    let fail = |source| SettingsError::Lock {
        path: lock_path.clone(),
        source,
    };
    ensure_parent(&lock_path).map_err(fail)?;
    let file = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(fail)?;
    // OBS 属性页和桌面控制线程同步确认，其他写者挂起时也必须能返回。
    let deadline = Instant::now() + Duration::from_secs(1);
    while let Err(error) = file.try_lock() {
        if !matches!(error, TryLockError::WouldBlock) || Instant::now() >= deadline {
            return Err(fail(error.into()));
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    Ok(file)
}

#[cfg(test)]
mod tests;
