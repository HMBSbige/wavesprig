#![cfg(test)]

//! 设置 WAVESPRIG_OBS_DIR 指向 OBS 的 bin\64bit 后运行 cargo xtask check。
//! 子进程使用独立的 APPDATA 隔离插件设置，使用随机端点隔离流来源确认。

use std::ffi::{CStr, CString, c_char, c_int, c_long, c_void};
use std::path::Path;
use std::process::Command;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use wavesprig_core::{App, ChannelMask, EndpointId, Qpc, StreamFormat, StreamKey};
use wavesprig_session::Observer;
use wavesprig_shm::{is_process_alive, open_writer, qpc_frequency, qpc_now};
use wavesprig_transport::{BlockInfo, Samples};
use wavesprig_win::TestEndpoint;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::LibraryLoader::{
    AddDllDirectory, GetProcAddress, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW,
};
use windows::core::{HSTRING, PCSTR};

const RATE: u32 = 48_000;
const LEFT: f32 = 0.25;
const RIGHT: f32 = -0.5;
const SOURCE_ID: &CStr = c"wavesprig_tap_audio";
const CHILD: &str = "WAVESPRIG_OBS_TEST_CHILD";
const START_FAILURE: &str = "can't start receiving: unsupported output sample rate 4000 Hz";

#[repr(C)]
struct VideoInfo {
    graphics_module: *const c_char,
    fps_num: u32,
    fps_den: u32,
    base_width: u32,
    base_height: u32,
    output_width: u32,
    output_height: u32,
    output_format: c_int,
    adapter: u32,
    gpu_conversion: bool,
    colorspace: c_int,
    range: c_int,
    scale_type: c_int,
}

#[repr(C)]
struct AudioInfo {
    samples_per_sec: u32,
    speakers: c_int,
}

#[repr(C)]
struct AudioData {
    data: [*const f32; 8],
    frames: u32,
    timestamp: u64,
}

type Opaque = *mut c_void;
type CaptureFn = unsafe extern "C" fn(*mut c_void, Opaque, *const AudioData, bool);
type LogHandler = unsafe extern "C" fn(c_int, *const c_char, *mut c_void, *mut c_void);

