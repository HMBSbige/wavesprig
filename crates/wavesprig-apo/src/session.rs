//! 回调只访问实例、已锁定的分流页和引擎缓冲，不分配、不加锁、不等待。

use std::{
    cell::UnsafeCell,
    ops::{Deref, DerefMut},
    ptr,
    sync::atomic::{AtomicU8, Ordering},
    thread,
};

use wavesprig_core::Qpc;
use wavesprig_shm::MemoryLock;
use wavesprig_transport::{BlockInfo, Samples, StreamWriter};
use windows::Win32::Media::Audio::Apo::{
    APO_CONNECTION_PROPERTY, APO_CONNECTION_PROPERTY_V2, BUFFER_INVALID, BUFFER_SILENT,
    BUFFER_VALID,
};

use crate::{
    format::{Layout, Transfer},
    guard,
};

/// `APO_CONNECTION_PROPERTY_V2_SIGNATURE`（'ACP2'）。
const SIGNATURE_V2: u32 = u32::from_be_bytes(*b"ACP2");

pub(crate) struct Session {
    pub route: Route,
    pub tap: Option<Tap>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Route {
    Passthrough(Layout),
    /// 子 APO 负责输出；分流最多读输入连接的 `max_frames` 帧。
    Hosted {
        max_frames: u32,
    },
}

pub(crate) struct Tap {
    pub stream: StreamWriter,
    pub lock: [MemoryLock; 2],
    pub failed: bool,
}

impl Tap {
    /// 必须先解锁再发布结束。槽可立即复用，VirtualUnlock 不计嵌套，晚解锁会误解新流的锁。
    pub(crate) fn end(self, now: Qpc) {
        drop(self.lock);
        self.stream.end(now);
    }
}

const UNLOCKED: u8 = 0;
const READY: u8 = 1;
const BUSY: u8 = 2;

/// 以 Release 交还会话，Acquire 取得 BUSY 后独占访问。只有控制路径能等待。
pub(crate) struct SessionCell {
    state: AtomicU8,
    session: UnsafeCell<Option<Session>>,
}

// SAFETY: `session` 只在持有 BUSY 时访问。
unsafe impl Sync for SessionCell {}

impl SessionCell {
    pub(crate) const fn new() -> Self {
        Self {
            state: AtomicU8::new(UNLOCKED),
            session: UnsafeCell::new(None),
        }
    }

    /// 未锁定或并发回调时立即放弃。
    pub(crate) fn enter(&self) -> Option<Entered<'_>> {
        self.state
            .compare_exchange(READY, BUSY, Ordering::Acquire, Ordering::Relaxed)
            .ok()?;
        Some(Entered(self))
    }

    pub(crate) fn replace(&self, next: Option<Session>) -> Option<Session> {
        let mut current = self.state.load(Ordering::Relaxed);
        loop {
            if current == BUSY {
                thread::yield_now();
                current = self.state.load(Ordering::Relaxed);
                continue;
            }
            match self.state.compare_exchange_weak(
                current,
                BUSY,
                Ordering::Acquire,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => current = actual,
            }
        }
        let state = if next.is_some() { READY } else { UNLOCKED };
        // SAFETY: 本线程持有 BUSY。
        let previous = unsafe { std::mem::replace(&mut *self.session.get(), next) };
        self.state.store(state, Ordering::Release);
        previous
    }
}

pub(crate) struct Entered<'a>(&'a SessionCell);

impl Deref for Entered<'_> {
    type Target = Option<Session>;

    fn deref(&self) -> &Option<Session> {
        // SAFETY: 持有 BUSY。
        unsafe { &*self.0.session.get() }
    }
}

impl DerefMut for Entered<'_> {
    fn deref_mut(&mut self) -> &mut Option<Session> {
        // SAFETY: 持有 BUSY。
        unsafe { &mut *self.0.session.get() }
    }
}

impl Drop for Entered<'_> {
    fn drop(&mut self) {
        self.0.state.store(READY, Ordering::Release);
    }
}

