//! 属性集持有 Page，全部回调都在 OBS 界面线程运行。
//! OBS 先更新源再通知属性变更，回调写入设置后须再次调用 update。

use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr;
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use i18n_embed_fl::fl;
use wavesprig_core::{App, EndpointId, StreamKey};
use wavesprig_identify::{CaptureMode, CaptureRule, Decision, decide};
use wavesprig_session::{
    CaptureState, ConfirmError, EndpointChoice, ObservedStream, Observer, RunningApp,
};
use wavesprig_settings::{
    CEILING_DB_RANGE, FOLD_GAIN_DB_RANGE, LATENCY_MS_RANGE, OUTPUT_GAIN_DB_RANGE, RouteSettings,
};
use wavesprig_shm::{qpc_frequency, qpc_now};
use wavesprig_win::{Endpoints, port_error};

use crate::data::{Data, WeakSource, owned};
use crate::ffi::{self, ObsData, ObsProperties, ObsProperty};
use crate::scene::{self, Value};
use crate::source::{Instance, Shared};
use crate::status::Status;
use crate::text::{self, Item, Severity, Texts};
use crate::{cstring, guard, log};

const STATUS: &str = "status";
const REFRESH: &str = "refresh";
const SCOPE_GROUP: &str = "scope";
// 应用和确认下拉框只借用设置显示选择，用完清除用户值，不写入场景。
const RUNNING: &str = "scope_running";
const ADD: &str = "scope_add";
const RULE_NOTE: &str = "scope_rule_note";
const PICK_NOTE: &str = "scope_pick_note";
const STREAMS_GROUP: &str = "streams";
const STREAMS_NOTE: &str = "streams_note";
const CONFIRM_ERROR: &str = "streams_error";
const MIX_GROUP: &str = "mix";
const MIX_HINT: &str = "mix_hint";
const MIX_ERROR: &str = "mix_error";
const FOLD_NOTE: &str = "fold_note";

// 首份快照、确认和会话状态共用每次回调的等待上限，超时显示当前状态。
const SETTLE: Duration = Duration::from_millis(300);
const POLL: Duration = Duration::from_millis(5);

fn settle_deadline() -> Instant {
    Instant::now() + SETTLE
}

fn wait_until(deadline: Instant, mut done: impl FnMut() -> bool) {
    while !done() && Instant::now() < deadline {
        thread::sleep(POLL);
    }
}

struct Page {
    texts: &'static Texts,
    shared: Option<Arc<Shared>>,
    source: Option<WeakSource>,
    state: RefCell<State>,
}

#[derive(Default)]
struct State {
    default_endpoint: Option<EndpointId>,
    observer: Option<Observer>,
    streams: Vec<StreamKey>,
    ordered_for: Option<CaptureRule>,
    confirm_error: Option<String>,
    route_error: Option<String>,
}

impl Drop for Page {
    fn drop(&mut self) {
        if let Some(observer) = self.state.get_mut().observer.take() {
            retire(observer);
        }
    }
}

struct ReleaseWorker {
    sender: mpsc::Sender<Observer>,
    thread: JoinHandle<()>,
}

static RELEASE: Mutex<Option<ReleaseWorker>> = Mutex::new(None);

pub(crate) fn start_release_worker() -> std::io::Result<()> {
    let mut worker = RELEASE.lock().unwrap_or_else(PoisonError::into_inner);
    if worker.is_some() {
        return Ok(());
    }
    let (sender, receiver) = mpsc::channel();
    let thread = thread::Builder::new()
        .name("wavesprig-obs-release".into())
        .spawn(move || {
            for observer in receiver {
                guard((), || drop(observer));
            }
        })?;
    *worker = Some(ReleaseWorker { sender, thread });
    Ok(())
}

// 模块须在源和属性页销毁后卸载；关闭队列后排空，等待时不持锁。
pub(crate) fn stop_release_worker() {
    let worker = RELEASE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    if let Some(ReleaseWorker { sender, thread }) = worker {
        drop(sender);
        let _ = thread.join();
    }
}