macro_rules! obs_api {
    ($($name:ident: fn($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        struct Obs {
            $($name: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)*
        }

        impl Obs {
            fn load(module: HMODULE) -> Self {
                Self {
                    $($name: {
                        let name = concat!(stringify!($name), "\0");
                        // SAFETY: obs.dll 已加载，名称以 NUL 结尾。
                        let address = unsafe { GetProcAddress(module, PCSTR(name.as_ptr())) }
                            .expect(stringify!($name));
                        // SAFETY: 签名按 libobs 头文件声明，与导出函数一致。
                        unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, unsafe extern "C" fn($($arg),*) $(-> $ret)?>(address) }
                    },)*
                }
            }
        }
    };
}

obs_api! {
    base_set_log_handler: fn(LogHandler, *mut c_void);
    bnum_allocs: fn() -> c_long;
    os_gettime_ns: fn() -> u64;
    obs_startup: fn(*const c_char, *const c_char, *mut c_void) -> bool;
    obs_shutdown: fn();
    obs_reset_video: fn(*const VideoInfo) -> c_int;
    obs_reset_audio: fn(*const AudioInfo) -> bool;
    obs_enter_graphics: fn();
    obs_leave_graphics: fn();
    obs_open_module: fn(*mut Opaque, *const c_char, *const c_char) -> c_int;
    obs_init_module: fn(Opaque) -> bool;
    obs_source_get_display_name: fn(*const c_char) -> *const c_char;
    obs_data_create: fn() -> Opaque;
    obs_data_create_from_json: fn(*const c_char) -> Opaque;
    obs_data_get_json: fn(Opaque) -> *const c_char;
    obs_data_set_string: fn(Opaque, *const c_char, *const c_char);
    obs_data_get_string: fn(Opaque, *const c_char) -> *const c_char;
    obs_data_set_bool: fn(Opaque, *const c_char, bool);
    obs_data_get_bool: fn(Opaque, *const c_char) -> bool;
    obs_data_get_double: fn(Opaque, *const c_char) -> f64;
    obs_data_has_user_value: fn(Opaque, *const c_char) -> bool;
    obs_data_get_array: fn(Opaque, *const c_char) -> Opaque;
    obs_data_array_count: fn(Opaque) -> usize;
    obs_data_array_release: fn(Opaque);
    obs_data_release: fn(Opaque);
    obs_source_create: fn(*const c_char, *const c_char, Opaque, Opaque) -> Opaque;
    obs_source_update: fn(Opaque, Opaque);
    obs_source_showing: fn(Opaque) -> bool;
    obs_source_active: fn(Opaque) -> bool;
    obs_source_get_settings: fn(Opaque) -> Opaque;
    obs_source_release: fn(Opaque);
    obs_source_remove: fn(Opaque);
    obs_source_add_audio_capture_callback: fn(Opaque, CaptureFn, *mut c_void);
    obs_source_remove_audio_capture_callback: fn(Opaque, CaptureFn, *mut c_void);
    obs_source_properties: fn(Opaque) -> Opaque;
    obs_get_source_properties: fn(*const c_char) -> Opaque;
    obs_properties_get: fn(Opaque, *const c_char) -> Opaque;
    obs_properties_destroy: fn(Opaque);
    obs_properties_first: fn(Opaque) -> Opaque;
    obs_property_next: fn(*mut Opaque) -> bool;
    obs_property_name: fn(Opaque) -> *const c_char;
    obs_property_group_content: fn(Opaque) -> Opaque;
    obs_property_description: fn(Opaque) -> *const c_char;
    obs_property_visible: fn(Opaque) -> bool;
    obs_property_modified: fn(Opaque, Opaque) -> bool;
    obs_property_list_item_count: fn(Opaque) -> usize;
    obs_property_list_item_name: fn(Opaque, usize) -> *const c_char;
    obs_property_list_item_string: fn(Opaque, usize) -> *const c_char;
    obs_property_button_clicked: fn(Opaque, Opaque) -> bool;
    obs_scene_create: fn(*const c_char) -> Opaque;
    obs_scene_get_source: fn(Opaque) -> Opaque;
    obs_scene_add: fn(Opaque, Opaque) -> Opaque;
    obs_scene_release: fn(Opaque);
    obs_sceneitem_set_visible: fn(Opaque, bool) -> bool;
    obs_sceneitem_remove: fn(Opaque);
    obs_set_output_source: fn(u32, Opaque);
    obs_set_locale: fn(*const c_char);
}

unsafe extern "C" {
    /// UCRT 的格式化核心（`vsnprintf` 是它的内联包装）。
    fn __stdio_common_vsprintf(
        options: u64,
        buffer: *mut c_char,
        count: usize,
        format: *const c_char,
        locale: *mut c_void,
        args: *mut c_void,
    ) -> c_int;
}

/// `_CRT_INTERNAL_PRINTF_STANDARD_SNPRINTF_BEHAVIOR`。
const STANDARD_SNPRINTF: u64 = 2;

static LOG: Mutex<Vec<(c_int, String)>> = Mutex::new(Vec::new());

unsafe extern "C" fn log_handler(
    level: c_int,
    format: *const c_char,
    args: *mut c_void,
    _param: *mut c_void,
) {
    let mut buffer = [0 as c_char; 4096];
    // SAFETY: libobs 传入 printf 格式串与对应的 va_list；缓冲足够并以 NUL 结尾。
    unsafe {
        __stdio_common_vsprintf(
            STANDARD_SNPRINTF,
            buffer.as_mut_ptr(),
            buffer.len(),
            format,
            ptr::null_mut(),
            args,
        );
    }
    // SAFETY: 格式化结果以 NUL 结尾。
    let line = unsafe { CStr::from_ptr(buffer.as_ptr()) }
        .to_string_lossy()
        .into_owned();
    if level <= 200 || line.contains("wavesprig") {
        eprintln!("libobs[{level}] {line}");
    }
    LOG.lock().unwrap().push((level, line));
}

fn logged(text: &str) -> usize {
    LOG.lock()
        .unwrap()
        .iter()
        .filter(|(_, line)| line.starts_with("[wavesprig]") && line.contains(text))
        .count()
}

fn stops() -> usize {
    logged("stopped receiving")
}

// 按 10 ms 间隔提前写入并标记理想时间，避免线程调度延迟被误判为音频中断。
struct Host {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    keys: Vec<StreamKey>,
}

impl Host {
    /// 加上读头的延迟仍远小于共享环的容量（0.5 s），写入不会套圈读头。
    const LEAD: Duration = Duration::from_millis(200);

    fn start(endpoint: EndpointId, levels: &[[f32; 2]]) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let levels = levels.to_vec();
        let thread = thread::spawn({
            let stop = Arc::clone(&stop);
            move || {
                let (_hub, writer) = open_writer(endpoint, None).unwrap();
                let format = StreamFormat::new(RATE, 2, ChannelMask::STEREO).unwrap();
                let (frequency, opened) = (qpc_frequency(), qpc_now());
                let mut streams: Vec<_> = levels
                    .iter()
                    .map(|level| {
                        let stream = writer
                            .open_stream(format, opened, is_process_alive)
                            .unwrap();
                        (stream, level.repeat(480))
                    })
                    .collect();
                tx.send(streams.iter().map(|(s, _)| s.key()).collect::<Vec<_>>())
                    .unwrap();
                let start = Instant::now();
                let mut written = 0;
                while !stop.load(Ordering::Relaxed) {
                    let due =
                        ((start.elapsed() + Self::LEAD).as_secs_f64() * f64::from(RATE)) as u64;
                    while written + 480 <= due {
                        let offset = Qpc::from_rate(written, frequency, RATE.into());
                        let info = BlockInfo {
                            frames: 480,
                            qpc: Qpc::from_ticks(opened.ticks() + offset.ticks()),
                            engine_time: None,
                            discontinuity: false,
                        };
                        for (stream, block) in &mut streams {
                            // SAFETY: `block` 恰有 480 帧立体声。
                            unsafe { stream.push(Samples::Interleaved(block.as_ptr()), info) }
                                .unwrap();
                        }
                        written += 480;
                    }
                    thread::sleep(Duration::from_millis(2));
                }
            }
        });
        Self {
            stop,
            thread: Some(thread),
            keys: rx.recv().unwrap(),
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[derive(Clone, Debug)]
struct Chunk {
    timestamp: u64,
    frames: u32,
    left: Vec<f32>,
    right: Vec<f32>,
    /// 收到时的 os_gettime_ns。
    received: u64,
}

fn mean(samples: &[f32]) -> f32 {
    samples.iter().sum::<f32>() / samples.len() as f32
}

fn near(chunk: &Chunk, level: [f32; 2]) -> bool {
    (mean(&chunk.left) - level[0]).abs() < 2e-3 && (mean(&chunk.right) - level[1]).abs() < 2e-3
}

struct Captured {
    now: unsafe extern "C" fn() -> u64,
    chunks: Mutex<Vec<Chunk>>,
}

unsafe extern "C" fn on_audio(
    param: *mut c_void,
    _source: Opaque,
    audio: *const AudioData,
    _muted: bool,
) {
    // SAFETY: param 是注册时传入的 Captured，在移除回调前一直有效；audio 在回调期间有效。
    let (captured, audio) = unsafe { (&*param.cast::<Captured>(), &*audio) };
    let frames = audio.frames as usize;
    let plane = |c: usize| {
        // SAFETY: OBS 输出为立体声平面 float，每平面 `frames` 个采样。
        unsafe { std::slice::from_raw_parts(audio.data[c], frames) }.to_vec()
    };
    let chunk = Chunk {
        timestamp: audio.timestamp,
        frames: audio.frames,
        left: plane(0),
        right: plane(1),
        // SAFETY: libobs 的无参函数。
        received: unsafe { (captured.now)() },
    };
    captured.chunks.lock().unwrap().push(chunk);
}

impl Captured {
    fn new(obs: &Obs) -> Self {
        Self {
            now: obs.os_gettime_ns,
            chunks: Mutex::new(Vec::new()),
        }
    }

    fn param(&self) -> *mut c_void {
        ptr::from_ref(self).cast_mut().cast()
    }

    fn take(&self) -> Vec<Chunk> {
        std::mem::take(&mut *self.chunks.lock().unwrap())
    }

    fn collect(&self, duration: Duration) -> Vec<Chunk> {
        self.take();
        thread::sleep(duration);
        self.take()
    }

    fn wait_for_audio(&self, what: &str, matches: impl Fn(&Chunk) -> bool) {
        self.take();
        wait_until(what, || {
            self.chunks
                .lock()
                .unwrap()
                .last_chunk::<50>()
                .is_some_and(|new| new.iter().all(&matches))
        });
    }

    fn settle(&self, what: &str, level: [f32; 2]) {
        wait_until(what, || {
            self.chunks
                .lock()
                .unwrap()
                .last()
                .is_some_and(|c| near(c, level))
        });
        thread::sleep(Duration::from_millis(200));
    }
}

fn cstring(text: &str) -> CString {
    CString::new(text).unwrap()
}

fn text(p: *const c_char) -> String {
    assert!(!p.is_null());
    // SAFETY: libobs 返回以 NUL 结尾的字符串。
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "等待{what}超时");
        thread::sleep(Duration::from_millis(20));
    }
}

fn check_continuous(chunks: &[Chunk]) {
    assert!(chunks.len() >= 30, "只收到 {} 块", chunks.len());
    for [a, b] in chunks.array_windows() {
        assert_eq!(b.timestamp - a.timestamp, 10_000_000);
    }
}

fn check_level(chunks: &[Chunk], level: [f32; 2]) {
    assert!(chunks.len() >= 50, "只收到 {} 块", chunks.len());
    for chunk in chunks {
        assert_eq!(chunk.frames, 480);
        assert!(
            near(chunk, level),
            "电平 {} / {}，应为 {level:?}；零值采样 {}，首尾 {:?} {:?}",
            mean(&chunk.left),
            mean(&chunk.right),
            chunk.left.iter().filter(|&&x| x == 0.0).count(),
            &chunk.left[..4],
            &chunk.left[chunk.left.len() - 4..]
        );
        let lag_ms = (chunk.received - chunk.timestamp) as f64 / 1e6;
        assert!((45.0..=80.0).contains(&lag_ms), "交付滞后 {lag_ms} ms");
    }
    check_continuous(chunks);
}

fn check_stream(chunks: &[Chunk]) {
    check_level(chunks, [LEFT, RIGHT]);
}

fn silent(chunk: &Chunk) -> bool {
    chunk.left.iter().chain(&chunk.right).all(|&x| x == 0.0)
}

fn check_silent(chunks: &[Chunk]) {
    assert!(chunks.len() >= 50, "只收到 {} 块", chunks.len());
    assert!(chunks.iter().all(silent));
}

// simhost 各声道频率为 hz × (1 + c / 16)。用正弦递推跨块检查漏样、重样和削波。
fn check_sine(chunks: &[Chunk], hz: f64) {
    assert!(chunks.len() >= 100, "只收到 {} 块", chunks.len());
    check_continuous(chunks);
    let seconds = chunks.len() as f64 * 0.01;
    for (channel, samples) in [
        chunks
            .iter()
            .flat_map(|c| c.left.iter().copied())
            .collect::<Vec<_>>(),
        chunks
            .iter()
            .flat_map(|c| c.right.iter().copied())
            .collect(),
    ]
    .into_iter()
    .enumerate()
    {
        let hz = hz * (1.0 + channel as f64 / 16.0);
        let k = 2.0 * (std::f64::consts::TAU * hz / f64::from(RATE)).cos();
        let residual = samples
            .array_windows()
            .map(|&[a, b, c]| (f64::from(c) - k * f64::from(b) + f64::from(a)).abs())
            .fold(0.0, f64::max);
        let rms = (samples.iter().map(|&x| f64::from(x).powi(2)).sum::<f64>()
            / samples.len() as f64)
            .sqrt();
        let crossings = samples
            .array_windows()
            .filter(|&&[a, b]| (a < 0.0) != (b < 0.0))
            .count() as f64;
        eprintln!(
            "声道 {channel}：{hz} Hz，残差最大 {residual:.2e}，RMS {rms:.4}，过零 {crossings}（期望 {}）",
            2.0 * hz * seconds
        );
        assert!(
            residual < 2e-3,
            "声道 {channel} 不连续或失真：残差 {residual}"
        );
        assert!(
            (rms - 0.25 / 2f64.sqrt()).abs() < 0.005,
            "声道 {channel} 电平 {rms}"
        );
        assert!(
            (crossings - 2.0 * hz * seconds).abs() <= 3.0,
            "声道 {channel} 频率不符"
        );
    }
}

struct Probe<'a> {
    obs: &'a Obs,
    source: Opaque,
    item: Opaque,
    captured: Box<Captured>,
}

