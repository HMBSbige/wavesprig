use std::{
    fmt, mem::offset_of, ops::Range, ptr::NonNull, slice, sync::Arc, sync::atomic::Ordering,
    time::Duration,
};

use wavesprig_core::{ProcessIdentity, Qpc, QpcFrequency, StreamFormat, StreamKey};

use crate::{
    diag::{Failure, FailureCode},
    layout::{
        BLOCKS_PER_STREAM, HUB_SIZE, Header, MAGIC, Metadata, SAMPLES_PER_STREAM, STREAM_SLOTS,
        Slot, State, Status, VERSION, Word32, flags, ring_frames, ring_range,
    },
    memory::{CommitError, LayoutError, Mapped, WritableMemory, Write},
    sync::fence,
};

// 给读者排空尾块的宽限期，只影响复用顺序，慢读者仍可能收到 Replaced。
const SETTLE: Duration = Duration::from_secs(2);

pub struct HubWriter {
    mapped: Mapped<dyn WritableMemory>,
    write: Write,
    host: ProcessIdentity,
    /// [`SETTLE`] 的 QPC 刻度数。
    settle: u64,
}

impl HubWriter {
    /// 并发初始化只写相同的常量，ready 发布后才能校验头部。
    pub fn new(
        memory: Arc<dyn WritableMemory>,
        host: ProcessIdentity,
        frequency: QpcFrequency,
    ) -> Result<Self, LayoutError> {
        let mapped = Mapped::new(memory)?;
        let write = Write::of(mapped.memory());
        let header = &mapped.hub().header;
        if header.ready.load() == 0 {
            header.magic.store(write, MAGIC, Ordering::Relaxed);
            header.version.store(write, VERSION, Ordering::Relaxed);
            header
                .hub_size
                .store(write, HUB_SIZE as u64, Ordering::Relaxed);
            header
                .stream_slots
                .store(write, STREAM_SLOTS as u32, Ordering::Relaxed);
            header
                .blocks_per_stream
                .store(write, BLOCKS_PER_STREAM as u32, Ordering::Relaxed);
            header
                .samples_per_stream
                .store(write, SAMPLES_PER_STREAM as u32, Ordering::Relaxed);
            header.ready.store(write, 1, Ordering::Release);
        } else {
            fence(Ordering::Acquire);
            validate_header(header)?;
        }
        header
            .host
            .try_write(write, [u64::from(host.pid), host.created]);
        Ok(Self {
            mapped,
            write,
            host,
            settle: Qpc::from_nanos(SETTLE.as_nanos() as u64, frequency).ticks(),
        })
    }

    /// Hub 头部的字节范围。实时路径会写入其中的诊断，须与流一起锁定。
    pub fn header_range(&self) -> Range<usize> {
        0..size_of::<Header>()
    }

    /// 依次选已过宽限期的槽、空槽、其余结束槽、失去所有者的槽；结束槽按最早结束优先，
    /// 以复用已提交页。CLAIMING 期间只能按 PID 判断存活，无法确定时须视为存活。
    pub fn open_stream(
        &self,
        format: StreamFormat,
        now: Qpc,
        mut is_alive: impl FnMut(u32, Option<u64>) -> bool,
    ) -> Result<StreamWriter, OpenError> {
        let header = &self.mapped.hub().header;
        let frames = ring_frames(format.sample_rate(), format.channels());
        let samples = frames as usize * format.channels();
        for _ in 0..=STREAM_SLOTS {
            let Some((index, observed)) = self.pick_slot(now, &mut is_alive) else {
                break;
            };
            // 提交失败不能留下占用的槽；竞争失败则已提交的页可复用。
            if let Err(e) = self.mapped.memory().commit(ring_range(index, samples)) {
                self.reject_stream(Failure {
                    code: FailureCode::MemoryCommit,
                    hresult: e.hresult,
                    qpc: now,
                });
                return Err(OpenError::Commit(e));
            }
            if let Some(stream) = self.claim(index, observed, format, frames, now) {
                header.streams_opened.increment(self.write);
                return Ok(stream);
            }
        }
        self.reject_stream(Failure {
            code: FailureCode::SlotsExhausted,
            hresult: 0,
            qpc: now,
        });
        Err(OpenError::SlotsExhausted)
    }