// 释放最后一个观察者会等线程退出，界面只入队，卸载负责收尾。
fn retire(observer: Observer) {
    let sender = RELEASE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .map(|worker| worker.sender.clone());
    if let Some(sender) = sender {
        let _ = sender.send(observer);
    }
}

pub(crate) fn build(instance: Option<&Instance>) -> *mut ObsProperties {
    let page = Box::new(Page {
        texts: text::current(),
        shared: instance.map(|i| Arc::clone(&i.shared)),
        // SAFETY: 实例存在时源有效。
        source: instance.and_then(|i| unsafe { WeakSource::new(i.source.get()) }),
        state: RefCell::default(),
    });
    // SAFETY: 新建的属性集；页面随它销毁。
    unsafe {
        let props = ffi::obs_properties_create();
        page.add_controls(props);
        page.reload(props, settle_deadline());
        ffi::obs_properties_set_param(props, Box::into_raw(page).cast(), Some(drop_page));
        props
    }
}

unsafe extern "C" fn drop_page(param: *mut c_void) {
    guard((), || {
        // SAFETY: 参数由 `build` 的 Box::into_raw 得到，libobs 只销毁一次。
        drop(unsafe { Box::from_raw(param.cast::<Page>()) });
    });
}

/// # Safety
///
/// `props` 是 `build` 创建的属性集（回调收到的总是顶层属性集）。
unsafe fn page<'a>(props: *mut ObsProperties) -> Option<&'a Page> {
    // SAFETY: 回调收到顶层属性集，参数指向随属性集销毁的 Page。
    unsafe { ffi::obs_properties_get_param(props).cast::<Page>().as_ref() }
}

/// 按名称查找，包括各组。
///
/// 本函数和以下辅助函数的 `props` 都必须是有效的属性集；找不到的属性（空指针）由 libobs 忽略。
fn property(props: *mut ObsProperties, name: &str) -> *mut ObsProperty {
    // SAFETY: 属性集在本次回调期间有效，名称以 NUL 结尾。
    unsafe { ffi::obs_properties_get(props, cstring(name).as_ptr()) }
}

fn show(props: *mut ObsProperties, name: &str, visible: bool) {
    // SAFETY: 属性属于当前属性集，libobs 忽略空指针。
    unsafe { ffi::obs_property_set_visible(property(props, name), visible) };
}

fn describe(props: *mut ObsProperties, name: &str, text: &str) {
    // SAFETY: 属性属于当前属性集，libobs 复制说明文字。
    unsafe { ffi::obs_property_set_description(property(props, name), cstring(text).as_ptr()) };
}

fn fill_list(list: *mut ObsProperty, items: &[Item]) {
    // SAFETY: `list` 为空或是有效的列表属性；libobs 复制字符串。
    unsafe {
        ffi::obs_property_list_clear(list);
        for (label, value) in items {
            ffi::obs_property_list_add_string(
                list,
                cstring(label.as_str()).as_ptr(),
                cstring(value.as_str()).as_ptr(),
            );
        }
    }
}

fn add_list(
    props: *mut ObsProperties,
    name: &str,
    label: &str,
    items: &[Item],
) -> *mut ObsProperty {
    // SAFETY: 属性集有效，libobs 在调用内复制名称与标签。
    let list = unsafe {
        ffi::obs_properties_add_list(
            props,
            cstring(name).as_ptr(),
            cstring(label).as_ptr(),
            ffi::OBS_COMBO_TYPE_LIST,
            ffi::OBS_COMBO_FORMAT_STRING,
        )
    };
    fill_list(list, items);
    list
}

fn add_info(props: *mut ObsProperties, name: &str, text: &str) -> *mut ObsProperty {
    // SAFETY: 当前属性集持有新建的文本属性。
    unsafe {
        let info = ffi::obs_properties_add_text(
            props,
            cstring(name).as_ptr(),
            cstring(text).as_ptr(),
            ffi::OBS_TEXT_INFO,
        );
        ffi::obs_property_text_set_info_word_wrap(info, true);
        info
    }
}