impl<'a> Probe<'a> {
    /// # Safety
    ///
    /// libobs 已初始化，`scene` 有效。
    unsafe fn new(obs: &'a Obs, scene: Opaque, name: &CStr, json: &str) -> Self {
        let captured = Box::new(Captured::new(obs));
        // SAFETY: 场景有效；名称和 JSON 以 NUL 结尾，音频回调参数由 Probe 持有。
        unsafe {
            let settings = (obs.obs_data_create_from_json)(cstring(json).as_ptr());
            assert!(!settings.is_null(), "{json}");
            let source = (obs.obs_source_create)(
                SOURCE_ID.as_ptr(),
                name.as_ptr(),
                settings,
                ptr::null_mut(),
            );
            (obs.obs_data_release)(settings);
            (obs.obs_source_add_audio_capture_callback)(source, on_audio, captured.param());
            let item = (obs.obs_scene_add)(scene, source);
            Self {
                obs,
                source,
                item,
                captured,
            }
        }
    }

    fn hide(&self) {
        // OBS 要到后续音频帧才会停用已隐藏的场景项。
        // SAFETY: 场景项及其源由本实例持有。
        unsafe {
            assert!((self.obs.obs_sceneitem_set_visible)(self.item, false));
            wait_until("源停用", || {
                !(self.obs.obs_source_showing)(self.source)
                    && !(self.obs.obs_source_active)(self.source)
            });
        }
    }

    fn update(&self, json: &str) {
        let obs = self.obs;
        // SAFETY: 源有效；设置对象用完即释放。
        unsafe {
            let settings = (obs.obs_data_create_from_json)(cstring(json).as_ptr());
            assert!(!settings.is_null(), "{json}");
            (obs.obs_source_update)(self.source, settings);
            (obs.obs_data_release)(settings);
        }
    }

    fn with_settings<T>(&self, body: impl FnOnce(Opaque) -> T) -> T {
        // SAFETY: 源有效；返回新引用，用完释放。
        unsafe {
            let settings = (self.obs.obs_source_get_settings)(self.source);
            let result = body(settings);
            (self.obs.obs_data_release)(settings);
            result
        }
    }
}

impl Drop for Probe<'_> {
    fn drop(&mut self) {
        let obs = self.obs;
        // SAFETY: 先移除音频回调，再释放参数和场景项。
        unsafe {
            (obs.obs_source_remove_audio_capture_callback)(
                self.source,
                on_audio,
                self.captured.param(),
            );
            (obs.obs_sceneitem_remove)(self.item);
            (obs.obs_source_release)(self.source);
        }
    }
}

struct Props<'a> {
    obs: &'a Obs,
    props: Opaque,
}

impl<'a> Props<'a> {
    fn of(obs: &'a Obs, source: Opaque) -> Self {
        // SAFETY: 源有效。
        let props = unsafe { (obs.obs_source_properties)(source) };
        assert!(!props.is_null());
        Self { obs, props }
    }

    fn get(&self, name: &str) -> Opaque {
        // SAFETY: 属性集有效；按名称查找包括各组。
        let property = unsafe { (self.obs.obs_properties_get)(self.props, cstring(name).as_ptr()) };
        assert!(!property.is_null(), "没有属性 {name}");
        property
    }

    fn visible(&self, name: &str) -> bool {
        // SAFETY: 属性有效。
        unsafe { (self.obs.obs_property_visible)(self.get(name)) }
    }

    fn description(&self, name: &str) -> String {
        // SAFETY: 属性有效。
        text(unsafe { (self.obs.obs_property_description)(self.get(name)) })
    }

    fn shown_in(&self, group: &str) -> Vec<String> {
        let obs = self.obs;
        let mut names = Vec::new();
        // SAFETY: 组属性有效；遍历期间属性集不变，没有下一项时 obs_property_next 置空。
        unsafe {
            let mut property =
                (obs.obs_properties_first)((obs.obs_property_group_content)(self.get(group)));
            while !property.is_null() {
                if (obs.obs_property_visible)(property) {
                    names.push(text((obs.obs_property_name)(property)));
                }
                (obs.obs_property_next)(&raw mut property);
            }
        }
        names
    }