impl Session {
    /// 直通一个周期并分流。`discontinuity` 标记 Reset 后的第一块。
    ///
    /// # Safety
    /// `input` 与 `output` 指向有效且不重叠的连接属性（签名为 'ACP2' 时为 V2 结构）；
    /// 非空缓冲至少容纳 `LockForProcess` 时声明的最大帧数。路由须为 [`Route::Passthrough`]。
    pub(crate) unsafe fn process(
        &mut self,
        qpc: Qpc,
        input: *const APO_CONNECTION_PROPERTY,
        output: *mut APO_CONNECTION_PROPERTY,
        discontinuity: impl FnOnce() -> bool,
    ) {
        let Route::Passthrough(layout) = self.route else {
            return;
        };
        // SAFETY: 由调用方保证。
        let (source, out) = unsafe { (input.read(), &mut *output) };
        let frames = source.u32ValidFrameCount.min(layout.max_frames);
        let from = source.pBuffer;
        let to = out.pBuffer;
        let flags = match layout.transfer {
            Transfer::Bytes(frame) => {
                if source.u32BufferFlags != BUFFER_INVALID && from != 0 && to != 0 && from != to {
                    // SAFETY: 两个缓冲都至少容纳 `max_frames` 帧，`Layout` 保证其字节数不溢出；
                    // 按 memmove 语义复制，异常的部分重叠也不会越界。
                    unsafe {
                        ptr::copy(
                            ptr::with_exposed_provenance::<u8>(from),
                            ptr::with_exposed_provenance_mut::<u8>(to),
                            (frames as usize).unchecked_mul(frame.get()),
                        );
                    }
                }
                source.u32BufferFlags
            }
            Transfer::Unknown if from == to => source.u32BufferFlags,
            Transfer::Unknown => BUFFER_SILENT,
        };
        out.u32ValidFrameCount = frames;
        out.u32BufferFlags = flags;
        // SAFETY: 由调用方保证。
        if let Some(time) = unsafe { engine_time(input) }
            && out.u32Signature == SIGNATURE_V2
        {
            // SAFETY: 签名表明输出是 V2 结构。
            unsafe { (*output.cast::<APO_CONNECTION_PROPERTY_V2>()).u64QPCTime = time };
        }
        // SAFETY: 由调用方保证。
        unsafe { self.tap(qpc, input, discontinuity) };
    }

    /// 必须在子 APO 原地改写输入前调用。
    ///
    /// # Safety
    /// `input` 指向有效的连接属性（签名为 'ACP2' 时为 V2 结构）；有效块的缓冲至少容纳锁定时
    /// 输入连接声明的最大帧数。
    pub(crate) unsafe fn tap(
        &mut self,
        qpc: Qpc,
        input: *const APO_CONNECTION_PROPERTY,
        discontinuity: impl FnOnce() -> bool,
    ) {
        let Some(tap) = self.tap.as_mut().filter(|tap| !tap.failed) else {
            return;
        };
        // SAFETY: 由调用方保证。
        let source = unsafe { input.read() };
        let frames = source.u32ValidFrameCount;
        let samples = match source.u32BufferFlags {
            BUFFER_SILENT => Samples::Silent,
            BUFFER_VALID if frames <= self.route.max_frames() => {
                Samples::Interleaved(ptr::with_exposed_provenance(source.pBuffer))
            }
            // 无效块：计入诊断，帧位置照常前进，下一块标记为不连续。
            _ => Samples::Interleaved(ptr::null()),
        };
        let block = BlockInfo {
            frames,
            qpc,
            // SAFETY: 由调用方保证。
            engine_time: unsafe { engine_time(input) },
            discontinuity: discontinuity(),
        };
        let stream = &mut tap.stream;
        // push 会自行记录坏块；只有 panic 才停止本次会话的分流，解锁时补记诊断。
        tap.failed = !guard::realtime(false, || {
            #[cfg(test)]
            assert!(
                !crate::fault::hit(crate::fault::Fault::TapPanic),
                "injected tap panic"
            );
            // SAFETY: 有效块的帧数不超过输入缓冲容量，分流格式为 float32，
            // 因此可读 `frames * channels` 个采样。
            let _ = unsafe { stream.push(samples, block) };
            true
        });
    }
}

impl Route {
    fn max_frames(self) -> u32 {
        match self {
            Self::Passthrough(layout) => layout.max_frames,
            Self::Hosted { max_frames } => max_frames,
        }
    }
}

/// # Safety
/// `property` 指向有效的连接属性；签名为 'ACP2' 时为 V2 结构。
unsafe fn engine_time(property: *const APO_CONNECTION_PROPERTY) -> Option<u64> {
    // SAFETY: 由调用方保证。
    unsafe {
        ((*property).u32Signature == SIGNATURE_V2).then(|| {
            property
                .cast::<APO_CONNECTION_PROPERTY_V2>()
                .read()
                .u64QPCTime
        })
    }
}
