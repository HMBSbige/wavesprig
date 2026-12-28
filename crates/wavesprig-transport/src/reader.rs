use std::sync::{Arc, atomic::Ordering};

use wavesprig_core::{ChannelMask, ProcessIdentity, Qpc, StreamFormat, StreamKey};

use crate::{
    diag::{Failure, HubDiagnostics},
    layout::{
        BLOCKS_PER_STREAM, STREAM_SLOTS, Slot, State, Status, Word32, flags, ring_frames,
        ring_range,
    },
    memory::{LayoutError, Mapped, SharedMemory},
    sync::fence,
};

const BLOCKS: u64 = BLOCKS_PER_STREAM as u64;
const ATTEMPTS: usize = 16;

pub struct HubReader {
    mapped: Mapped<dyn SharedMemory>,
}

impl HubReader {
    pub fn new(memory: Arc<dyn SharedMemory>) -> Result<Self, LayoutError> {
        let mapped = Mapped::new(memory)?;
        let header = &mapped.hub().header;
        if header.ready.load() == 0 {
            return Err(LayoutError::NotReady);
        }
        fence(Ordering::Acquire);
        header.validate()?;
        Ok(Self { mapped })
    }

    /// 最近登记的宿主进程；尚未登记或恰好正在改写时为 `None`。
    pub fn host(&self) -> Option<ProcessIdentity> {
        let [pid, created] = self.mapped.hub().header.host.read()?;
        (created != 0).then_some(ProcessIdentity {
            pid: u32::try_from(pid).ok()?,
            created,
        })
    }

    pub fn diagnostics(&self) -> HubDiagnostics {
        let header = &self.mapped.hub().header;
        HubDiagnostics {
            streams_opened: header.streams_opened.load(),
            streams_rejected: header.streams_rejected.load(),
            failures: header.failures.load(),
            last_failure: header.last_failure.read().and_then(Failure::decode),
        }
    }

    /// 枚举进行中和已结束（槽尚未复用）的流。所有者是否仍存活由调用方判断。
    pub fn streams(&self) -> impl Iterator<Item = StreamInfo> {
        (0..STREAM_SLOTS).filter_map(|slot| self.stream(slot))
    }

    pub fn stream(&self, slot: usize) -> Option<StreamInfo> {
        let shared = self.mapped.hub().slots.get(slot)?;
        let control = &shared.control;
        let state = State(control.state.load());
        fence(Ordering::Acquire);
        if !matches!(state.status(), Status::Active | Status::Ended) {
            return None;
        }
        let created = control.owner_created.load();
        let opened = control.opened.load();
        let sample_rate = control.sample_rate.load();
        let channels = control.channels.load() as usize;
        let mask = control.channel_mask.load();
        let frames = control.ring_frames.load();
        let dropped_blocks = control.dropped_blocks.load();
        let last_block = last_block(shared).ok()?;
        fence(Ordering::Acquire);
        let now = State(control.state.load());
        if now.key() != state.key() {
            return None;
        }
        let format =
            StreamFormat::new(sample_rate, channels, ChannelMask::from_bits_truncate(mask)).ok()?;
        (frames == ring_frames(sample_rate, channels)).then_some(StreamInfo {
            key: StreamKey {
                slot,
                generation: state.generation(),
                owner: ProcessIdentity {
                    pid: state.pid(),
                    created,
                },
                opened: Qpc::from_ticks(opened),
            },
            format,
            ring_frames: frames,
            ended: now.status() == Status::Ended,
            dropped_blocks,
            last_block,
        })
    }

    pub fn attach(&self, stream: &StreamInfo, start: Start) -> Option<StreamReader> {
        // 采样环的长度决定读者访问哪些页，只能取自共享内存中校验过的本代参数，不能信任调用方给出的值。
        let current = self.stream(stream.key.slot)?;
        if (current.key, current.format, current.ring_frames)
            != (stream.key, stream.format, stream.ring_frames)
        {
            return None;
        }
        let key = current.key;
        let samples = current.ring_frames as usize * current.format.channels();
        if !self
            .mapped
            .memory()
            .committed(ring_range(key.slot, samples))
        {
            return None;
        }
        let mut reader = StreamReader {
            mapped: self.mapped.clone(),
            key,
            state: State::new(Status::Active, key.generation, key.owner.pid).key(),
            format: current.format,
            ring_frames: current.ring_frames,
            next_block: 0,
            next_frame: 0,
        };
        reader.seek(start).then_some(reader)
    }
}

