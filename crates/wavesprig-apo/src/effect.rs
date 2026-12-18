use std::sync::{
    Arc, Mutex, MutexGuard, PoisonError,
    atomic::{AtomicBool, AtomicU32, Ordering},
};

use wavesprig_core::{EndpointId, Qpc};
use wavesprig_shm::qpc_now;
use wavesprig_transport::{FailureCode, OpenError};
use windows::{
    Win32::{
        Foundation::{E_FAIL, S_OK},
        Media::Audio::Apo::{
            APO_CONNECTION_PROPERTY, APOERR_ALREADY_INITIALIZED, APOERR_ALREADY_UNLOCKED,
            BUFFER_INVALID, UNCOMPRESSEDAUDIOFORMAT,
        },
    },
    core::{GUID, HRESULT},
};

use crate::{
    etw::{self, Level},
    format::{Connection, Layout, Transfer, tap_format},
    guard,
    hub::Hub,
    init::{self, Init},
    pin::Pins,
    session::{Route, Session, SessionCell, Tap},
};

pub(crate) struct Effect {
    control: Mutex<Control>,
    session: SessionCell,
    /// 锁定的输入声道数；未锁定时为 0。
    channels: AtomicU32,
    /// Reset 之后的第一块标记为不连续。
    reset: AtomicBool,
}

struct Control {
    initialized: bool,
    endpoint: Option<EndpointId>,
    untapped: bool,
    /// 首次成功取得后保留到实例释放，同端点的实例共用。
    hub: Option<Arc<Hub>>,
    pins: Option<Pins>,
    /// 退回直通的原因，每次打开分流时记入 Hub。
    unavailable: Option<HRESULT>,
}

impl Effect {
    pub(crate) const fn new() -> Self {
        Self {
            control: Mutex::new(Control {
                initialized: false,
                endpoint: None,
                untapped: false,
                hub: None,
                pins: None,
                unavailable: None,
            }),
            session: SessionCell::new(),
            channels: AtomicU32::new(0),
            reset: AtomicBool::new(false),
        }
    }

    fn control(&self) -> MutexGuard<'_, Control> {
        self.control.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// # Safety
    /// 同 [`init::parse`]。
    pub(crate) unsafe fn initialize(&self, size: u32, data: *const u8, clsid: GUID) -> HRESULT {
        let mut control = self.control();
        if control.initialized {
            return APOERR_ALREADY_INITIALIZED;
        }
        // SAFETY: 由调用方保证。
        control.adopt(unsafe { init::parse(size, data, clsid) });
        S_OK
    }

    pub(crate) fn adopt(&self, init: Init) {
        self.control().adopt(init);
    }

    pub(crate) fn hosting_unavailable(&self, hresult: HRESULT) {
        self.control().unavailable = Some(hresult);
    }

    pub(crate) fn reset(&self) {
        self.reset.store(true, Ordering::Relaxed);
    }

    pub(crate) fn input_channels(&self) -> Option<u32> {
        Some(self.channels.load(Ordering::Relaxed)).filter(|&n| n != 0)
    }

    /// 重复锁定视同先解锁。
    ///
    /// # Safety
    /// `instance..instance + instance_len` 在解锁前有效且独占它覆盖的页。
    pub(crate) unsafe fn lock(
        &self,
        input: Option<Connection>,
        output: Option<Connection>,
        instance: *const u8,
        instance_len: usize,
    ) {
        let (layout, format) = match input.zip(output) {
            Some((i, o)) => (Layout::new(&i, &o), i.format),
            None => (
                Layout {
                    transfer: Transfer::Unknown,
                    max_frames: 0,
                },
                None,
            ),
        };
        if layout.transfer == Transfer::Unknown {
            self.control().report(
                Level::Warning,
                "Passthrough",
                S_OK,
                "missing connection, unreadable format or mismatched frame sizes: in place keeps data, otherwise outputs silence",
            );
        }
        // SAFETY: 由调用方保证。
        unsafe { self.begin(Route::Passthrough(layout), format, instance, instance_len) };
    }

    /// 子 APO 已接受锁定，分流只看输入连接。
    ///
    /// # Safety
    /// 同 [`Effect::lock`]。
    pub(crate) unsafe fn lock_hosted(
        &self,
        input: Option<Connection>,
        instance: *const u8,
        instance_len: usize,
    ) {
        let (max_frames, format) = input.map_or((0, None), |i| (i.max_frames, i.format));
        // SAFETY: 由调用方保证。
        unsafe { self.begin(Route::Hosted { max_frames }, format, instance, instance_len) };
    }

    /// # Safety
    /// 同 [`Effect::lock`]。
    unsafe fn begin(
        &self,
        route: Route,
        format: Option<UNCOMPRESSEDAUDIOFORMAT>,
        instance: *const u8,
        instance_len: usize,
    ) {
        let now = qpc_now();
        let mut control = self.control();
        self.end(&mut control);
        let tap = guard::control(None, || control.open_tap(format, now));
        // SAFETY: 由调用方保证。
        let (pins, errors) = unsafe { Pins::acquire(instance, instance_len) };
        for (what, error) in errors {
            if let Some(hub) = &control.hub {
                hub.record(FailureCode::MemoryLock, error.code(), now);
            }
            control.report(
                Level::Warning,
                "MemoryLock",
                error.code(),
                format!("lock {what}"),
            );
        }
        control.pins = Some(pins);
        self.channels
            .store(format.map_or(0, |f| f.dwSamplesPerFrame), Ordering::Relaxed);
        self.session.replace(Some(Session { route, tap }));
    }

