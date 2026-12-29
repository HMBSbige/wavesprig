//! 显示与激活回调在 OBS 图形线程上执行，不能等待会话启停。
//! 回调只更新期望状态，由各源的管理线程应用。

use std::ffi::{c_char, c_void};
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use wavesprig_core::{OutputLayout, QpcFrequency};
use wavesprig_session::{
    AudioBlock, EndpointChoice, Phase, Session, SessionConfig, SessionStatus, SettingsSource,
    SinkError,
};
use wavesprig_settings::RouteSettings;
use wavesprig_shm::qpc_frequency;
use wavesprig_win::io_error;

use crate::data::Data;
use crate::ffi::{self, ObsData, ObsProperties, ObsSource};
use crate::scene::{self, SourceConfig, Value};
use crate::status::Status;
use crate::{guard, log, page, text};

const WATCH_INTERVAL: Duration = Duration::from_secs(1);

/// 注册源类型。只能在 `obs_module_load` 中调用。
pub(crate) fn register() {
    let info = ffi::SourceInfo {
        id: c"wavesprig_tap_audio".as_ptr(),
        kind: ffi::OBS_SOURCE_TYPE_INPUT,
        output_flags: ffi::OBS_SOURCE_AUDIO
            | ffi::OBS_SOURCE_DO_NOT_DUPLICATE
            | ffi::OBS_SOURCE_DO_NOT_SELF_MONITOR,
        icon_type: ffi::OBS_ICON_TYPE_AUDIO_OUTPUT,
        get_name: Some(get_name),
        create: Some(create),
        destroy: Some(destroy),
        get_defaults: Some(get_defaults),
        get_properties: Some(get_properties),
        update: Some(update),
        activate: Some(activate),
        deactivate: Some(deactivate),
        show: Some(show),
        hide: Some(hide),
        ..Default::default()
    };
    // SAFETY: libobs 按传入的大小复制结构，回调均为静态函数。
    unsafe { ffi::obs_register_source_s(&raw const info, size_of_val(&info)) };
}

#[derive(Clone, Copy)]
pub(crate) struct SourcePtr(*mut ObsSource);

// SAFETY: libobs 允许跨线程投递；实例销毁前会停止会话并等待管理线程退出。
unsafe impl Send for SourcePtr {}

impl SourcePtr {
    pub(crate) fn get(self) -> *mut ObsSource {
        self.0
    }
}

#[derive(Clone, Default)]
struct Wanted {
    config: Arc<SourceConfig>,
    showing: bool,
    active: bool,
    quit: bool,
}

impl Wanted {
    fn used(&self) -> bool {
        self.showing || self.active
    }
}

#[derive(Default)]
pub(crate) struct Shared {
    wanted: Mutex<(u64, Wanted)>,
    changed: Condvar,
    current: Mutex<Current>,
}

#[derive(Default)]
struct Current {
    version: u64,
    state: RunState,
}

#[derive(Default)]
enum RunState {
    #[default]
    Stopped,
    Session {
        session: Session,
        config: Arc<SourceConfig>,
    },
    Failed(String),
}