    pub fn record_failure(&self, failure: Failure) {
        record_failure(&self.mapped.hub().header, self.write, failure);
    }

    pub fn reject_stream(&self, failure: Failure) {
        let header = &self.mapped.hub().header;
        header.streams_rejected.increment(self.write);
        record_failure(header, self.write, failure);
    }

    fn pick_slot(
        &self,
        now: Qpc,
        is_alive: &mut impl FnMut(u32, Option<u64>) -> bool,
    ) -> Option<(usize, State)> {
        let slots = &self.mapped.hub().slots;
        let states = || {
            slots.iter().enumerate().map(|(i, slot)| {
                let state = State(slot.control.state.load());
                fence(Ordering::Acquire);
                (i, slot, state)
            })
        };
        // 过期快照只影响挑选，最终以占槽 CAS 为准。
        let oldest_ended = states()
            .filter(|(_, _, s)| s.status() == Status::Ended)
            .map(|(i, slot, s)| (i, s, slot.control.last_active.load()))
            .min_by_key(|&(_, _, active)| active);
        if let Some((i, state, active)) = oldest_ended
            && now.ticks().saturating_sub(active) >= self.settle
        {
            return Some((i, state));
        }
        if let Some((i, _, state)) = states().find(|(_, _, s)| s.status() == Status::Free) {
            return Some((i, state));
        }
        if let Some((i, state, _)) = oldest_ended {
            return Some((i, state));
        }
        states().find_map(|(i, slot, state)| {
            let created = match state.status() {
                Status::Active => {
                    let created = slot.control.owner_created.load();
                    fence(Ordering::Acquire);
                    // 状态未变才说明 `created` 属于这一代所有者。
                    if slot.control.state.load() != state.0 {
                        return None;
                    }
                    Some(created)
                }
                Status::Claiming => None,
                Status::Free | Status::Ended => return None,
            };
            let own =
                state.pid() == self.host.pid && created.is_none_or(|c| c == self.host.created);
            (!own && !is_alive(state.pid(), created)).then_some((i, state))
        })
    }

    /// 采样环须已提交。
    fn claim(
        &self,
        index: usize,
        observed: State,
        format: StreamFormat,
        ring_frames: u32,
        now: Qpc,
    ) -> Option<StreamWriter> {
        let w = self.write;
        let slot = &self.mapped.hub().slots[index];
        let generation = observed.next_generation();
        let claiming = State::new(Status::Claiming, generation, self.host.pid);
        // Acquire：与前任结束时的 Release 配对，本代写入在修改序上位于前任之后。
        if !slot
            .control
            .state
            .compare_exchange(w, observed.0, claiming.0, Ordering::Acquire)
        {
            return None;
        }
        fence(Ordering::Release);

        let control = &slot.control;
        control
            .owner_created
            .store(w, self.host.created, Ordering::Relaxed);
        control.opened.store(w, now.ticks(), Ordering::Relaxed);
        control
            .sample_rate
            .store(w, format.sample_rate(), Ordering::Relaxed);
        control
            .channels
            .store(w, format.channels() as u32, Ordering::Relaxed);
        control
            .channel_mask
            .store(w, format.mask().bits(), Ordering::Relaxed);
        control.ring_frames.store(w, ring_frames, Ordering::Relaxed);
        control.dropped_blocks.store(w, 0, Ordering::Relaxed);
        let cursor = &slot.cursor;
        cursor.block_reserve.store(w, 0, Ordering::Relaxed);
        cursor.block_commit.store(w, 0, Ordering::Relaxed);
        cursor.ring_reserve.store(w, 0, Ordering::Relaxed);
        let active = claiming.with_status(Status::Active);
        control.state.store(w, active.0, Ordering::Release);

        Some(StreamWriter {
            ring: self
                .mapped
                .ring(index, ring_frames as usize * format.channels()),
            mapped: self.mapped.clone(),
            write: w,
            key: StreamKey {
                slot: index,
                generation,
                owner: self.host,
                opened: now,
            },
            state: active,
            format,
            ring_frames,
            next_block: 0,
            ring_position: 0,
            frame_position: 0,
            discontinuity: false,
            dropped_blocks: 0,
            last_active: now,
        })
    }
}