fn add_bool(props: *mut ObsProperties, name: &str, label: &str) -> *mut ObsProperty {
    // SAFETY: 属性集有效，libobs 在调用内复制名称与标签。
    unsafe { ffi::obs_properties_add_bool(props, cstring(name).as_ptr(), cstring(label).as_ptr()) }
}

fn add_button(
    props: *mut ObsProperties,
    name: &str,
    label: &str,
    clicked: ffi::ClickedFn,
) -> *mut ObsProperty {
    // SAFETY: 属性集有效；回调从属性集取页面，不使用私有数据。
    unsafe {
        ffi::obs_properties_add_button2(
            props,
            cstring(name).as_ptr(),
            cstring(label).as_ptr(),
            clicked,
            ptr::null_mut(),
        )
    }
}

fn add_db(
    props: *mut ObsProperties,
    name: &str,
    label: &str,
    range: &std::ops::RangeInclusive<f32>,
) {
    // SAFETY: 当前属性集持有新建的滑块。
    unsafe {
        let slider = ffi::obs_properties_add_float_slider(
            props,
            cstring(name).as_ptr(),
            cstring(label).as_ptr(),
            (*range.start()).into(),
            (*range.end()).into(),
            0.5,
        );
        ffi::obs_property_float_set_suffix(slider, c" dB".as_ptr());
    }
}

fn on_modified(property: *mut ObsProperty, callback: ffi::ModifiedFn) {
    // SAFETY: `property` 为空或是有效的属性。
    unsafe { ffi::obs_property_set_modified_callback(property, callback) };
}

fn add_group(props: *mut ObsProperties, name: &str, label: &str) -> *mut ObsProperties {
    // SAFETY: 将新建的组内容交给父属性集持有。
    unsafe {
        let content = ffi::obs_properties_create();
        ffi::obs_properties_add_group(
            props,
            cstring(name).as_ptr(),
            cstring(label).as_ptr(),
            ffi::OBS_GROUP_NORMAL,
            content,
        );
        content
    }
}

// 已确认的流也要保留更正入口，即使它还没出过声。
fn has_confirm_entry(stream: &ObservedStream) -> bool {
    stream.open && (stream.audible || stream.attribution.user_confirmed().is_some())
}

fn is_pending(rule: &CaptureRule, stream: &ObservedStream) -> bool {
    decide(rule, &stream.attribution) == Some(Decision::Undecided)
}