    fn items(&self, name: &str) -> Vec<(String, String)> {
        let list = self.get(name);
        let obs = self.obs;
        // SAFETY: 列表属性有效。
        unsafe {
            (0..(obs.obs_property_list_item_count)(list))
                .map(|i| {
                    (
                        text((obs.obs_property_list_item_name)(list, i)),
                        text((obs.obs_property_list_item_string)(list, i)),
                    )
                })
                .collect()
        }
    }

    fn click(&self, name: &str, source: Opaque) -> bool {
        // SAFETY: 按钮属性与源有效。
        unsafe { (self.obs.obs_property_button_clicked)(self.get(name), source) }
    }

    /// 像 OBS 属性页那样：先以新设置更新源，再调用属性的修改回调。
    fn change(&self, probe: &Probe<'_>, name: &str, edit: impl FnOnce(Opaque)) -> bool {
        probe.with_settings(|settings| {
            edit(settings);
            // SAFETY: 源、设置与属性有效。
            unsafe {
                (self.obs.obs_source_update)(probe.source, ptr::null_mut());
                (self.obs.obs_property_modified)(self.get(name), settings)
            }
        })
    }
}

impl Drop for Props<'_> {
    fn drop(&mut self) {
        // SAFETY: 属性集由本对象持有。
        unsafe { (self.obs.obs_properties_destroy)(self.props) };
    }
}

// 占用图形上下文推迟下一帧，模拟加入场景后显示回调尚未到达。
fn before_next_frame<T>(obs: &Obs, body: impl FnOnce() -> T) -> T {
    let (tx, rx) = mpsc::channel();
    thread::scope(|s| {
        s.spawn(move || {
            // SAFETY: 进入与离开图形上下文成对，在同一线程上。
            unsafe { (obs.obs_enter_graphics)() };
            // 正在进行的一帧在此期间结束各源的 tick，随后等待图形上下文。
            thread::sleep(Duration::from_millis(10));
            tx.send(()).unwrap();
            thread::sleep(Duration::from_millis(150));
            // SAFETY: 与同一线程的 obs_enter_graphics 配对。
            unsafe { (obs.obs_leave_graphics)() };
        });
        rx.recv().unwrap();
        body()
    })
}

fn assert_status(props: &Props<'_>, expected: &str) {
    let status = props.description("status");
    assert!(status.contains(expected), "应为“{expected}”：{status}");
}

fn set_string(obs: &Obs, settings: Opaque, name: &str, value: &str) {
    // SAFETY: 设置对象有效。
    unsafe { (obs.obs_data_set_string)(settings, cstring(name).as_ptr(), cstring(value).as_ptr()) };
}

fn has_user_value(obs: &Obs, settings: Opaque, name: &str) -> bool {
    // SAFETY: 设置对象有效。
    unsafe { (obs.obs_data_has_user_value)(settings, cstring(name).as_ptr()) }
}

fn json(obs: &Obs, settings: Opaque) -> String {
    // SAFETY: 设置对象有效；返回的字符串由设置对象持有。
    text(unsafe { (obs.obs_data_get_json)(settings) })
}

