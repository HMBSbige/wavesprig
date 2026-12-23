use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::{Document, Settings, SettingsError, read};

// 覆盖文件系统的时间戳粒度（FAT 为 2 s），以免漏掉等长改写。
const RACY: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    modified: Option<SystemTime>,
    len: u64,
}

fn stamp(path: &Path) -> Option<Stamp> {
    let meta = fs::metadata(path).ok()?;
    Some(Stamp {
        modified: meta.modified().ok(),
        len: meta.len(),
    })
}

impl Stamp {
    fn racy(self) -> bool {
        self.modified
            .and_then(|m| m.elapsed().ok())
            .is_none_or(|age| age < RACY)
    }
}

#[derive(Debug)]
pub(crate) struct FileWatch {
    pub path: PathBuf,
    last: Option<Stamp>,
    content: Result<Option<Vec<u8>>, io::ErrorKind>,
}

impl FileWatch {
    pub(crate) fn new(path: PathBuf) -> Self {
        let last = stamp(&path);
        let content = read(&path).map_err(|e| e.kind());
        Self {
            path,
            last,
            content,
        }
    }

    pub(crate) fn poll<T: Document>(&mut self) -> Option<Result<T, SettingsError>> {
        let now = stamp(&self.path);
        let same = now == self.last;
        if same && !now.is_some_and(Stamp::racy) {
            return None;
        }
        let read = read(&self.path);
        let content = read.as_ref().cloned().map_err(io::Error::kind);
        if same && content == self.content {
            return None;
        }
        self.last = now;
        self.content = content;
        Some(T::from_read(read, &self.path))
    }
}

#[derive(Debug)]
pub struct SettingsWatcher(FileWatch);

impl SettingsWatcher {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self(FileWatch::new(path.into()))
    }

    pub fn path(&self) -> &Path {
        &self.0.path
    }

    pub fn poll(&mut self) -> Option<Result<Settings, SettingsError>> {
        self.0.poll()
    }
}