impl Page {
    fn add_controls(&self, props: *mut ObsProperties) {
        let l = &self.texts.loader;
        let device = add_list(props, scene::DEVICE, &fl!(l, "device-label"), &[]);
        on_modified(device, device_modified);
        add_info(props, STATUS, "");
        add_button(props, REFRESH, &fl!(l, "refresh"), refresh_clicked);

        let scope = add_group(props, SCOPE_GROUP, &fl!(l, "scope-group"));
        let mode = add_list(scope, scene::SCOPE_MODE, &fl!(l, "scope-mode"), &[]);
        on_modified(mode, sync_modified);
        // SAFETY: 组内容有效；可编辑列表不用文件过滤与默认路径。
        let apps = unsafe {
            ffi::obs_properties_add_editable_list(
                scope,
                cstring(scene::SCOPE_APPS).as_ptr(),
                cstring(fl!(l, "scope-apps")).as_ptr(),
                ffi::OBS_EDITABLE_LIST_TYPE_STRINGS,
                ptr::null(),
                ptr::null(),
            )
        };
        on_modified(apps, sync_modified);
        add_list(scope, RUNNING, &fl!(l, "scope-running"), &[]);
        add_button(scope, ADD, &fl!(l, "scope-add"), add_clicked);
        let guesses = add_bool(scope, scene::SCOPE_GUESSES, &fl!(l, "scope-guesses"));
        on_modified(guesses, sync_modified);
        add_info(scope, RULE_NOTE, &fl!(l, "scope-rule-note"));
        add_info(scope, PICK_NOTE, &fl!(l, "scope-pick-note"));

        let streams = add_group(props, STREAMS_GROUP, "");
        let error = add_info(streams, CONFIRM_ERROR, "");
        // SAFETY: 刚添加的属性。
        unsafe { ffi::obs_property_text_set_info_type(error, ffi::OBS_TEXT_INFO_WARNING) };
        add_info(streams, STREAMS_NOTE, "");

        let mix = add_group(props, MIX_GROUP, &fl!(l, "mix-group"));
        let route_mode = add_list(
            mix,
            scene::ROUTE_MODE,
            &fl!(l, "route-mode"),
            &self.texts.route_mode_items(),
        );
        on_modified(route_mode, sync_modified);
        add_info(mix, MIX_HINT, &fl!(l, "mix-hint"));
        let error = add_info(mix, MIX_ERROR, "");
        // SAFETY: 刚添加的属性。
        unsafe { ffi::obs_property_text_set_info_type(error, ffi::OBS_TEXT_INFO_WARNING) };
        add_list(
            mix,
            scene::ROUTE_LAYOUT,
            &fl!(l, "output-layout"),
            &self.texts.layout_items(),
        );
        add_db(
            mix,
            scene::ROUTE_CENTER,
            &fl!(l, "center-fold"),
            &FOLD_GAIN_DB_RANGE,
        );
        add_db(
            mix,
            scene::ROUTE_SURROUND,
            &fl!(l, "surround-fold"),
            &FOLD_GAIN_DB_RANGE,
        );
        let lfe = add_bool(mix, scene::ROUTE_LFE_FOLD, &fl!(l, "lfe-fold"));
        on_modified(lfe, sync_modified);
        add_db(
            mix,
            scene::ROUTE_LFE,
            &fl!(l, "lfe-gain"),
            &FOLD_GAIN_DB_RANGE,
        );
        add_info(mix, FOLD_NOTE, &fl!(l, "fold-note"));
        add_db(
            mix,
            scene::ROUTE_GAIN,
            &fl!(l, "output-gain"),
            &OUTPUT_GAIN_DB_RANGE,
        );
        let limiter = add_bool(mix, scene::ROUTE_LIMITER, &fl!(l, "limiter"));
        on_modified(limiter, sync_modified);
        add_db(
            mix,
            scene::ROUTE_CEILING,
            &fl!(l, "ceiling"),
            &CEILING_DB_RANGE,
        );
        // SAFETY: 组内容有效。
        unsafe {
            let latency = ffi::obs_properties_add_int_slider(
                mix,
                cstring(scene::ROUTE_LATENCY).as_ptr(),
                cstring(fl!(l, "latency")).as_ptr(),
                *LATENCY_MS_RANGE.start() as i32,
                *LATENCY_MS_RANGE.end() as i32,
                1,
            );
            ffi::obs_property_int_set_suffix(latency, c" ms".as_ptr());
        }
        add_list(
            mix,
            scene::ROUTE_FOLLOW_VOLUME,
            &fl!(l, "volume-follow"),
            &self.texts.volume_follow_items(),
        );
    }

    fn settings(&self) -> Option<crate::data::Settings> {
        self.source.as_ref()?.get()?.settings()
    }

    fn observer(&self) -> Option<Observer> {
        self.state.borrow().observer.clone()
    }

    fn status(&self, deadline: Instant) -> Status {
        let Some((shared, source)) = self
            .shared
            .as_ref()
            .zip(self.source.as_ref().and_then(WeakSource::get))
        else {
            return Status::Idle;
        };
        let used = source.used();
        let mut status = Status::Starting;
        wait_until(deadline, || {
            status = shared.status(used);
            status.settled()
        });
        status
    }

    fn default_endpoint(&self, status: &Status) -> Option<EndpointId> {
        status
            .session()
            .and_then(|s| s.endpoint)
            .or_else(|| self.state.borrow().default_endpoint)
    }

    // 没有实例的属性页不观察端点。
    fn resolve(&self, device: &str, deadline: Instant) -> Option<EndpointId> {
        self.shared.as_ref()?;
        match scene::parse_device(device) {
            EndpointChoice::Fixed(id) => Some(id),
            EndpointChoice::Default => self.default_endpoint(&self.status(deadline)),
        }
    }