impl RunState {
    fn status(&self) -> Status {
        match self {
            Self::Stopped => Status::Starting,
            Self::Session { session, .. } => Status::from(session.status()),
            Self::Failed(error) => Status::Failed(error.clone()),
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    fn change(&self, edit: impl FnOnce(&mut Wanted)) {
        let mut state = lock(&self.wanted);
        let (version, wanted) = &mut *state;
        let before = wanted.clone();
        edit(wanted);
        // show/activate 可以相继到达；仍在使用时不重复启动或重试。
        if wanted.config != before.config
            || wanted.used() != before.used()
            || wanted.quit != before.quit
        {
            *version += 1;
            self.changed.notify_one();
        }
    }

    // 已使用的源须等图形回调、管理线程和会话都处理完最新设置，才算就绪。
    pub(crate) fn status(&self, used: bool) -> Status {
        if !used {
            return Status::Idle;
        }
        let wanted = lock(&self.wanted);
        let current = lock(&self.current);
        if !wanted.1.used() || current.version < wanted.0 {
            return Status::Starting;
        }
        drop(wanted);
        current.state.status()
    }

    // 失败不在定时检查中重试；刷新只唤醒一次，且不会重启健康会话。
    pub(crate) fn retry(&self) {
        let mut wanted = lock(&self.wanted);
        let current = lock(&self.current);
        if !wanted.1.quit
            && wanted.1.used()
            && wanted.0 == current.version
            && current.state.status().retryable()
        {
            wanted.0 += 1;
            self.changed.notify_one();
        }
    }

    fn wait(&self, seen: &mut u64) -> (Wanted, bool) {
        let guard = lock(&self.wanted);
        let (guard, _) = self
            .changed
            .wait_timeout_while(guard, WATCH_INTERVAL, |w| w.0 == *seen)
            .unwrap_or_else(PoisonError::into_inner);
        let changed = guard.0 != *seen;
        *seen = guard.0;
        (guard.1.clone(), changed)
    }
}

pub(crate) struct Instance {
    pub source: SourcePtr,
    pub shared: Arc<Shared>,
    manager: Option<JoinHandle<()>>,
}

// 日志用编号区分源，不记录用户填写的源名。
static NEXT_ID: AtomicU32 = AtomicU32::new(1);

impl Instance {
    fn new(source: SourcePtr, config: SourceConfig) -> std::io::Result<Self> {
        let manager = Manager::new(source, NEXT_ID.fetch_add(1, Ordering::Relaxed), &config);
        let shared = Arc::new(Shared::default());
        shared.change(|w| w.config = Arc::new(config));
        let manager = thread::Builder::new()
            .name("wavesprig-obs-source".into())
            .spawn({
                let shared = Arc::clone(&shared);
                move || manager.run(&shared)
            })?;
        Ok(Self {
            source,
            shared,
            manager: Some(manager),
        })
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        self.shared.change(|w| w.quit = true);
        if let Some(manager) = self.manager.take() {
            let _ = manager.join();
        }
    }
}

/// 只在值稳定一个检查周期后报告变化，免得拖动滑块之类的连续修改刷屏。
struct Settled<T> {
    logged: T,
    seen: T,
}

impl<T: Clone + PartialEq> Settled<T> {
    fn new(value: T) -> Self {
        Self {
            logged: value.clone(),
            seen: value,
        }
    }

    fn observe(&mut self, value: T) -> bool {
        if value != self.seen {
            self.seen = value;
            return false;
        }
        if value == self.logged {
            return false;
        }
        self.logged = value;
        true
    }
}

struct Manager {
    source: SourcePtr,
    id: u32,
    phase: Option<Phase>,
    scope_log: Settled<String>,
    mix_log: Settled<String>,
    undecided_log: Settled<usize>,
}

impl Manager {
    fn new(source: SourcePtr, id: u32, config: &SourceConfig) -> Self {
        Self {
            source,
            id,
            phase: None,
            scope_log: Settled::new(scene::scope_summary(config)),
            mix_log: Settled::new(scene::mix_summary(config.route.as_ref())),
            undecided_log: Settled::new(0),
        }
    }

    fn log(&self, level: i32, message: &str) {
        log(level, &format!("source {}: {message}", self.id));
    }

    fn run(mut self, shared: &Shared) {
        let mut seen = u64::MAX;
        loop {
            let (wanted, changed) = shared.wait(&mut seen);
            if wanted.quit {
                self.stop(shared);
                return;
            }
            if changed {
                self.apply(shared, &wanted);
                lock(&shared.current).version = seen;
            }
            let status = lock(&shared.current).state.status();
            let now = status
                .session()
                .map(SessionStatus::phase)
                .filter(|p| *p != Phase::Starting);
            if let Some(phase) = now
                && self.phase.as_ref() != Some(&phase)
            {
                self.log(ffi::LOG_INFO, &format!("status: {phase}"));
                self.phase = Some(phase);
            }
            if !changed {
                self.log_settled(&wanted.config, status.session());
            }
        }
    }

    fn log_settled(&mut self, config: &SourceConfig, status: Option<&SessionStatus>) {
        if self.scope_log.observe(scene::scope_summary(config)) {
            self.log(
                ffi::LOG_INFO,
                &format!("capture scope: {}", self.scope_log.logged),
            );
        }
        if self
            .mix_log
            .observe(scene::mix_summary(config.route.as_ref()))
        {
            self.log(ffi::LOG_INFO, &format!("mix: {}", self.mix_log.logged));
        }
        let Some(status) = status else {
            self.undecided_log = Settled::new(0);
            return;
        };
        let undecided = status.scope.undecided;
        if self.undecided_log.observe(undecided) {
            self.log(
                ffi::LOG_INFO,
                &format!("streams with an unconfirmed source, not captured: {undecided}"),
            );
        }
    }

    fn apply(&mut self, shared: &Shared, wanted: &Wanted) {
        let config = &wanted.config;
        {
            let mut current = lock(&shared.current);
            if wanted.used()
                && !current.state.status().retryable()
                && let RunState::Session {
                    session,
                    config: running,
                } = &mut current.state
                && running.device == config.device
            {
                if running.scope != config.scope {
                    session.set_scope(config.scope.clone());
                }
                if running.route != config.route {
                    session.set_settings(settings_source(config.route));
                }
                *running = Arc::clone(config);
                return;
            }
        }
        self.stop(shared);
        self.phase = None;
        if wanted.used() {
            let state = self.start(config);
            lock(&shared.current).state = state;
        }
    }

    fn start(&mut self, config: &Arc<SourceConfig>) -> RunState {
        let mut info = ffi::AudioInfo::default();
        // SAFETY: 输出指针有效；音频子系统未初始化时返回 false。
        let rate = if unsafe { ffi::obs_get_audio_info(&raw mut info) } {
            info.samples_per_sec
        } else {
            48_000
        };
        let session_config = SessionConfig {
            endpoint: config.device,
            sample_rate: rate,
            settings: settings_source(config.route),
            scope: config.scope.clone(),
        };
        match Session::start(session_config, sink(self.source, qpc_frequency())) {
            Ok(session) => {
                let device = match config.device {
                    EndpointChoice::Fixed(id) => id.to_string(),
                    EndpointChoice::Default => "the default playback device".into(),
                };
                let (scope, mix) = (
                    scene::scope_summary(config),
                    scene::mix_summary(config.route.as_ref()),
                );
                self.log(
                    ffi::LOG_INFO,
                    &format!(
                        "receiving from {device} at {rate} Hz; capture scope: {scope}; mix: {mix}"
                    ),
                );
                self.scope_log = Settled::new(scope);
                self.mix_log = Settled::new(mix);
                RunState::Session {
                    session,
                    config: Arc::clone(config),
                }
            }
            Err(e) => {
                self.log(ffi::LOG_ERROR, &format!("can't start receiving: {e}"));
                RunState::Failed(e.to_string())
            }
        }
    }

    fn stop(&self, shared: &Shared) {
        // 先取出再释放：释放会等待采集线程，期间不占用锁。
        let state = std::mem::take(&mut lock(&shared.current).state);
        if matches!(state, RunState::Session { .. }) {
            drop(state);
            self.log(ffi::LOG_INFO, "stopped receiving");
        }
    }
}

fn settings_source(route: Option<RouteSettings>) -> SettingsSource {
    match route {
        Some(route) => SettingsSource::Fixed(route),
        None => wavesprig_settings::default_path().map_or(
            SettingsSource::Fixed(RouteSettings::default()),
            SettingsSource::File,
        ),
    }
}

fn speakers(layout: OutputLayout) -> i32 {
    match layout {
        OutputLayout::Stereo => ffi::SPEAKERS_STEREO,
        OutputLayout::Surround51 => ffi::SPEAKERS_5POINT1,
        OutputLayout::Surround71 => ffi::SPEAKERS_7POINT1,
    }
}

fn sink(
    source: SourcePtr,
    frequency: QpcFrequency,
) -> impl FnMut(&AudioBlock<'_>) -> Result<(), SinkError> + Send + 'static {
    move |block| {
        let mut data = [ptr::null(); ffi::MAX_AV_PLANES];
        for (plane, channel) in data.iter_mut().zip(0..block.channels()) {
            *plane = block.channel(channel).as_ptr().cast();
        }
        let audio = ffi::SourceAudio {
            data,
            frames: block.frames as u32,
            speakers: speakers(block.layout),
            format: ffi::AUDIO_FORMAT_FLOAT_PLANAR,
            samples_per_sec: block.sample_rate,
            // os_gettime_ns 在 Windows 上就是 QPC 按 128 位整数换算的纳秒（向下取整）。
            timestamp: block.time.as_nanos(frequency),
        };
        // SAFETY: 源在实例释放（停止会话）前一直有效；各平面在调用期间有效，libobs 会复制数据。
        unsafe { ffi::obs_source_output_audio(source.get(), &raw const audio) };
        Ok(())
    }
}

/// # Safety
///
/// `data` 为空或是 `create` 返回且尚未 `destroy` 的指针。
unsafe fn instance<'a>(data: *mut c_void) -> Option<&'a Instance> {
    // SAFETY: 非空指针来自 create，借用不超出销毁前的当前回调。
    unsafe { data.cast::<Instance>().as_ref() }
}

/// # Safety
///
/// `settings` 为空或是有效的设置对象。
unsafe fn read_config(settings: *mut ObsData) -> SourceConfig {
    // SAFETY: 在本次回调内读完设置，不保存指针。
    unsafe { Data::new(settings) }.map_or_default(|d| scene::parse(&d.raw()))
}

unsafe extern "C" fn get_name(_type_data: *mut c_void) -> *const c_char {
    guard(c"WaveSprig".as_ptr(), || {
        text::current().source_name.as_ptr()
    })
}

unsafe extern "C" fn create(settings: *mut ObsData, source: *mut ObsSource) -> *mut c_void {
    guard(ptr::null_mut(), || {
        // SAFETY: libobs 传入有效的设置对象。
        let config = unsafe { read_config(settings) };
        match Instance::new(SourcePtr(source), config) {
            Ok(instance) => Box::into_raw(Box::new(instance)).cast(),
            Err(e) => {
                log(
                    ffi::LOG_ERROR,
                    &io_error("spawn the manager thread", &e).to_string(),
                );
                ptr::null_mut()
            }
        }
    })
}

unsafe extern "C" fn destroy(data: *mut c_void) {
    guard((), || {
        if !data.is_null() {
            // SAFETY: `data` 由 `create` 的 Box::into_raw 得到，libobs 只销毁一次。
            drop(unsafe { Box::from_raw(data.cast::<Instance>()) });
        }
    });
}

unsafe extern "C" fn get_defaults(settings: *mut ObsData) {
    guard((), || {
        // SAFETY: libobs 传入有效的设置对象。
        let Some(data) = (unsafe { Data::new(settings) }) else {
            return;
        };
        let text = |v: &str| Value::Text(v.to_owned());
        data.set_default(scene::DEVICE, &text(scene::DEFAULT_DEVICE));
        data.set_default(scene::SCOPE_MODE, &text(scene::MODES[0].1));
        data.set_default(scene::SCOPE_GUESSES, &Value::Flag(false));
        data.set_default(scene::ROUTE_MODE, &text(scene::ROUTE_FOLLOW));
        for (key, value) in scene::route_values(&RouteSettings::default()) {
            data.set_default(key, &value);
        }
    });
}

unsafe extern "C" fn update(data: *mut c_void, settings: *mut ObsData) {
    guard((), || {
        // SAFETY: libobs 传入本源的实例与有效的设置对象。
        if let Some(instance) = unsafe { instance(data) } {
            // SAFETY: 更新期间设置对象有效。
            let config = unsafe { read_config(settings) };
            instance.shared.change(|w| w.config = Arc::new(config));
        }
    });
}

macro_rules! visibility_callback {
    ($name:ident, $field:ident, $value:expr) => {
        unsafe extern "C" fn $name(data: *mut c_void) {
            guard((), || {
                // SAFETY: libobs 传入本源的实例。
                if let Some(instance) = unsafe { instance(data) } {
                    instance.shared.change(|w| w.$field = $value);
                }
            });
        }
    };
}

visibility_callback!(show, showing, true);
visibility_callback!(hide, showing, false);
visibility_callback!(activate, active, true);
visibility_callback!(deactivate, active, false);

unsafe extern "C" fn get_properties(data: *mut c_void) -> *mut ObsProperties {
    guard(ptr::null_mut(), || {
        // SAFETY: libobs 传入本源的实例，或在没有实例时传入空指针。
        page::build(unsafe { instance(data) })
    })
}
