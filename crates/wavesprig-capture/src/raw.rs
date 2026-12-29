//! 逐流读取交错采样，逐位保留数据并报告缺口。

use wavesprig_core::{ProcessIdentity, Qpc, QpcFrequency, StreamFormat, StreamKey};

use crate::hub::{HubLink, Selection};
use crate::source::{BlockHeader, Read, Source, Start, StreamInfo, StreamSource, block_samples};
use wavesprig_transport::{BLOCKS_PER_STREAM, STREAM_SLOTS};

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
    // 交付进度的帧锚点；套圈会推进 reader 游标，但缺口由下一块一次报告。
    next: u64,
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
        self.link.host()
    }

    /// 读者断开也会收到 Ended。只有原槽已结束或被同一宿主的后续流复用，才能判定原流结束。
    pub fn stream_ended(&self, key: StreamKey) -> bool {
        self.link.source.stream(key.slot).is_some_and(|info| {
            info.key == key && info.ended
                || info.key.owner == key.owner && info.key.opened > key.opened
        })
    }

    /// 移出的流在下一次 [`Self::poll`] 时报告结束。
    pub fn set_selection(&mut self, selection: Selection) {
        for s in &mut self.streams {
            if !selection.contains(&s.key) && !s.ended {
                s.ended = true;
                self.link.release(s.key);
            }
        }
        self.selection = selection;
    }

    /// 每条流最多尝试读取一环的块数，持续发布或套圈也不会阻塞下一次轮询。
    pub fn poll(&mut self, now: Qpc, mut sink: impl FnMut(RawEvent<'_>)) {
        let mut scan = self.link.scan(now.ticks());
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
                next: reader.next_frame(),
                reader,
                ended: false,
            });
        }

        for s in &mut self.streams {
            for _ in 0..BLOCKS_PER_STREAM {
                if s.ended {
                    break;
                }
                match s.reader.read(&mut self.buf) {
                    Read::Block(header) => {
                        let position = header.frame_position;
                        if position > s.next {
                            sink(RawEvent::Gap {
                                key: s.key,
                                position: s.next,
                                frames: position - s.next,
                            });
                        }
                        s.next = position.wrapping_add(u64::from(header.frames));
                        let samples = block_samples(&self.buf, &header, s.format);
                        sink(RawEvent::Block {
                            key: s.key,
                            header,
                            samples,
                        });
                    }
                    Read::Pending => break,
                    Read::Overrun { .. } => {}
                    Read::BufferTooSmall { required } => self.buf.resize(required, 0.0),
                    Read::Ended | Read::Replaced | Read::Corrupted => s.ended = true,
                }
            }
            // 切换或断开后仍先在预算内读完旧宿主的尾块。
            s.ended |= !self.link.owns(s.key);
        }
        for s in self.streams.extract_if(.., |s| s.ended) {
            sink(RawEvent::Ended { key: s.key });
        }
    }
}