    fn reload(&self, props: *mut ObsProperties, deadline: Instant) {
        let settings = self.settings();
        let settings = settings.as_ref().map(crate::data::Settings::data);
        let endpoints = Endpoints::new().and_then(|e| e.list()).unwrap_or_else(|e| {
            log(
                ffi::LOG_WARNING,
                &port_error("list playback devices", &e).to_string(),
            );
            Vec::new()
        });
        let saved = settings.map_or_else(
            || scene::DEFAULT_DEVICE.to_owned(),
            |d| d.string(scene::DEVICE),
        );
        fill_list(
            property(props, scene::DEVICE),
            &self.texts.device_items(&endpoints, &saved),
        );
        self.state.borrow_mut().default_endpoint =
            endpoints.iter().find(|e| e.is_default).map(|e| e.id);
        let endpoint = self.resolve(&saved, deadline);
        self.watch(endpoint, deadline);
        if let Some(settings) = settings {
            self.tidy(settings);
        }
        self.state.borrow_mut().ordered_for = None;
        self.sync(props, settings, deadline);
    }

    fn watch(&self, endpoint: Option<EndpointId>, deadline: Instant) {
        let current = self.observer().map(|o| o.endpoint());
        if current == endpoint {
            return;
        }
        let observer = endpoint.map(Observer::acquire);
        if let Some(observer) = &observer {
            wait_until(deadline, || observer.snapshot().at.ticks() != 0);
        }
        let old = std::mem::replace(&mut self.state.borrow_mut().observer, observer);
        if let Some(old) = old {
            retire(old);
        }
    }

    // 看不到宿主时流列表可能不完整，不能据此删除勾选。
    fn tidy(&self, settings: Data) {
        let keys = settings.keys();
        for key in keys.iter().filter(|k| scene::is_confirm_name(k)) {
            settings.erase(key);
        }
        settings.unset_user_value(RUNNING);
        let Some(observation) = self
            .observer()
            .map(|o| o.snapshot())
            .filter(|o| o.host.is_some())
        else {
            return;
        };
        let live: Vec<_> = observation
            .streams
            .iter()
            .filter(|s| s.open)
            .map(|s| s.key)
            .collect();
        for name in keys {
            if scene::is_stream_name(&name)
                && scene::stale_stream(&name, settings.flag(&name), &live)
            {
                settings.erase(&name);
            }
        }
    }

    fn add_streams(
        &self,
        props: *mut ObsProperties,
        streams: &[ObservedStream],
        rule: &CaptureRule,
    ) {
        // SAFETY: 组和内容随属性集销毁。
        let content = unsafe { ffi::obs_property_group_content(property(props, STREAMS_GROUP)) };
        let old = std::mem::take(&mut self.state.borrow_mut().streams);
        for key in old {
            // SAFETY: 组内容有效。
            unsafe {
                ffi::obs_properties_remove_by_name(
                    content,
                    cstring(scene::stream_name(key)).as_ptr(),
                );
                ffi::obs_properties_remove_by_name(
                    content,
                    cstring(scene::confirm_name(key)).as_ptr(),
                );
            }
        }
        let mut streams: Vec<_> = streams.iter().filter(|s| s.open).collect();
        streams.sort_by_key(|s| !is_pending(rule, s));
        // 由 sync 统一填入标签、选项和当前值。
        for stream in &streams {
            add_bool(content, &scene::stream_name(stream.key), "");
            let list = add_list(content, &scene::confirm_name(stream.key), "", &[]);
            on_modified(list, confirm_modified);
        }
        let mut state = self.state.borrow_mut();
        state.streams = streams.into_iter().map(|s| s.key).collect();
        state.ordered_for = Some(rule.clone());
    }

    fn stream_label(&self, stream: &ObservedStream) -> String {
        let age = qpc_now()
            .saturating_sub(stream.key.opened)
            .as_duration(qpc_frequency());
        self.texts.stream_label(
            stream.attribution.status(),
            stream.format,
            stream.receiving,
            age,
        )
    }

