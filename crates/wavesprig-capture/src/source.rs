use std::fmt;
use std::sync::Arc;

use wavesprig_core::{ProcessIdentity, StreamFormat};
use wavesprig_transport::{HubReader, LayoutError, SharedMemory, StreamReader};

pub use wavesprig_transport::{BlockHeader, FailureCode, HubDiagnostics, Read, Start, StreamInfo};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceError {
    Missing,
    NotReady,
    HostExited,
    Failed(String),
}

impl SourceError {
    pub(crate) fn is_transient(&self) -> bool {
        !matches!(self, Self::Failed(_))
    }
}

impl fmt::Display for SourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => f.write_str("hub does not exist"),
            Self::NotReady => f.write_str("hub is not initialized"),
            Self::HostExited => f.write_str("hub host process has exited"),
            Self::Failed(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for SourceError {}

/// 打开失败后由引擎安排重试，实现只尝试一次，不等待。
pub trait Source {
    type Stream: StreamSource;

    fn open(&mut self) -> Result<(), SourceError>;

    fn close(&mut self);

    /// 每周期读取，不能做系统调用。登记信息正在改写时可返回 `None`。
    fn host(&self) -> Option<ProcessIdentity>;

    /// 含宿主存活检查，失败时引擎关闭并重开 Hub。
    fn check(&mut self) -> Result<Option<ProcessIdentity>, SourceError>;

    fn stream(&self, slot: usize) -> Option<StreamInfo>;

    fn attach(&mut self, stream: &StreamInfo, start: Start) -> Option<Self::Stream>;
}

pub trait StreamSource {
    /// 仅在完整写入交错采样后返回 `Read::Block`，容量不足时返回 `Read::BufferTooSmall`。
    fn read(&mut self, out: &mut [f32]) -> Read;

    fn max_block_samples(&self) -> usize;
}

#[expect(
    clippy::indexing_slicing,
    reason = "Read::Block 保证缓冲区已容纳全部帧"
)]
pub(crate) fn block_samples<'a>(
    buf: &'a [f32],
    header: &BlockHeader,
    format: StreamFormat,
) -> &'a [f32] {
    &buf[..header.frames as usize * format.channels()]
}

pub struct HubSource<O, A> {
    open: O,
    alive: A,
    reader: Option<HubReader>,
}

impl<O, A> HubSource<O, A>
where
    O: FnMut() -> Result<Arc<dyn SharedMemory>, SourceError>,
    A: FnMut(ProcessIdentity) -> bool,
{
    pub fn new(open: O, alive: A) -> Self {
        Self {
            open,
            alive,
            reader: None,
        }
    }

    pub fn diagnostics(&self) -> Option<HubDiagnostics> {
        self.reader.as_ref().map(HubReader::diagnostics)
    }
}

impl<O, A> Source for HubSource<O, A>
where
    O: FnMut() -> Result<Arc<dyn SharedMemory>, SourceError>,
    A: FnMut(ProcessIdentity) -> bool,
{
    type Stream = StreamReader;

    fn open(&mut self) -> Result<(), SourceError> {
        let memory = (self.open)()?;
        let reader = HubReader::new(memory).map_err(|e| match e {
            LayoutError::NotReady => SourceError::NotReady,
            other => SourceError::Failed(other.to_string()),
        })?;
        self.reader = Some(reader);
        Ok(())
    }

    fn close(&mut self) {
        self.reader = None;
    }

    fn host(&self) -> Option<ProcessIdentity> {
        self.reader.as_ref()?.host()
    }

    fn check(&mut self) -> Result<Option<ProcessIdentity>, SourceError> {
        let reader = self.reader.as_ref().ok_or(SourceError::Missing)?;
        match reader.host() {
            Some(host) if !(self.alive)(host) => Err(SourceError::HostExited),
            host => Ok(host),
        }
    }

    fn stream(&self, slot: usize) -> Option<StreamInfo> {
        self.reader.as_ref()?.stream(slot)
    }

    fn attach(&mut self, stream: &StreamInfo, start: Start) -> Option<StreamReader> {
        self.reader.as_ref()?.attach(stream, start)
    }
}

impl StreamSource for StreamReader {
    fn read(&mut self, out: &mut [f32]) -> Read {
        StreamReader::read(self, out)
    }

    fn max_block_samples(&self) -> usize {
        StreamReader::max_block_samples(self)
    }
}