fn record_failure(header: &Header, write: Write, failure: Failure) {
    header.failures.increment(write);
    header.last_failure.try_write(write, failure.encode());
}

pub(crate) fn validate_header(header: &Header) -> Result<(), LayoutError> {
    let compatible = header.magic.load() == MAGIC
        && header.version.load() == VERSION
        && header.hub_size.load() == HUB_SIZE as u64
        && header.stream_slots.load() == STREAM_SLOTS as u32
        && header.blocks_per_stream.load() == BLOCKS_PER_STREAM as u32
        && header.samples_per_stream.load() == SAMPLES_PER_STREAM as u32;
    compatible.then_some(()).ok_or(LayoutError::Incompatible)
}

/// 打不开流：该流只直通。两种情况都已计入 Hub 诊断。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenError {
    SlotsExhausted,
    Commit(CommitError),
}

impl fmt::Display for OpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SlotsExhausted => f.write_str("no free stream slot"),
            Self::Commit(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for OpenError {}

#[derive(Clone, Copy, Debug)]
pub enum Samples {
    /// 静音块：不占用采样环，读者得到全零。
    Silent,
    /// 交错 float32，`frames * channels` 个采样。
    Interleaved(*const f32),
}

#[derive(Clone, Copy, Debug)]
pub struct BlockInfo {
    pub frames: u32,
    /// 回调入口的 QPC。
    pub qpc: Qpc,
    /// 引擎随缓冲提供的时间戳原值（若有）。
    pub engine_time: Option<u64>,
    /// 与上一块之间不连续。被丢弃的块之后的下一块会自动标记。
    pub discontinuity: bool,
}

/// 被丢弃的块。帧位置照常前进，下一块标记为不连续，并计入诊断。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PushError {
    /// 帧数超过采样环容量。
    TooLarge,
    /// 采样指针为空或未按 `f32` 对齐。
    InvalidBuffer,
}

/// 一条流的写入端，每个 APO 实例一个。用 [`Self::end`] 结束；直接释放时以最近一块的时刻结束。
pub struct StreamWriter {
    mapped: Mapped<dyn WritableMemory>,
    write: Write,
    ring: NonNull<[Word32]>,
    key: StreamKey,
    state: State,
    format: StreamFormat,
    ring_frames: u32,
    next_block: u64,
    ring_position: u64,
    frame_position: u64,
    discontinuity: bool,
    dropped_blocks: u64,
    /// 打开、最近一块的回调与结束中最晚的时刻。
    last_active: Qpc,
}

// SAFETY: `ring` 指向 `mapped` 保活的共享内存，其中只有原子整数；其余字段都是 Send + Sync。
unsafe impl Send for StreamWriter {}
// SAFETY: 共享字仅经原子访问，本地游标由独占借用保护。
unsafe impl Sync for StreamWriter {}

impl StreamWriter {
    pub fn key(&self) -> StreamKey {
        self.key
    }

    #[cfg(feature = "testing")]
    pub fn format(&self) -> StreamFormat {
        self.format
    }

    #[cfg(feature = "testing")]
    pub fn frame_position(&self) -> u64 {
        self.frame_position
    }

    /// 本流实际使用的两段字节范围（相对共享段起点，起点页对齐）：槽的元数据与采样环。
    /// 须在实时处理前锁定。各槽的范围不与其他槽或头部共用页。
    pub fn memory_ranges(&self) -> [Range<usize>; 2] {
        let slot = self.key.slot;
        let metadata = offset_of!(Metadata, slots) + slot * size_of::<Slot>();
        [
            metadata..metadata + size_of::<Slot>(),
            ring_range(slot, self.ring.len()),
        ]
    }

    fn shared(&self) -> &Slot {
        &self.mapped.hub().slots[self.key.slot]
    }

    fn ring(&self) -> &[Word32] {
        // SAFETY: 占槽前已提交整个采样环，mapped 保活，只做原子访问。
        unsafe { self.ring.as_ref() }
    }