    // 设备上的会话尚未出现时，仍可确认为名单里的应用。
    fn confirm_items(
        &self,
        stream: &ObservedStream,
        running: &[RunningApp],
        rule: &CaptureRule,
    ) -> Vec<Item> {
        let attribution = &stream.attribution;
        self.texts.confirm_items(
            attribution.candidates(),
            attribution.guess(),
            attribution.user_confirmed(),
            running.iter().map(|a| &a.app).chain(&rule.apps),
        )
    }

    fn sync(&self, props: *mut ObsProperties, settings: Option<Data>, deadline: Instant) {
        let raw = settings.map_or_default(Data::raw);
        let config = scene::parse(&raw);
        let mode = raw.mode();
        let listed = matches!(mode, Some(CaptureMode::Include | CaptureMode::Exclude));
        let picking = mode == Some(CaptureMode::PerStream);
        let l = &self.texts.loader;
        let observation = self.observer().map(|o| o.snapshot());
        if self.state.borrow().ordered_for.as_ref() != Some(&config.rule) {
            let streams = observation.as_ref().map_or_default(|o| &o.streams[..]);
            self.add_streams(props, streams, &config.rule);
        }
        let state = self.state.borrow();

        fill_list(
            property(props, scene::SCOPE_MODE),
            &self.texts.mode_items(raw.mode.as_deref()),
        );
        let running = observation.as_ref().map_or_default(|o| &o.apps[..]);
        fill_list(
            property(props, RUNNING),
            &self.texts.running_items(running, &config.rule.apps),
        );
        for name in [
            scene::SCOPE_APPS,
            RUNNING,
            ADD,
            scene::SCOPE_GUESSES,
            RULE_NOTE,
        ] {
            show(props, name, listed);
        }
        show(props, PICK_NOTE, picking);

        show(props, STREAMS_GROUP, listed || picking);
        describe(
            props,
            STREAMS_GROUP,
            &if picking {
                fl!(l, "streams-pick")
            } else {
                fl!(l, "streams-confirm")
            },
        );
        let (mut shown, mut pending) = (false, false);
        for &key in &state.streams {
            let pick_name = scene::stream_name(key);
            let confirm_name = scene::confirm_name(key);
            let stream = observation.as_ref().and_then(|o| o.stream(key));
            if let Some(stream) = stream {
                let label = self.stream_label(stream);
                describe(props, &pick_name, &label);
                describe(props, &confirm_name, &label);
                // 确认可能来自其他进程：下拉框显示的值须总在列表中，否则 OBS 会改选第一项（撤销确认）。
                if let Some(settings) = settings {
                    let confirmed = stream.attribution.user_confirmed();
                    settings.set_default(
                        &confirm_name,
                        &Value::Text(confirmed.map_or_default(ToString::to_string)),
                    );
                }
                fill_list(
                    property(props, &confirm_name),
                    &self.confirm_items(stream, running, &config.rule),
                );
            }
            let confirm = listed && stream.is_some_and(has_confirm_entry);
            show(props, &pick_name, picking);
            show(props, &confirm_name, confirm);
            shown |= picking || confirm;
            pending |= confirm && stream.is_some_and(|s| is_pending(&config.rule, s));
        }
        let note = if state.streams.is_empty() {
            Some(fl!(l, "streams-none"))
        } else if !shown {
            Some(fl!(l, "streams-silent"))
        } else if listed && !pending {
            Some(fl!(l, "streams-settled"))
        } else {
            None
        };
        show(props, STREAMS_NOTE, note.is_some());
        describe(props, STREAMS_NOTE, note.as_deref().unwrap_or_default());
        let error = state.confirm_error.as_deref().filter(|_| listed);
        show(props, CONFIRM_ERROR, error.is_some());
        describe(props, CONFIRM_ERROR, error.unwrap_or_default());

        let custom = raw.route_mode.as_deref() == Some(scene::ROUTE_CUSTOM);
        show(props, MIX_HINT, !custom);
        show(props, MIX_ERROR, state.route_error.is_some());
        describe(
            props,
            MIX_ERROR,
            state.route_error.as_deref().unwrap_or_default(),
        );
        show(props, FOLD_NOTE, custom);
        for (key, _) in scene::route_values(&RouteSettings::default()) {
            let visible = match key {
                scene::ROUTE_LFE => settings.is_some_and(|d| d.flag(scene::ROUTE_LFE_FOLD)),
                scene::ROUTE_CEILING => settings.is_some_and(|d| d.flag(scene::ROUTE_LIMITER)),
                _ => true,
            };
            show(props, key, custom && visible);
        }

        let status = self.status(deadline);
        let (text, severity) = self.texts.status(&status, config.problem.as_ref());
        describe(props, STATUS, &text);
        // SAFETY: 状态栏为本属性集的文本属性。
        unsafe {
            ffi::obs_property_text_set_info_type(
                property(props, STATUS),
                match severity {
                    Severity::Normal => ffi::OBS_TEXT_INFO_NORMAL,
                    Severity::Warning => ffi::OBS_TEXT_INFO_WARNING,
                    Severity::Error => ffi::OBS_TEXT_INFO_ERROR,
                },
            );
        }
    }

