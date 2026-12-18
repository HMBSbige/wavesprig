use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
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

type Digest = Result<Option<u64>, io::ErrorKind>;

fn digest(read: &io::Result<Option<Vec<u8>>>) -> Digest {
    match read {
        Ok(content) => Ok(content.as_ref().map(|bytes| {
            let mut hasher = DefaultHasher::new();
            bytes.hash(&mut hasher);
            hasher.finish()
        })),
        Err(e) => Err(e.kind()),
    }
}

#[derive(Debug)]
pub(crate) struct FileWatch {
    pub path: PathBuf,
    last: Option<Stamp>,
    digest: Digest,
}

impl FileWatch {
    pub(crate) fn new(path: PathBuf) -> Self {
        let last = stamp(&path);
        let digest = digest(&read(&path));
        Self { path, last, digest }
    }

    pub(crate) fn poll<T: Document>(&mut self) -> Option<Result<T, SettingsError>> {
        let now = stamp(&self.path);
        let same = now == self.last;
        if same && !now.is_some_and(Stamp::racy) {
            return None;
        }
        let read = read(&self.path);
        let digest = digest(&read);
        if same && digest == self.digest {
            return None;
        }
        self.last = now;
        self.digest = digest;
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
