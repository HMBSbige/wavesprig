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

    /// 每周期读取，不能做系统调用。登记信息正在改写时可返回 `None`。
    fn host(&self) -> Option<ProcessIdentity>;

    /// 按需打开 Hub 并复核宿主身份和存活状态；失败时释放映射，下次重新打开。
    fn check(&mut self, current: Option<ProcessIdentity>) -> Result<ProcessIdentity, SourceError>;

    fn stream(&self, slot: usize) -> Option<StreamInfo>;

    fn attach(&mut self, stream: &StreamInfo, start: Start) -> Option<Self::Stream>;
}

pub trait StreamSource {
    /// 仅在完整写入交错采样后返回 `Read::Block`，容量不足时返回 `Read::BufferTooSmall`。
    fn read(&mut self, out: &mut [f32]) -> Read;

    fn max_block_samples(&self) -> usize;

    /// 下一块预期的流内帧位置。附着时已有锚点；读取块或套圈重同步后随游标推进。
    fn next_frame(&self) -> u64;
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

    fn host(&self) -> Option<ProcessIdentity> {
        self.reader.as_ref()?.host()
    }

    fn check(&mut self, current: Option<ProcessIdentity>) -> Result<ProcessIdentity, SourceError> {
        let reader = match self.reader.take() {
            Some(reader) => reader,
            None => HubReader::new((self.open)()?).map_err(|e| match e {
                LayoutError::NotReady => SourceError::NotReady,
                other => SourceError::Failed(other.to_string()),
            })?,
        };
        let host = resolve_host(&reader, current, &mut self.alive)?;
        self.reader = Some(reader);
        Ok(host)
    }

    fn stream(&self, slot: usize) -> Option<StreamInfo> {
        self.reader.as_ref()?.stream(slot)
    }

    fn attach(&mut self, stream: &StreamInfo, start: Start) -> Option<StreamReader> {
        self.reader.as_ref()?.attach(stream, start)
    }
}

/// 首次连接和端点诊断只认同一个存活宿主，身份包含进程创建时间。
pub fn resolve_host(
    reader: &HubReader,
    current: Option<ProcessIdentity>,
    mut alive: impl FnMut(ProcessIdentity) -> bool,
) -> Result<ProcessIdentity, SourceError> {
    if let Some(host) = reader.host() {
        return alive(host).then_some(host).ok_or(SourceError::HostExited);
    }

    // 登记写入可能被中断。已附着的宿主仍存活且有活动流时保留读者游标，
    // 避免因另一个宿主短暂出现而重播旧块；否则只接收唯一存活的所有者。
    if let Some(host) = current
        && reader.streams().any(|s| !s.ended && s.key.owner == host)
        && alive(host)
    {
        return Ok(host);
    }
    let mut host = None;
    for stream in reader.streams().filter(|s| !s.ended) {
        let owner = stream.key.owner;
        if host != Some(owner) && alive(owner) {
            if host.is_some() {
                return Err(SourceError::NotReady);
            }
            host = Some(owner);
        }
    }
    host.ok_or(SourceError::NotReady)
}

impl StreamSource for StreamReader {
    fn read(&mut self, out: &mut [f32]) -> Read {
        StreamReader::read(self, out)
    }

    fn max_block_samples(&self) -> usize {
        StreamReader::max_block_samples(self)
    }

    fn next_frame(&self) -> u64 {
        StreamReader::next_frame(self)
    }
}