    /// 发布一个块。实时安全：无分配、无锁、无系统调用、不等待读者，耗时只与块大小成正比。
    ///
    /// # Safety
    ///
    /// 对未超限的交错块，非空且对齐的指针必须可读
    /// `frames * channels` 个 `f32`，且在调用期间不被写入。
    pub unsafe fn push(&mut self, samples: Samples, block: BlockInfo) -> Result<(), PushError> {
        self.last_active = self.last_active.max(block.qpc);
        if block.frames == 0 {
            return Ok(());
        }
        let source = match samples {
            Samples::Silent => None,
            Samples::Interleaved(p) if p.is_null() || !p.is_aligned() => {
                return Err(self.drop_block(block, PushError::InvalidBuffer));
            }
            Samples::Interleaved(p) => Some(p),
        };
        if block.frames > self.ring_frames {
            return Err(self.drop_block(block, PushError::TooLarge));
        }

        let w = self.write;
        let channels = self.format.channels();
        let frames = u64::from(block.frames);
        let ring_start = self.ring_position;
        let ring_end = ring_start.wrapping_add(if source.is_some() { frames } else { 0 });
        let next_block = self.next_block.wrapping_add(1);
        let slot = self.shared();
        let cursor = &slot.cursor;
        cursor.block_reserve.store(w, next_block, Ordering::Relaxed);
        cursor.ring_reserve.store(w, ring_end, Ordering::Relaxed);
        fence(Ordering::Release);

        if let Some(p) = source {
            // SAFETY: 由调用方保证；指针已检查非空且对齐，帧数不超过采样环。
            let source = unsafe { slice::from_raw_parts(p, block.frames as usize * channels) };
            let start = (ring_start % u64::from(self.ring_frames)) as usize * channels;
            let (head, tail) = self.ring().split_at(start);
            for (dst, &src) in tail.iter().chain(head).zip(source) {
                dst.store(w, src.to_bits(), Ordering::Relaxed);
            }
        }

        let mut bits = 0;
        if source.is_none() {
            bits |= flags::SILENT;
        }
        if block.discontinuity || self.discontinuity {
            bits |= flags::DISCONTINUITY;
        }
        if block.engine_time.is_some() {
            bits |= flags::ENGINE_TIME;
        }
        let d = &slot.blocks[(self.next_block % BLOCKS_PER_STREAM as u64) as usize];
        d.frame_position
            .store(w, self.frame_position, Ordering::Relaxed);
        d.ring_position.store(w, ring_start, Ordering::Relaxed);
        d.qpc.store(w, block.qpc.ticks(), Ordering::Relaxed);
        d.engine_time
            .store(w, block.engine_time.unwrap_or(0), Ordering::Relaxed);
        d.frames_flags
            .store(w, frames | u64::from(bits) << 32, Ordering::Relaxed);
        cursor.block_commit.store(w, next_block, Ordering::Release);

        self.next_block = next_block;
        self.ring_position = ring_end;
        self.frame_position = self.frame_position.wrapping_add(frames);
        self.discontinuity = false;
        Ok(())
    }

    fn drop_block(&mut self, block: BlockInfo, error: PushError) -> PushError {
        self.frame_position = self.frame_position.wrapping_add(u64::from(block.frames));
        self.discontinuity = true;
        self.dropped_blocks = self.dropped_blocks.wrapping_add(1);
        let hub = self.mapped.hub();
        let control = &hub.slots[self.key.slot].control;
        control
            .dropped_blocks
            .store(self.write, self.dropped_blocks, Ordering::Relaxed);
        let code = match error {
            PushError::TooLarge => FailureCode::BlockTooLarge,
            PushError::InvalidBuffer => FailureCode::InvalidBuffer,
        };
        record_failure(
            &hub.header,
            self.write,
            Failure {
                code,
                hresult: 0,
                qpc: block.qpc,
            },
        );
        error
    }

    pub fn end(mut self, now: Qpc) {
        self.last_active = self.last_active.max(now);
    }
}

impl Drop for StreamWriter {
    fn drop(&mut self) {
        let w = self.write;
        let control = &self.shared().control;
        control
            .last_active
            .store(w, self.last_active.ticks(), Ordering::Relaxed);
        // 用 CAS 而非直接写：若槽已被误判回收，不覆盖新所有者的状态。
        control.state.compare_exchange(
            w,
            self.state.0,
            self.state.with_status(Status::Ended).0,
            Ordering::Release,
        );
    }
}