/// 反复遭覆盖时失败，尚未提交块时返回 `Ok(None)`。调用方须复查世代。
fn last_block(slot: &Slot) -> Result<Option<Qpc>, ()> {
    for _ in 0..ATTEMPTS {
        let commit = slot.cursor.block_commit.load();
        fence(Ordering::Acquire);
        let Some(last) = commit.checked_sub(1) else {
            return Ok(None);
        };
        let qpc = slot.descriptor(last).qpc.load();
        fence(Ordering::Acquire);
        if slot.cursor.block_reserve.load() <= last.saturating_add(BLOCKS) {
            return Ok(Some(Qpc::from_ticks(qpc)));
        }
    }
    Err(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamInfo {
    pub key: StreamKey,
    pub format: StreamFormat,
    pub ring_frames: u32,
    pub ended: bool,
    pub dropped_blocks: u64,
    /// 最近提交的回调 QPC，含静音块，不含丢弃块。
    pub last_block: Option<Qpc>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    /// 从下一个提交的块开始。
    Latest,
    /// 从最早仍完整的块开始；为避免立即被套圈，跳过最旧的 1/8 描述环与采样环。
    Earliest,
}

/// 读到的块。采样位于调用方缓冲的前 `frames * channels` 个元素。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockHeader {
    /// 流内帧位置。与上一块末尾不相接说明写者丢弃过块。
    pub frame_position: u64,
    pub frames: u32,
    /// 回调入口的 QPC。
    pub qpc: Qpc,
    pub engine_time: Option<u64>,
    /// 静音块：缓冲已填零。
    pub silent: bool,
    pub discontinuity: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Read {
    Block(BlockHeader),
    Pending,
    /// 本读者被写者套圈，丢失 `lost_frames` 帧；下一次读取从当前最新的块继续。
    Overrun {
        lost_frames: u64,
    },
    Ended,
    Replaced,
    /// 缓冲不足以容纳下一块；游标不变。
    BufferTooSmall {
        required: usize,
    },
    Corrupted,
}

pub struct StreamReader {
    mapped: Mapped<dyn SharedMemory>,
    key: StreamKey,
    state: u64,
    format: StreamFormat,
    ring_frames: u32,
    next_block: u64,
    next_frame: u64,
}

impl StreamReader {
    #[cfg(loom)]
    pub fn key(&self) -> StreamKey {
        self.key
    }

    #[cfg(feature = "testing")]
    pub fn format(&self) -> StreamFormat {
        self.format
    }

    pub fn max_block_samples(&self) -> usize {
        self.ring_frames as usize * self.format.channels()
    }

    /// 下一块预期的流内帧位置；附着时由读取起点确定，套圈时推进到重同步位置。
    pub fn next_frame(&self) -> u64 {
        self.next_frame
    }

    fn shared(&self) -> &Slot {
        self.mapped.hub().slot(self.key.slot)
    }

    fn ring(&self) -> &[Word32] {
        // SAFETY: attach 已确认采样页提交，提交不可撤销。
        unsafe { self.mapped.ring(self.key.slot, self.max_block_samples()) }
    }

    fn committed(&self) -> u64 {
        let commit = self.shared().cursor.block_commit.load();
        fence(Ordering::Acquire);
        commit
    }

    // 须在 Acquire 栅栏后复查，以检测来自新一代的写入。
    fn replaced(&self) -> bool {
        State(self.shared().control.state.load()).key() != self.state
    }

    fn seek(&mut self, start: Start) -> bool {
        let slot = self.shared();
        for _ in 0..ATTEMPTS {
            let rejected_frame =
                if start == Start::Latest && slot.cursor.rejected_state.load() == self.state {
                    let frame = slot.cursor.rejected_frame.load();
                    // 先取得拒写进度再读 commit：其 Release 使此前的成功提交可见，
                    // 避免帧锚点越过仍将读取的块。后续成功提交的描述末端会覆盖旧进度。
                    fence(Ordering::Acquire);
                    frame
                } else {
                    0
                };
            let commit = slot.cursor.block_commit.load();
            let reserve = slot.cursor.block_reserve.load();
            let ring_reserve = slot.cursor.ring_reserve.load();
            fence(Ordering::Acquire);
            let target = match start {
                Start::Latest => commit,
                Start::Earliest => self.oldest_intact(commit, reserve, ring_reserve),
            };
            let (probe, frame) = if target < commit {
                (target, slot.descriptor(target).frame_position.load())
            } else if let Some(last) = commit.checked_sub(1) {
                let d = slot.descriptor(last);
                let frames = d.frames_flags.load() as u32;
                (
                    last,
                    d.frame_position.load().wrapping_add(u64::from(frames)),
                )
            } else {
                (0, 0)
            };
            fence(Ordering::Acquire);
            let reserve = slot.cursor.block_reserve.load();
            fence(Ordering::Acquire);
            if self.replaced() {
                return false;
            }
            if reserve <= probe.saturating_add(BLOCKS) {
                self.next_block = target;
                self.next_frame = frame.max(rejected_frame);
                return true;
            }
        }
        false
    }

    /// 最早的、留有 1/8 余量仍完整的块；采样环位置随块号单调，故可二分。
    fn oldest_intact(&self, commit: u64, reserve: u64, ring_reserve: u64) -> u64 {
        let slot = self.shared();
        let ring = u64::from(self.ring_frames);
        let floor = ring_reserve.saturating_sub(ring - ring / 8);
        let mut hi = commit;
        let mut lo = reserve.saturating_sub(BLOCKS - BLOCKS / 8).min(hi);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let position = slot.descriptor(mid).ring_position.load();
            fence(Ordering::Acquire);
            let intact = slot.cursor.block_reserve.load() <= mid.saturating_add(BLOCKS);
            if intact && position >= floor {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        lo
    }

    pub fn read(&mut self, out: &mut [f32]) -> Read {
        let commit = self.committed();
        if self.next_block < commit {
            return self.read_block(commit, out);
        }
        let control = &self.shared().control;
        let state = State(control.state.load());
        fence(Ordering::Acquire);
        if state.key() != self.state {
            return Read::Replaced;
        }
        if state.status() != Status::Ended {
            return Read::Pending;
        }
        let commit = self.committed();
        if self.replaced() {
            Read::Replaced
        } else if self.next_block < commit {
            self.read_block(commit, out)
        } else {
            Read::Ended
        }
    }

    fn read_block(&mut self, commit: u64, out: &mut [f32]) -> Read {
        let block = self.next_block;
        if commit - block > BLOCKS {
            return self.resync();
        }
        let slot = self.shared();
        let d = slot.descriptor(block);
        let frame_position = d.frame_position.load();
        let ring_position = d.ring_position.load();
        let qpc = d.qpc.load();
        let engine_time = d.engine_time.load();
        let frames_flags = d.frames_flags.load();
        let frames = frames_flags as u32;
        let bits = (frames_flags >> 32) as u32;
        let silent = bits & flags::SILENT != 0;
        let channels = self.format.channels();
        let len = frames as usize * channels;
        let mut output = out.get_mut(..len);
        if !silent
            && frames <= self.ring_frames
            && let Some(samples) = &mut output
        {
            let start = (ring_position % u64::from(self.ring_frames)) as usize * channels;
            let (head, tail) = self.ring().split_at(start);
            for (dst, src) in samples.iter_mut().zip(tail.iter().chain(head)) {
                *dst = f32::from_bits(src.load());
            }
        }
        fence(Ordering::Acquire);
        let cursor = &slot.cursor;
        let reserve = cursor.block_reserve.load();
        let ring_reserve = cursor.ring_reserve.load();
        fence(Ordering::Acquire);
        if self.replaced() {
            return Read::Replaced;
        }
        let intact = reserve <= block.saturating_add(BLOCKS)
            && (silent
                || ring_reserve <= ring_position.saturating_add(u64::from(self.ring_frames)));
        if !intact {
            return self.resync();
        }
        if frames == 0 || frames > self.ring_frames {
            return Read::Corrupted;
        }
        let Some(samples) = output else {
            return Read::BufferTooSmall { required: len };
        };
        if silent {
            samples.fill(0.0);
        }
        self.next_block = block + 1;
        self.next_frame = frame_position.wrapping_add(u64::from(frames));
        Read::Block(BlockHeader {
            frame_position,
            frames,
            qpc: Qpc::from_ticks(qpc),
            engine_time: (bits & flags::ENGINE_TIME != 0).then_some(engine_time),
            silent,
            discontinuity: bits & flags::DISCONTINUITY != 0,
        })
    }

    // reserve 与后读的 commit 不同步，只有比失效块更新的提交才能作为新起点。
    fn resync(&mut self) -> Read {
        let lapped = self.next_block;
        for _ in 0..ATTEMPTS {
            let Some(latest) = self.committed().checked_sub(1).filter(|&l| l > lapped) else {
                break;
            };
            let frame = self.shared().descriptor(latest).frame_position.load();
            fence(Ordering::Acquire);
            let reserve = self.shared().cursor.block_reserve.load();
            fence(Ordering::Acquire);
            if self.replaced() {
                return Read::Replaced;
            }
            if reserve <= latest.saturating_add(BLOCKS) {
                let lost_frames = frame.saturating_sub(self.next_frame);
                self.next_block = latest;
                self.next_frame = frame;
                return Read::Overrun { lost_frames };
            }
        }
        if self.replaced() {
            Read::Replaced
        } else {
            Read::Pending
        }
    }
}