    pub(crate) fn unlock(&self) -> HRESULT {
        if self.end(&mut self.control()) {
            S_OK
        } else {
            APOERR_ALREADY_UNLOCKED
        }
    }

    fn end(&self, control: &mut Control) -> bool {
        let Some(session) = self.session.replace(None) else {
            return false;
        };
        self.channels.store(0, Ordering::Relaxed);
        control.pins = None;
        let Some(tap) = session.tap else {
            return true;
        };
        let now = qpc_now();
        if tap.failed {
            if let Some(hub) = &control.hub {
                hub.record(FailureCode::Internal, E_FAIL, now);
            }
            control.report(
                Level::Error,
                "TapPanicked",
                E_FAIL,
                "tap write panicked; tapping stopped for this session",
            );
        }
        tap.end(now);
        true
    }

    /// # Safety
    /// 同 [`Session::process`]；指针可以为空。
    pub(crate) unsafe fn process(
        &self,
        qpc: Qpc,
        input: *const APO_CONNECTION_PROPERTY,
        output: *mut APO_CONNECTION_PROPERTY,
    ) {
        if input.is_null() || output.is_null() {
            return;
        }
        let Some(mut entered) = self.session.enter() else {
            // 未锁定：不知道缓冲大小，只能声明本周期无效。
            // SAFETY: 由调用方保证。
            unsafe {
                (*output).u32ValidFrameCount = 0;
                (*output).u32BufferFlags = BUFFER_INVALID;
            }
            return;
        };
        if let Some(session) = entered.as_mut() {
            // SAFETY: 由调用方保证。
            unsafe {
                session.process(qpc, input, output, || {
                    self.reset.swap(false, Ordering::Relaxed)
                });
            }
        }
    }

    /// # Safety
    /// 同 [`Session::tap`]；指针可以为空。
    pub(crate) unsafe fn tap(&self, qpc: Qpc, input: *const APO_CONNECTION_PROPERTY) {
        if input.is_null() {
            return;
        }
        if let Some(mut entered) = self.session.enter()
            && let Some(session) = entered.as_mut()
        {
            // SAFETY: 由调用方保证。
            unsafe { session.tap(qpc, input, || self.reset.swap(false, Ordering::Relaxed)) };
        }
    }
}

impl Drop for Effect {
    fn drop(&mut self) {
        // 引擎应先解锁；没有时同样结束流并记录诊断。
        let _ = self.unlock();
    }
}

impl Control {
    fn adopt(&mut self, init: Init) {
        self.initialized = true;
        self.endpoint = init.endpoint;
        self.untapped = init.untapped;
        for issue in init.issues {
            self.report(Level::Warning, "Initialize", S_OK, issue);
        }
    }

    fn report(&self, level: Level, event: &str, hresult: HRESULT, detail: impl AsRef<str>) {
        etw::write(level, event, self.endpoint, hresult, detail.as_ref());
    }

    fn open_tap(&mut self, format: Option<UNCOMPRESSEDAUDIOFORMAT>, now: Qpc) -> Option<Tap> {
        #[cfg(test)]
        assert!(
            !crate::fault::hit(crate::fault::Fault::OpenPanic),
            "injected open-stream panic"
        );
        if self.untapped {
            return None;
        }
        let Some(endpoint) = self.endpoint else {
            self.report(
                Level::Warning,
                "EndpointUnknown",
                S_OK,
                "endpoint GUID unavailable; passthrough only",
            );
            return None;
        };
        let hub = match &self.hub {
            Some(hub) => hub,
            None => match Hub::acquire(endpoint) {
                Ok(hub) => self.hub.insert(hub),
                Err(e) => {
                    let code = match &e {
                        wavesprig_shm::ShmError::Os(os) => os.code(),
                        _ => E_FAIL,
                    };
                    self.report(
                        Level::Error,
                        "HubUnavailable",
                        code,
                        format!("shared section unavailable; passthrough only: {e}"),
                    );
                    return None;
                }
            },
        };
        if let Some(hresult) = self.unavailable {
            hub.record(FailureCode::HostedEffectUnavailable, hresult, now);
        }
        if let Err(e) = hub.lock_header() {
            hub.record(FailureCode::MemoryLock, e.code(), now);
            self.report(Level::Warning, "MemoryLock", e.code(), "lock hub header");
            return None;
        }
        let Some(stream_format) = format.as_ref().and_then(tap_format) else {
            hub.reject(FailureCode::UnsupportedFormat, now);
            self.report(
                Level::Info,
                "UnsupportedFormat",
                S_OK,
                format!("passthrough only: {format:?}"),
            );
            return None;
        };
        let stream = match hub.open_stream(stream_format, now) {
            Ok(stream) => stream,
            Err(e) => {
                let (event, hresult) = match e {
                    OpenError::SlotsExhausted => ("SlotsExhausted", S_OK),
                    OpenError::Commit(commit) => ("MemoryCommit", HRESULT(commit.hresult)),
                };
                self.report(Level::Warning, event, hresult, e.to_string());
                return None;
            }
        };
        match hub.lock_stream(&stream) {
            Ok(lock) => Some(Tap {
                stream,
                lock,
                failed: false,
            }),
            Err(e) => {
                hub.record(FailureCode::MemoryLock, e.code(), now);
                self.report(
                    Level::Warning,
                    "MemoryLock",
                    e.code(),
                    format!("lock stream {}", stream.key().slot),
                );
                None
            }
        }
    }
}