/// # Safety
///
/// libobs 已初始化，`scene` 有效。
unsafe fn simhost_chain(obs: &Obs, scene: Opaque, simhost: &Path) {
    let test = TestEndpoint::random().unwrap();
    let endpoint = test.id();
    let device = endpoint.mmdevice_id();
    // SAFETY: 调用方持有已初始化的 libobs 和场景，寿命覆盖这些源。
    let (all, listed) = unsafe {
        (
            Probe::new(
                obs,
                scene,
                c"APO 链路",
                &format!(r#"{{"device_id":"{device}"}}"#),
            ),
            Probe::new(
                obs,
                scene,
                c"APO 链路（指定应用）",
                &format!(
                    r#"{{"device_id":"{device}","scope_mode":"include","scope_apps":[{{"value":"wavesprig-simhost.exe"}}]}}"#
                ),
            ),
        )
    };
    let child = Command::new(simhost)
        .args(["--endpoint", &endpoint.to_string()])
        .args(["--signal", "sine", "--sine-hz", "1000", "--duration", "6s"])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("无法启动 simhost");
    wait_until("APO 链路的数据", || {
        all.captured
            .chunks
            .lock()
            .unwrap()
            .iter()
            .any(|c| c.left.iter().any(|&x| x != 0.0))
    });
    thread::sleep(Duration::from_millis(500));
    listed.captured.take();
    check_sine(&all.captured.collect(Duration::from_secs(2)), 1000.0);
    check_silent(&listed.captured.take());
    let output = child.wait_with_output().unwrap();
    let report = String::from_utf8_lossy(&output.stdout);
    eprintln!("simhost：\n{report}");
    assert!(output.status.success(), "simhost 自检失败");
}

/// # Safety
///
/// libobs 已初始化，`scene` 是输出场景。
unsafe fn per_source_scopes(obs: &Obs, scene: Opaque) {
    let test = TestEndpoint::random().unwrap();
    let endpoint = test.id();
    // 第四条流始终静音：属性页只为出过声的流列出确认入口。
    let levels = [[0.1, -0.1], [0.2, -0.2], [0.3, -0.3], [0.0, 0.0]];
    let host = Host::start(endpoint, &levels);
    let keys = host.keys.clone();
    let device = endpoint.mmdevice_id();
    let settings = |extra: &str| format!(r#"{{"device_id":"{device}"{extra}}}"#);
    let pick = |key: StreamKey| format!(r#","scope_mode":"perStream","stream_{key}":true"#);
    // SAFETY: 调用方持有已初始化的 libobs 和场景，寿命覆盖这些源。
    let (defaults, a, b, listed) = unsafe {
        (
            Probe::new(obs, scene, c"只设设备", &settings("")),
            Probe::new(obs, scene, c"流 A", &settings(&pick(keys[0]))),
            Probe::new(obs, scene, c"流 B", &settings(&pick(keys[1]))),
            Probe::new(
                obs,
                scene,
                c"指定应用",
                &settings(r#","scope_mode":"include","scope_apps":[{"value":" Game.exe "}]"#),
            ),
        )
    };
    let sum = [0.6, -0.6];
    defaults.captured.settle("只设设备的源接收", sum);
    a.captured.settle("源 A 接收", levels[0]);
    b.captured.settle("源 B 接收", levels[1]);
    for probe in [&defaults, &a, &b, &listed] {
        probe.captured.take();
    }
    thread::sleep(Duration::from_secs(1));
    check_level(&defaults.captured.take(), sum);
    check_level(&a.captured.take(), levels[0]);
    check_level(&b.captured.take(), levels[1]);
    // 模拟宿主的流不属于任何会话：来源未定，指定模式什么也不录，并提示出过声的三条流来源未定。
    check_silent(&listed.captured.take());
    wait_until("提示来源未定", || {
        logged("unconfirmed source, not captured: 3") > 0
    });

    let before = stops();
    a.captured.take();
    b.captured.take();
    a.update(&format!(
        r#"{{"stream_{}":false,"stream_{}":true}}"#,
        keys[0], keys[2]
    ));
    a.captured.settle("源 A 换流", levels[2]);
    thread::sleep(Duration::from_millis(300));
    check_continuous(&a.captured.take());
    check_level(&b.captured.take(), levels[1]);
    check_level(&a.captured.collect(Duration::from_secs(1)), levels[2]);
    assert_eq!(stops(), before, "改动采集范围不应重启会话");
    wait_until("记录新的范围", || {
        logged(&format!("capture scope: 1 selected streams ({})", keys[2])) > 0
    });

    per_stream_page(obs, &a, &keys);
    confirm_page(obs, &listed, &keys, levels[0], endpoint);
    status_follows_changes(obs, &defaults, &device);
    drop((defaults, a, b, listed));
    drop(host);
}

fn per_stream_page(obs: &Obs, a: &Probe<'_>, keys: &[StreamKey]) {
    let stale = "stream_1-1-1-1-1";
    // SAFETY: 设置对象有效。
    a.with_settings(|s| unsafe { (obs.obs_data_set_bool)(s, cstring(stale).as_ptr(), true) });
    for _ in 0..3 {
        let props = Props::of(obs, a.source);
        assert!(props.visible("streams") && !props.visible("scope_apps"));
        assert_eq!(props.description("streams"), "当前的流");
        for key in keys {
            assert!(props.visible(&format!("stream_{key}")));
            assert!(!props.visible(&format!("confirm_{key}")));
        }
        let label = props.description(&format!("stream_{}", keys[2]));
        assert!(
            label.contains("48 kHz · 2 声道") && label.contains("正在接收"),
            "{label}"
        );
        assert!(!props.visible("streams_note"));
        assert!(props.visible("mix_hint") && !props.visible("route_gain_db"));
        assert!(props.click("refresh", a.source));
        assert!(props.visible(&format!("stream_{}", keys[0])));
    }
    a.with_settings(|s| {
        assert!(!has_user_value(obs, s, stale), "已结束的流的勾选应被清理");
        // SAFETY: 设置对象有效。
        assert!(unsafe {
            (obs.obs_data_get_bool)(s, cstring(&format!("stream_{}", keys[2])).as_ptr())
        });
    });
}

fn confirm_page(
    obs: &Obs,
    listed: &Probe<'_>,
    keys: &[StreamKey],
    level: [f32; 2],
    endpoint: EndpointId,
) {
    let confirm = |key: StreamKey| format!("confirm_{key}");
    let (&quiet, audible) = keys.split_last().unwrap();
    let props = Props::of(obs, listed.source);
    assert_eq!(props.description("streams"), "确认或更正来源");
    assert_eq!(
        props.shown_in("streams"),
        audible.iter().map(|&k| confirm(k)).collect::<Vec<_>>()
    );
    assert!(!props.visible(&confirm(quiet)));
    assert_eq!(
        props.items(&confirm(keys[0])),
        [
            ("自动识别".to_owned(), String::new()),
            ("Game.exe".to_owned(), "Game.exe".to_owned())
        ]
    );
    let status = props.description("status");
    assert!(status.contains("状态："), "{status}");
    assert!(props.visible("scope_apps") && props.visible("scope_rule_note"));

    let choose = |props: &Props<'_>, key: StreamKey, value: &str| {
        let name = confirm(key);
        assert!(props.change(listed, &name, |s| set_string(obs, s, &name, value)));
    };
    // 测试程序与 OBS 插件 DLL 分别链接会话库，不共享进程内的观察者。
    let gui = Observer::acquire(endpoint);
    let game = "Game.exe".parse().unwrap();
    let gui_sees = |app: Option<&App>| {
        gui.snapshot()
            .stream(keys[0])
            .is_some_and(|s| s.attribution.user_confirmed() == app)
    };
    wait_until("独立观察者看到未确认的流", || gui_sees(None));
    choose(&props, keys[0], "Game.exe");
    wait_until("独立观察者收到 OBS 的确认", || {
        gui_sees(Some(&game))
    });
    listed.with_settings(|s| {
        assert!(!has_user_value(obs, s, &confirm(keys[0])));
        assert!(!json(obs, s).contains("confirm_"), "{}", json(obs, s));
    });
    assert!(props.description(&confirm(keys[0])).contains("Game.exe"));
    assert!(props.visible(&confirm(keys[0])), "已确认的流仍可更正");
    listed.captured.settle("确认后录入", level);
    check_level(&listed.captured.collect(Duration::from_secs(1)), level);

    gui.confirm(keys[0], None).unwrap();
    listed
        .captured
        .wait_for_audio("外部恢复自动识别后停录", silent);
    assert!(props.click("refresh", listed.source));
    assert!(!props.description(&confirm(keys[0])).contains("Game.exe"));

    gui.confirm(keys[0], Some(game)).unwrap();
    listed
        .captured
        .wait_for_audio("外部确认后录入", |c| near(c, level));
    assert!(props.click("refresh", listed.source));
    assert!(props.description(&confirm(keys[0])).contains("Game.exe"));
    app_lists_fail_closed(obs, listed, level);
    drop(props);

    let props = Props::of(obs, listed.source);
    let mut order: Vec<_> = audible[1..].iter().map(|&k| confirm(k)).collect();
    order.push(confirm(keys[0]));
    assert_eq!(props.shown_in("streams"), order);
    assert!(!props.visible("streams_note"));
    for &key in &audible[1..] {
        choose(&props, key, "Game.exe");
    }
    assert!(props.visible("streams_note"));
    assert!(
        props
            .description("streams_note")
            .contains("没有待确认来源的流"),
        "{}",
        props.description("streams_note")
    );

    for &key in audible.iter().rev() {
        choose(&props, key, "");
    }
    wait_until("独立观察者收到 OBS 撤销确认", || gui_sees(None));
    listed.captured.settle("撤销确认", [0.0, 0.0]);
    check_silent(&listed.captured.collect(Duration::from_secs(1)));

    for _ in 0..2 {
        listed.with_settings(|s| set_string(obs, s, "scope_running", "discord.exe"));
        assert!(props.click("scope_add", listed.source));
    }
    listed.with_settings(|s| {
        assert!(!has_user_value(obs, s, "scope_running"));
        // SAFETY: 设置对象有效；数组用完释放。
        let count = unsafe {
            let array = (obs.obs_data_get_array)(s, c"scope_apps".as_ptr());
            let count = (obs.obs_data_array_count)(array);
            (obs.obs_data_array_release)(array);
            count
        };
        assert_eq!(count, 2);
    });
    wait_until("记录新的名单", || {
        logged("capture scope: only [discord.exe, Game.exe], guesses off") > 0
    });
    drop(props);
    for _ in 0..5 {
        let props = Props::of(obs, listed.source);
        assert!(props.click("refresh", listed.source));
    }
}

// 调用时只有第一条流确认为 Game.exe，其他流来源未定；空排除名单应仍录入第一条流。
fn app_lists_fail_closed(obs: &Obs, probe: &Probe<'_>, level: [f32; 2]) {
    for (invalid, valid) in [
        (
            r#"{"scope_mode":"exclude","scope_apps":[{"value":"other.exe"},{"value":42}]}"#,
            r#"{"scope_mode":"exclude","scope_apps":[{"value":""}]}"#,
        ),
        (
            r#"{"scope_mode":"include","scope_apps":[{},{"value":"Game.exe"}]}"#,
            r#"{"scope_mode":"include","scope_apps":[{"value":" Game.exe "}]}"#,
        ),
    ] {
        probe.update(invalid);
        let status = Props::of(obs, probe.source).description("status");
        assert!(
            status.contains("无法读取应用名单，不录任何声音"),
            "{invalid}: {status}"
        );
        probe.captured.wait_for_audio("损坏名单禁止录入", silent);
        probe.update(valid);
        probe
            .captured
            .wait_for_audio("修正名单后恢复录入", |c| near(c, level));
    }
}

fn status_follows_changes(obs: &Obs, probe: &Probe<'_>, device: &str) {
    let props = Props::of(obs, probe.source);
    let set = |name: &str, value: &str| {
        assert!(props.change(probe, name, |s| set_string(obs, s, name, value)));
    };
    assert_status(&props, "正在接收");
    for _ in 0..2 {
        set("scope_mode", "include");
        assert_status(&props, "不在采集范围内");
        set("scope_mode", "all");
        assert_status(&props, "正在接收");
    }
    let other_device = TestEndpoint::random().unwrap();
    let missing = other_device.id().mmdevice_id();
    set("device_id", &missing);
    assert_status(&props, "未启用");
    set("device_id", device);
    assert_status(&props, "正在接收");
}

/// # Safety
///
/// libobs 已初始化，尚无输出场景或运行中的源。
unsafe fn startup_failure_recovers(obs: &Obs) {
    // SAFETY: 只改变测试宿主的音频设置；源失败时尚未投递音频。
    unsafe {
        assert!((obs.obs_reset_audio)(&AudioInfo {
            samples_per_sec: 4_000,
            speakers: 2,
        }));
        let scene = (obs.obs_scene_create)(c"启动恢复".as_ptr());
        (obs.obs_set_output_source)(0, (obs.obs_scene_get_source)(scene));
        let test = TestEndpoint::random().unwrap();
        let endpoint = test.id();
        let host = Host::start(endpoint, &[[LEFT, RIGHT]]);
        let probe = Probe::new(
            obs,
            scene,
            c"启动恢复",
            &format!(
                r#"{{"device_id":"{}","route_mode":"custom","route_limiter":false}}"#,
                endpoint.mmdevice_id()
            ),
        );
        let props = Props::of(obs, probe.source);
        assert_status(&props, "启动接收失败");
        assert_status(&props, "4000 Hz");
        assert_eq!(logged(START_FAILURE), 1);

        probe.update("{}");
        assert_status(&Props::of(obs, probe.source), "启动接收失败");
        thread::sleep(Duration::from_millis(2_100));
        assert_eq!(logged(START_FAILURE), 1, "无变化与定时检查不能重试");

        probe.update(r#"{"scope_guesses":true}"#);
        assert_status(&Props::of(obs, probe.source), "启动接收失败");
        assert_eq!(logged(START_FAILURE), 2, "配置变化应重新尝试启动");
        assert!(props.click("refresh", probe.source));
        assert_status(&props, "启动接收失败");
        assert_eq!(logged(START_FAILURE), 3, "手动刷新只重试一次");

        probe.hide();
        assert_status(&Props::of(obs, probe.source), "未使用");
        thread::sleep(Duration::from_millis(1_100));
        assert_eq!(logged(START_FAILURE), 3, "隐藏时不能重试");
        assert!((obs.obs_sceneitem_set_visible)(probe.item, true));
        assert_status(&Props::of(obs, probe.source), "启动接收失败");
        assert_eq!(logged(START_FAILURE), 4, "重新使用源应重试");

        assert!((obs.obs_reset_audio)(&AudioInfo {
            samples_per_sec: RATE,
            speakers: 2,
        }));
        probe.update(r#"{"scope_guesses":false}"#);
        probe
            .captured
            .settle("配置更新后从启动失败恢复", [LEFT, RIGHT]);
        let before = stops();
        assert!(props.click("refresh", probe.source));
        assert_status(&props, "正在接收");
        check_stream(&probe.captured.collect(Duration::from_secs(1)));
        assert_eq!(stops(), before, "刷新不能重启正常会话");
        assert_eq!(logged(START_FAILURE), 4);
        drop(probe);
        (obs.obs_set_output_source)(0, ptr::null_mut());
        (obs.obs_source_remove)((obs.obs_scene_get_source)(scene));
        (obs.obs_scene_release)(scene);
        wait_until("恢复后的源停止", || stops() > before);
        assert!(props.click("refresh", ptr::null_mut()));
        assert_status(&props, "未使用");
        drop((props, host));
    }
}

/// # Safety
///
/// libobs 已初始化，`scene` 是输出场景。
unsafe fn per_source_mix(obs: &Obs, scene: Opaque, appdata: &Path) {
    let test = TestEndpoint::random().unwrap();
    let endpoint = test.id();
    let dir = appdata.join("WaveSprig");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("settings.json");
    let saved = format!(
        r#"{{"version":1,"endpoints":{{"{endpoint}":{{"outputGainDb":-6.0206,"limiter":{{"enabled":false}}}}}}}}"#
    );
    std::fs::write(&path, &saved).unwrap();
    let host = Host::start(endpoint, &[[LEFT, RIGHT]]);
    let settings = format!(r#"{{"device_id":"{}"}}"#, endpoint.mmdevice_id());
    // SAFETY: 调用方持有已初始化的 libobs 和场景，寿命覆盖这些源。
    let (one, two) = unsafe {
        (
            Probe::new(obs, scene, c"混音 1", &settings),
            Probe::new(obs, scene, c"混音 2", &settings),
        )
    };
    let half = [LEFT / 2.0, RIGHT / 2.0];
    one.captured.settle("源 1 按设备设置接收", half);
    two.captured.settle("源 2 按设备设置接收", half);

    let before = stops();
    let props = Props::of(obs, one.source);
    std::fs::write(&path, "{").unwrap();
    wait_until("会话保留损坏前的混音", || {
        assert!(props.click("refresh", one.source));
        props.description("status").contains("读取设置失败")
    });
    one.captured.take();
    assert!(props.change(&one, "route_mode", |s| set_string(
        obs,
        s,
        "route_mode",
        "custom"
    )));
    one.with_settings(|s| {
        assert!(has_user_value(obs, s, "route_gain_db"));
        // SAFETY: 设置对象有效。
        let gain = unsafe { (obs.obs_data_get_double)(s, c"route_gain_db".as_ptr()) };
        assert!((gain + 6.0206).abs() < 1e-3, "{gain}");
        // SAFETY: with_settings 持有设置引用。
        assert!(!unsafe { (obs.obs_data_get_bool)(s, c"route_limiter".as_ptr()) });
    });
    assert!(props.visible("route_gain_db") && !props.visible("mix_hint"));
    assert!(!props.visible("route_ceiling_db") && !props.visible("route_lfe_db"));
    thread::sleep(Duration::from_millis(800));
    check_level(&one.captured.take(), half);
    drop(props);

    two.captured.take();
    one.update(r#"{"route_gain_db":0.0}"#);
    one.captured.settle("源 1 单独增益", [LEFT, RIGHT]);
    thread::sleep(Duration::from_millis(300));
    check_continuous(&one.captured.take());
    check_level(&two.captured.take(), half);
    assert_eq!(stops(), before);
    wait_until("记录单独的混音", || logged("mix: own settings") > 0);

    std::fs::write(&path, &saved).unwrap();
    one.update(r#"{"route_mode":"device"}"#);
    one.captured.settle("源 1 改回设备设置", half);
    check_level(&two.captured.collect(Duration::from_secs(1)), half);
    check_continuous(&one.captured.take());
    assert_eq!(stops(), before, "改回跟随设备不应重启会话");

    // 无可用会话时读取所选端点，而非属性页仍在观察的旧端点。
    two.hide();
    let props = Props::of(obs, two.source);
    assert_status(&props, "未使用");
    let other_device = TestEndpoint::random().unwrap();
    let other = other_device.id();
    two.update(&format!(r#"{{"device_id":"{}"}}"#, other.mmdevice_id()));
    std::fs::write(&path, "{").unwrap();
    let custom = || {
        assert!(props.change(&two, "route_mode", |s| set_string(
            obs,
            s,
            "route_mode",
            "custom"
        )));
    };
    custom();
    two.with_settings(|s| {
        assert!(
            !has_user_value(obs, s, "route_gain_db"),
            "加载失败不能写入默认混音"
        );
        // SAFETY: with_settings 持有设置引用，立即复制字符串。
        let mode = text(unsafe { (obs.obs_data_get_string)(s, c"route_mode".as_ptr()) });
        assert_eq!(mode, "device");
    });
    assert!(props.visible("mix_error") && props.visible("mix_hint"));
    assert!(!props.visible("route_gain_db"));
    assert!(
        props
            .description("mix_error")
            .contains("无法读取设备混音设置")
    );

    let other_settings = saved
        .replace(&endpoint.to_string(), &other.to_string())
        .replace("-6.0206", "-12.0412");
    std::fs::write(&path, other_settings).unwrap();
    let check_saved = || {
        two.with_settings(|s| {
            // SAFETY: with_settings 持有设置引用。
            let gain = unsafe { (obs.obs_data_get_double)(s, c"route_gain_db".as_ptr()) };
            assert!((gain + 12.0412).abs() < 1e-3, "{gain}");
        });
    };
    custom();
    check_saved();
    assert!(!props.visible("mix_error") && props.visible("route_gain_db"));
    two.update(r#"{"route_mode":"device"}"#);
    std::fs::write(&path, "{").unwrap();
    custom();
    check_saved();
    std::fs::write(&path, &saved).unwrap();
    drop(props);
    drop((one, two));
    drop(host);
}

fn slashes(path: &Path) -> CString {
    cstring(&path.to_string_lossy().replace('\\', "/"))
}

#[test]
fn plugin_in_real_libobs() {
    let Some(dir) = std::env::var_os("WAVESPRIG_OBS_DIR") else {
        eprintln!("跳过：未设置 WAVESPRIG_OBS_DIR（OBS 的 bin\\64bit 目录）");
        return;
    };
    if let Some(appdata) = std::env::var_os(CHILD) {
        run(Path::new(&dir), Path::new(&appdata));
        return;
    }
    let appdata = tempfile::tempdir().unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["plugin_in_real_libobs", "--exact", "--nocapture"])
        .env(CHILD, appdata.path())
        .env("APPDATA", appdata.path())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(240);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("子进程超时");
        }
        thread::sleep(Duration::from_millis(100));
    };
    assert!(status.success(), "子进程失败：{status}");
}

fn run(dir: &Path, appdata: &Path) {
    // libobs 按工作目录查找 ../../data/libobs 中的着色器。
    let dir = std::path::absolute(dir).unwrap();
    let plugin_path = std::path::absolute(
        std::env::var_os("WAVESPRIG_OBS_DLL")
            .expect("请使用 cargo xtask check 构建并测试 OBS 插件"),
    )
    .unwrap();
    std::env::set_current_dir(&dir).unwrap();
    // SAFETY: 图形模块按名称加载，传入 OBS 目录的 NUL 结尾绝对路径。
    assert!(!unsafe { AddDllDirectory(&HSTRING::from(dir.as_os_str())) }.is_null());
    // SAFETY: 以完整路径加载，依赖从 obs.dll 所在目录解析。
    let module = unsafe {
        LoadLibraryExW(
            &HSTRING::from(dir.join("obs.dll").as_os_str()),
            None,
            LOAD_WITH_ALTERED_SEARCH_PATH,
        )
    }
    .unwrap();
    let obs = Obs::load(module);
    let data_dir = tempfile::tempdir().unwrap();

    // SAFETY: 以下按 libobs 的使用约定在本线程初始化、使用并关停 libobs；
    // 所有指针参数都有效，字符串以 NUL 结尾。
    unsafe {
        (obs.base_set_log_handler)(log_handler, ptr::null_mut());
        let baseline = (obs.bnum_allocs)();
        assert!((obs.obs_startup)(
            c"zh-CN".as_ptr(),
            ptr::null(),
            ptr::null_mut()
        ));
        let video = VideoInfo {
            graphics_module: c"libobs-d3d11".as_ptr(),
            fps_num: 30,
            fps_den: 1,
            base_width: 640,
            base_height: 360,
            output_width: 640,
            output_height: 360,
            output_format: 2, // NV12
            adapter: 0,
            gpu_conversion: true,
            colorspace: 2, // 709
            range: 1,      // partial
            scale_type: 2, // bicubic
        };
        assert_eq!(
            (obs.obs_reset_video)(&raw const video),
            0,
            "obs_reset_video 失败"
        );
        assert!((obs.obs_reset_audio)(&AudioInfo {
            samples_per_sec: RATE,
            speakers: 2,
        }));

        let mut plugin = ptr::null_mut();
        eprintln!("插件：{}", plugin_path.display());
        let path = slashes(&plugin_path);
        let data_path = slashes(data_dir.path());
        assert_eq!(
            (obs.obs_open_module)(&raw mut plugin, path.as_ptr(), data_path.as_ptr()),
            0
        );
        assert!((obs.obs_init_module)(plugin));
        let name = CStr::from_ptr((obs.obs_source_get_display_name)(SOURCE_ID.as_ptr()));
        assert_eq!(name, c"WaveSprig 分流音频");

        let props = (obs.obs_get_source_properties)(SOURCE_ID.as_ptr());
        assert!(!props.is_null());
        (obs.obs_properties_destroy)(props);

        startup_failure_recovers(&obs);

        let test = TestEndpoint::random().unwrap();
        let endpoint = test.id();
        let host = Host::start(endpoint, &[[LEFT, RIGHT]]);
        let settings = (obs.obs_data_create)();
        let device = cstring(&endpoint.mmdevice_id());
        (obs.obs_data_set_string)(settings, c"device_id".as_ptr(), device.as_ptr());
        let source = (obs.obs_source_create)(
            SOURCE_ID.as_ptr(),
            c"分流 1".as_ptr(),
            settings,
            ptr::null_mut(),
        );
        assert!(!source.is_null());
        let captured = Captured::new(&obs);
        (obs.obs_source_add_audio_capture_callback)(source, on_audio, captured.param());

        assert!(captured.collect(Duration::from_millis(300)).is_empty());
        {
            let props = Props::of(&obs, source);
            assert!(props.click("refresh", source));
            assert_status(&props, "未使用");
            let items = props.items("device_id");
            assert_eq!(items[0].1, "default");
            let saved = items.last().unwrap();
            assert_eq!(saved.1, endpoint.mmdevice_id());
            assert!(saved.0.contains("未找到"), "{saved:?}");
            assert_eq!(props.items("scope_mode")[0].1, "all");
            assert!(!props.visible("streams") && !props.visible("scope_apps"));
            assert!(props.visible("mix_hint") && !props.visible("route_layout"));
        }

        // 放进输出场景：libobs 立即计入显示与激活，图形线程到下一帧才调用 show/activate。
        // 此时打开的属性页也显示正在接收。
        let scene = (obs.obs_scene_create)(c"测试场景".as_ptr());
        (obs.obs_set_output_source)(0, (obs.obs_scene_get_source)(scene));
        let item = before_next_frame(&obs, || {
            let item = (obs.obs_scene_add)(scene, source);
            assert_status(&Props::of(&obs, source), "正在接收");
            item
        });
        wait_until("接收", || captured.chunks.lock().unwrap().len() > 30);
        thread::sleep(Duration::from_millis(300));
        check_stream(&captured.collect(Duration::from_secs(1)));
        assert_status(&Props::of(&obs, source), "正在接收");

        let second = (obs.obs_source_create)(
            SOURCE_ID.as_ptr(),
            c"分流 2".as_ptr(),
            settings,
            ptr::null_mut(),
        );
        let captured2 = Captured::new(&obs);
        (obs.obs_source_add_audio_capture_callback)(second, on_audio, captured2.param());
        let second_item = (obs.obs_scene_add)(scene, second);
        wait_until("第二个源接收", || {
            captured2.chunks.lock().unwrap().len() > 30
        });
        thread::sleep(Duration::from_millis(300));
        captured.take();
        captured2.take();
        thread::sleep(Duration::from_secs(1));
        check_stream(&captured.take());
        check_stream(&captured2.take());

        assert!((obs.obs_sceneitem_set_visible)(item, false));
        thread::sleep(Duration::from_millis(300));
        assert!(captured.collect(Duration::from_millis(300)).is_empty());
        assert_status(&Props::of(&obs, source), "未使用");
        assert!((obs.obs_sceneitem_set_visible)(item, true));
        assert_status(&Props::of(&obs, source), "正在接收");
        wait_until("重新显示后接收", || {
            captured.chunks.lock().unwrap().len() > 30
        });

        let other = (obs.obs_data_create)();
        let other_device = TestEndpoint::random().unwrap();
        let missing = cstring(&other_device.id().mmdevice_id());
        (obs.obs_data_set_string)(other, c"device_id".as_ptr(), missing.as_ptr());
        (obs.obs_source_update)(source, other);
        thread::sleep(Duration::from_millis(500));
        check_silent(&captured.collect(Duration::from_millis(600)));
        assert_status(&Props::of(&obs, source), "未启用");
        // 源与创建时传入的设置对象共享同一份数据，换回要用新的对象。
        let back = (obs.obs_data_create)();
        (obs.obs_data_set_string)(back, c"device_id".as_ptr(), device.as_ptr());
        (obs.obs_source_update)(source, back);
        (obs.obs_data_release)(back);
        wait_until("换回端点", || {
            captured
                .chunks
                .lock()
                .unwrap()
                .iter()
                .any(|c| mean(&c.left) != 0.0)
        });
        thread::sleep(Duration::from_millis(300));
        check_stream(&captured.collect(Duration::from_secs(1)));
        (obs.obs_data_release)(other);

        for item in [item, second_item] {
            assert!((obs.obs_sceneitem_set_visible)(item, false));
        }
        per_source_scopes(&obs, scene);
        per_source_mix(&obs, scene, appdata);
        for item in [item, second_item] {
            assert!((obs.obs_sceneitem_set_visible)(item, true));
        }
        wait_until("重新显示后接收", || {
            captured.chunks.lock().unwrap().len() > 30
        });

        (obs.obs_set_locale)(c"en-US".as_ptr());
        let english = CStr::from_ptr((obs.obs_source_get_display_name)(SOURCE_ID.as_ptr()));
        assert_eq!(english, c"WaveSprig Tap Audio");
        assert_eq!(name, c"WaveSprig 分流音频");
        {
            let props = Props::of(&obs, source);
            assert_eq!(props.items("device_id")[0].0, "Default playback device");
            let status = props.description("status");
            assert!(status.starts_with("Status: Receiving"), "{status}");
        }
        (obs.obs_set_locale)(c"zh-CN".as_ptr());

        match std::env::var_os("WAVESPRIG_SIMHOST") {
            Some(simhost) => simhost_chain(&obs, scene, Path::new(&simhost)),
            None => {
                eprintln!(
                    "跳过 APO 端到端：未设置 WAVESPRIG_SIMHOST（wavesprig-simhost.exe 路径）"
                );
            }
        }

        let before = stops();
        (obs.obs_source_remove_audio_capture_callback)(source, on_audio, captured.param());
        (obs.obs_sceneitem_remove)(item);
        (obs.obs_source_release)(source);
        wait_until("删除的源停止接收", || stops() > before);
        let last_props = Props::of(&obs, second);
        (obs.obs_source_remove_audio_capture_callback)(second, on_audio, captured2.param());
        (obs.obs_source_release)(second);
        (obs.obs_data_release)(settings);

        let started = Instant::now();
        let before = stops();
        (obs.obs_set_output_source)(0, ptr::null_mut());
        // 场景属于主画布，前端退出时先移除再释放。
        (obs.obs_source_remove)((obs.obs_scene_get_source)(scene));
        (obs.obs_scene_release)(scene);
        wait_until("退出时销毁的源停止接收", || stops() > before);
        // 最后一个页面观察者交给释放线程后立即卸载，不能遗留后台任务。
        drop(last_props);
        (obs.obs_shutdown)();
        assert!(started.elapsed() < Duration::from_secs(5));
        drop(host);
        assert_eq!((obs.bnum_allocs)(), baseline, "libobs 报告内存泄漏");
    }
    let log = LOG.lock().unwrap();
    let lines: Vec<_> = log
        .iter()
        .map(|(_, line)| line)
        .filter(|line| line.starts_with("[wavesprig]"))
        .collect();
    eprintln!("插件日志 {} 行：{lines:#?}", lines.len());
    assert!(lines.iter().any(|l| l.contains("loaded, version")));
    assert!(lines.iter().any(|l| l.contains("status: receiving")));
    assert!(lines.len() < 120, "日志过多");
    let warnings: Vec<_> = log
        .iter()
        .filter(|(level, line)| {
            *level <= 200
                && line.contains("wavesprig")
                && !(*level == 100
                    && line.starts_with("[wavesprig]")
                    && line.ends_with(START_FAILURE))
        })
        .collect();
    assert!(warnings.is_empty(), "{warnings:#?}");
}