    fn device_changed(&self, props: *mut ObsProperties, settings: Data) -> bool {
        let deadline = settle_deadline();
        let endpoint = self.resolve(&settings.string(scene::DEVICE), deadline);
        if self.observer().map(|o| o.endpoint()) == endpoint {
            return false;
        }
        self.reload(props, deadline);
        true
    }

    // 首次切换到单独设置时沿用设备当前的混音值。
    fn fill_route(&self, settings: Data, deadline: Instant) {
        let Some(source) = self.source.as_ref().and_then(WeakSource::get) else {
            return;
        };
        self.state.borrow_mut().route_error = None;
        let raw = settings.raw();
        if raw.route_mode.as_deref() != Some(scene::ROUTE_CUSTOM) || !raw.route.is_empty() {
            return;
        }
        let status = self.status(deadline);
        let device = scene::parse_device(&settings.string(scene::DEVICE));
        // 文件损坏时会话仍持有上次有效值；不能用重新加载得到的默认值覆盖它。
        let live = status.session().filter(|s| {
            !s.pending
                && !s.capture.stalled
                && s.capture.state == CaptureState::Running
                && s.endpoint.is_some_and(|id| match device {
                    EndpointChoice::Fixed(selected) => selected == id,
                    EndpointChoice::Default => true,
                })
        });
        let route = (|| -> Result<RouteSettings, String> {
            if let Some(status) = live {
                return Ok(status.route);
            }
            // 页面打开后默认设备可能已改变，缓存仅用于展示，不能写进场景。
            let id = match device {
                EndpointChoice::Fixed(id) => id,
                EndpointChoice::Default => Endpoints::new()
                    .and_then(|e| e.default_endpoint())
                    .map_err(|e| port_error("query the default playback device", &e).to_string())?
                    .ok_or_else(|| fl!(self.texts.loader, "mix-no-device"))?,
            };
            let path = wavesprig_settings::default_path()
                .ok_or_else(|| fl!(self.texts.loader, "mix-no-settings-path"))?;
            wavesprig_settings::Settings::load(&path)
                .map(|settings| settings.route(id))
                .map_err(|e| e.to_string())
        })();
        let route = match route {
            Ok(route) => route,
            Err(error) => {
                self.state.borrow_mut().route_error =
                    Some(fl!(self.texts.loader, "mix-load-error", error = error));
                settings.set(
                    scene::ROUTE_MODE,
                    &Value::Text(scene::ROUTE_FOLLOW.to_owned()),
                );
                source.update();
                return;
            }
        };
        for (key, value) in scene::route_values(&route) {
            settings.set(key, &value);
        }
        source.update();
    }

