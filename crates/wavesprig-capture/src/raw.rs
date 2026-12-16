//! 逐流读取交错采样，逐位保留数据并报告缺口。

use wavesprig_core::{ProcessIdentity, Qpc, QpcFrequency, StreamFormat, StreamKey};

use crate::hub::{HubLink, Selection};
use crate::source::{BlockHeader, Read, Source, Start, StreamInfo, StreamSource};
use wavesprig_transport::STREAM_SLOTS;

#[derive(Debug)]
pub enum RawEvent<'a> {
    Started {
        key: StreamKey,
        format: StreamFormat,
    },
    Block {
        key: StreamKey,
        header: BlockHeader,
        samples: &'a [f32],
    },
    /// 帧位置 `[position, position + frames)` 的数据缺失（本读者被套圈或写者丢块）。
    Gap {
        key: StreamKey,
        position: u64,
        frames: u64,
    },
    /// 取消后重新选中会另发 Started，从最新位置读取。
    Ended { key: StreamKey },
}

struct RawStream<R> {
    key: StreamKey,
    format: StreamFormat,
    reader: R,
    next: Option<u64>,
    ended: bool,
}

pub struct RawCapture<S: Source> {
    link: HubLink<S>,
    selection: Selection,
    streams: Vec<RawStream<S::Stream>>,
    buf: Vec<f32>,
}

impl<S: Source> RawCapture<S> {
    pub fn new(source: S, frequency: QpcFrequency, selection: Selection) -> Self {
        Self {
            link: HubLink::new(source, frequency),
            selection,
            streams: Vec::with_capacity(STREAM_SLOTS),
            buf: Vec::new(),
        }
    }

    pub fn host(&self) -> Option<ProcessIdentity> {
        self.link.host
    }

    /// 更换选择。移出的流在下一次 [`Self::poll`] 时报告结束。
    pub fn set_selection(&mut self, selection: Selection) {
        for s in &mut self.streams {
            if !selection.contains(&s.key) && !s.ended {
                s.ended = true;
                self.link.release(s.key);
            }
        }
        self.selection = selection;
    }

    pub fn poll(&mut self, now: Qpc, mut sink: impl FnMut(RawEvent<'_>)) {
        if let Some(event) = self.link.maintain(now.ticks()) {
            for s in &mut self.streams {
                s.ended |= event.ends(s.key);
            }
        }

        let mut scan = self.link.scan();
        let revive = |info: &StreamInfo| (!info.ended).then_some(Start::Latest);
        while let Some((info, reader)) = self.link.next_stream(&mut scan, &self.selection, revive) {
            let required = reader.max_block_samples();
            if self.buf.len() < required {
                self.buf.resize(required, 0.0);
            }
            let key = info.key;
            sink(RawEvent::Started {
                key,
                format: info.format,
            });
            self.streams.push(RawStream {
                key,
                format: info.format,
                reader,
                next: None,
                ended: false,
            });
        }

        for s in &mut self.streams {
            while !s.ended {
                match s.reader.read(&mut self.buf) {
                    Read::Block(header) => {
                        let position = header.frame_position;
                        if let Some(next) = s.next.filter(|&n| position > n) {
                            sink(RawEvent::Gap {
                                key: s.key,
                                position: next,
                                frames: position - next,
                            });
                        }
                        s.next = Some(position + u64::from(header.frames));
                        let len = header.frames as usize * s.format.channels();
                        sink(RawEvent::Block {
                            key: s.key,
                            header,
                            samples: &self.buf[..len],
                        });
                    }
                    Read::Pending => break,
                    // 缺口由下一块的帧位置给出。
                    Read::Overrun { .. } => {}
                    Read::BufferTooSmall { required } => self.buf.resize(required, 0.0),
                    Read::Ended | Read::Replaced | Read::Corrupted => s.ended = true,
                }
            }
        }
        self.streams.retain(|s| {
            if s.ended {
                sink(RawEvent::Ended { key: s.key });
            }
            !s.ended
        });
    }
}