    fn confirm(&self, props: *mut ObsProperties, settings: Data, key: StreamKey, value: &str) {
        let Ok(app) = (!value.is_empty())
            .then(|| value.parse::<App>())
            .transpose()
        else {
            return;
        };
        let Some(observer) = self.observer() else {
            return;
        };
        let deadline = settle_deadline();
        let result = observer.confirm(key, app.clone());
        // 没能保存时也已在本进程生效。
        if !matches!(result, Err(ConfirmError::NoStream(_))) {
            wait_until(deadline, || {
                observer
                    .snapshot()
                    .stream(key)
                    .is_none_or(|s| s.attribution.user_confirmed() == app.as_ref())
            });
        }
        settings.set_default(&scene::confirm_name(key), &Value::Text(value.to_owned()));
        self.state.borrow_mut().confirm_error =
            result.err().map(|e| self.texts.messages.confirm_error(&e));
        self.sync(props, Some(settings), deadline);
    }

    fn add_app(&self, props: *mut ObsProperties) -> bool {
        let Some(source) = self.source.as_ref().and_then(WeakSource::get) else {
            return false;
        };
        let Some(settings) = source.settings() else {
            return false;
        };
        let data = settings.data();
        let chosen = data.string(RUNNING);
        data.unset_user_value(RUNNING);
        let entries = data.list(scene::SCOPE_APPS).unwrap_or_default();
        if let Some(app) = scene::app_to_add(&entries, &chosen) {
            data.push(scene::SCOPE_APPS, &app);
            source.update();
        }
        self.sync(props, Some(data), settle_deadline());
        true
    }
}

unsafe extern "C" fn device_modified(
    props: *mut ObsProperties,
    _property: *mut ObsProperty,
    settings: *mut ObsData,
) -> bool {
    guard(false, || {
        // SAFETY: libobs 传入本页的属性集与有效的设置对象。
        let (Some(page), Some(settings)) = (unsafe { page(props) }, unsafe { Data::new(settings) })
        else {
            return false;
        };
        page.device_changed(props, settings)
    })
}

unsafe extern "C" fn sync_modified(
    props: *mut ObsProperties,
    modified: *mut ObsProperty,
    settings: *mut ObsData,
) -> bool {
    guard(false, || {
        // SAFETY: 这三个对象在本次属性修改回调期间有效。
        let (Some(page), Some(settings)) = (unsafe { page(props) }, unsafe { Data::new(settings) })
        else {
            return false;
        };
        let deadline = settle_deadline();
        // SAFETY: 回调期间属性持有名称，立即复制。
        if unsafe { owned(ffi::obs_property_name(modified)) } == scene::ROUTE_MODE {
            page.fill_route(settings, deadline);
        }
        page.sync(props, Some(settings), deadline);
        true
    })
}

/// 加载属性页时 OBS 也会调用：此时没有用户值，什么也不做。
unsafe extern "C" fn confirm_modified(
    props: *mut ObsProperties,
    property: *mut ObsProperty,
    settings: *mut ObsData,
) -> bool {
    guard(false, || {
        // SAFETY: 属性集与设置在修改回调期间有效。
        let (Some(page), Some(settings)) = (unsafe { page(props) }, unsafe { Data::new(settings) })
        else {
            return false;
        };
        // SAFETY: libobs 传入有效的属性。
        let name = unsafe { owned(ffi::obs_property_name(property)) };
        let Some(key) = scene::confirmed_stream_of(&name) else {
            return false;
        };
        if !settings.has_user_value(&name) {
            return false;
        }
        let value = settings.string(&name);
        settings.unset_user_value(&name);
        page.confirm(props, settings, key, &value);
        true
    })
}

unsafe extern "C" fn refresh_clicked(
    props: *mut ObsProperties,
    _property: *mut ObsProperty,
    _data: *mut c_void,
) -> bool {
    guard(false, || {
        // SAFETY: libobs 传入本页的顶层属性集。
        let Some(page) = (unsafe { page(props) }) else {
            return false;
        };
        if let Some(shared) = &page.shared {
            shared.retry();
        }
        page.reload(props, settle_deadline());
        true
    })
}

unsafe extern "C" fn add_clicked(
    props: *mut ObsProperties,
    _property: *mut ObsProperty,
    _data: *mut c_void,
) -> bool {
    guard(false, || {
        // SAFETY: libobs 传入本页的顶层属性集。
        unsafe { page(props) }.is_some_and(|page| page.add_app(props))
    })
}
