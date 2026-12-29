//! obs_data 没有内部锁，只在当前回调线程上读写，不跨线程保存。

use std::ffi::{CStr, c_char};
use std::ptr::NonNull;

use wavesprig_settings::RouteSettings;

use crate::cstring;
use crate::ffi::{self, ObsData, ObsSource, ObsWeakSource};
use crate::scene::{self, Raw, Value};

/// # Safety
///
/// `text` 为空或是以 NUL 结尾的字符串。
pub(super) unsafe fn owned(text: *const c_char) -> String {
    if text.is_null() {
        return String::new();
    }
    // SAFETY: 已排除空指针，宿主字符串以 NUL 结尾，立即复制。
    unsafe { CStr::from_ptr(text) }
        .to_string_lossy()
        .into_owned()
}

/// 对一个设置对象的借用。调用方保证对象在借用期间有效，且只在当前线程使用。
#[derive(Clone, Copy)]
pub(crate) struct Data(NonNull<ObsData>);

impl Data {
    /// # Safety
    ///
    /// `data` 为空，或是在返回值使用期间一直有效的设置对象。
    pub(crate) unsafe fn new(data: *mut ObsData) -> Option<Self> {
        NonNull::new(data).map(Self)
    }

    fn ptr(self) -> *mut ObsData {
        self.0.as_ptr()
    }

    pub(crate) fn has_user_value(self, key: &str) -> bool {
        // SAFETY: 设置对象有效，键以 NUL 结尾。
        unsafe { ffi::obs_data_has_user_value(self.ptr(), cstring(key).as_ptr()) }
    }

    pub(crate) fn string(self, key: &str) -> String {
        // SAFETY: 字符串由设置对象持有，在借用结束前复制。
        unsafe { owned(ffi::obs_data_get_string(self.ptr(), cstring(key).as_ptr())) }
    }

    pub(crate) fn flag(self, key: &str) -> bool {
        // SAFETY: 设置对象有效，键以 NUL 结尾。
        unsafe { ffi::obs_data_get_bool(self.ptr(), cstring(key).as_ptr()) }
    }

    fn user<T>(self, key: &str, read: impl FnOnce(&str) -> T) -> Option<T> {
        self.has_user_value(key).then(|| read(key))
    }

    /// 按 `like` 的类型取值。
    fn value(self, key: &str, like: &Value) -> Value {
        let key = cstring(key);
        let (data, key) = (self.ptr(), key.as_ptr());
        // SAFETY: 设置对象和键在读取期间有效。
        unsafe {
            match like {
                Value::Text(_) => Value::Text(owned(ffi::obs_data_get_string(data, key))),
                Value::Number(_) => Value::Number(ffi::obs_data_get_double(data, key)),
                Value::Integer(_) => Value::Integer(ffi::obs_data_get_int(data, key)),
                Value::Flag(_) => Value::Flag(ffi::obs_data_get_bool(data, key)),
            }
        }
    }

    pub(crate) fn set(self, key: &str, value: &Value) {
        let key = cstring(key);
        let (data, key) = (self.ptr(), key.as_ptr());
        // SAFETY: 设置对象有效，libobs 在调用内复制字符串。
        unsafe {
            match value {
                Value::Text(v) => ffi::obs_data_set_string(data, key, cstring(v.as_str()).as_ptr()),
                Value::Number(v) => ffi::obs_data_set_double(data, key, *v),
                Value::Integer(v) => ffi::obs_data_set_int(data, key, *v),
                Value::Flag(v) => ffi::obs_data_set_bool(data, key, *v),
            }
        }
    }

    pub(crate) fn set_default(self, key: &str, value: &Value) {
        let key = cstring(key);
        let (data, key) = (self.ptr(), key.as_ptr());
        // SAFETY: 设置对象有效，libobs 在调用内复制字符串。
        unsafe {
            match value {
                Value::Text(v) => {
                    ffi::obs_data_set_default_string(data, key, cstring(v.as_str()).as_ptr());
                }
                Value::Number(v) => ffi::obs_data_set_default_double(data, key, *v),
                Value::Integer(v) => ffi::obs_data_set_default_int(data, key, *v),
                Value::Flag(v) => ffi::obs_data_set_default_bool(data, key, *v),
            }
        }
    }

    pub(crate) fn unset_user_value(self, key: &str) {
        // SAFETY: 设置对象和键在调用期间有效。
        unsafe { ffi::obs_data_unset_user_value(self.ptr(), cstring(key).as_ptr()) };
    }

    /// 删除整项（用户值与默认值）。
    pub(crate) fn erase(self, key: &str) {
        // SAFETY: 设置对象和键在调用期间有效。
        unsafe { ffi::obs_data_erase(self.ptr(), cstring(key).as_ptr()) };
    }

    pub(crate) fn keys(self) -> Vec<String> {
        let mut keys = Vec::new();
        // SAFETY: 借用期间不修改设置；obs_data_item_next 释放当前项并取得下一项，没有时置空。
        unsafe {
            let mut item = ffi::obs_data_first(self.ptr());
            while !item.is_null() {
                keys.push(owned(ffi::obs_data_item_get_name(item)));
                ffi::obs_data_item_next(&raw mut item);
            }
        }
        keys
    }

    /// 未设置的名单视为空；非数组或任一项缺少字符串 `value` 时为 `None`。
    pub(crate) fn list(self, key: &str) -> Option<Vec<String>> {
        // SAFETY: 从有效设置取得数组、数组项和字段的新引用，读取后释放，包括失败路径。
        unsafe {
            let array = ffi::obs_data_get_array(self.ptr(), cstring(key).as_ptr());
            if array.is_null() {
                return (!self.has_user_value(key)).then(Vec::new);
            }
            let items = (0..ffi::obs_data_array_count(array))
                .map(|i| {
                    let item = ffi::obs_data_array_item(array, i);
                    if item.is_null() {
                        return None;
                    }
                    let mut field = ffi::obs_data_item_byname(item, c"value".as_ptr());
                    let value = if field.is_null() {
                        None
                    } else {
                        let value = (ffi::obs_data_item_gettype(field) == ffi::OBS_DATA_STRING)
                            .then(|| owned(ffi::obs_data_item_get_string(field)));
                        ffi::obs_data_item_release(&raw mut field);
                        value
                    };
                    ffi::obs_data_release(item);
                    value
                })
                .collect();
            ffi::obs_data_array_release(array);
            items
        }
    }

    pub(crate) fn push(self, key: &str, value: &str) {
        let name = cstring(key);
        // SAFETY: 数组和设置各自增持引用，写入后释放本地引用。
        unsafe {
            let mut array = ffi::obs_data_get_array(self.ptr(), name.as_ptr());
            if array.is_null() {
                array = ffi::obs_data_array_create();
            }
            let item = ffi::obs_data_create();
            ffi::obs_data_set_string(item, c"value".as_ptr(), cstring(value).as_ptr());
            ffi::obs_data_array_push_back(array, item);
            ffi::obs_data_release(item);
            ffi::obs_data_set_array(self.ptr(), name.as_ptr(), array);
            ffi::obs_data_array_release(array);
        }
    }

    pub(crate) fn raw(self) -> Raw {
        let apps = self.list(scene::SCOPE_APPS);
        Raw {
            device: self.user(scene::DEVICE, |k| self.string(k)),
            mode: self.user(scene::SCOPE_MODE, |k| self.string(k)),
            apps_unreadable: apps.is_none(),
            apps: apps.unwrap_or_default(),
            guesses: self.user(scene::SCOPE_GUESSES, |k| self.flag(k)),
            streams: self
                .keys()
                .into_iter()
                .filter(|k| scene::is_stream_name(k))
                .map(|k| {
                    let on = self.flag(&k);
                    (k, on)
                })
                .collect(),
            route_mode: self.user(scene::ROUTE_MODE, |k| self.string(k)),
            route: scene::route_values(&RouteSettings::default())
                .into_iter()
                .filter_map(|(key, like)| self.user(key, |k| (key, self.value(k, &like))))
                .collect(),
        }
    }
}

pub(crate) struct Settings(Data);

impl Settings {
    pub(crate) fn data(&self) -> Data {
        self.0
    }
}

impl Drop for Settings {
    fn drop(&mut self) {
        // SAFETY: 持有一个引用。
        unsafe { ffi::obs_data_release(self.0.ptr()) };
    }
}

pub(crate) struct Source(NonNull<ObsSource>);

impl Source {
    pub(crate) fn settings(&self) -> Option<Settings> {
        // SAFETY: 持有源的引用；返回新引用，由 `Settings` 释放。
        unsafe { Data::new(ffi::obs_source_get_settings(self.0.as_ptr())).map(Settings) }
    }

    // 加入场景时立即计数，图形线程的显示和激活回调可能稍后才到。
    pub(crate) fn used(&self) -> bool {
        // SAFETY: 持有源的引用。
        unsafe {
            ffi::obs_source_showing(self.0.as_ptr()) || ffi::obs_source_active(self.0.as_ptr())
        }
    }

    pub(crate) fn update(&self) {
        // SAFETY: 持有源的引用；空设置表示不合并新值。
        unsafe { ffi::obs_source_update(self.0.as_ptr(), std::ptr::null_mut()) };
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        // SAFETY: 持有一个引用。
        unsafe { ffi::obs_source_release(self.0.as_ptr()) };
    }
}

/// 源的弱引用：属性对象可能比源活得久。
pub(crate) struct WeakSource(NonNull<ObsWeakSource>);

impl WeakSource {
    /// # Safety
    ///
    /// `source` 是有效的源。
    pub(crate) unsafe fn new(source: *mut ObsSource) -> Option<Self> {
        // SAFETY: 源在调用期间有效，返回新的弱引用。
        NonNull::new(unsafe { ffi::obs_source_get_weak_source(source) }).map(Self)
    }

    pub(crate) fn get(&self) -> Option<Source> {
        // SAFETY: 持有弱引用；源已销毁时返回空。
        NonNull::new(unsafe { ffi::obs_weak_source_get_source(self.0.as_ptr()) }).map(Source)
    }
}

impl Drop for WeakSource {
    fn drop(&mut self) {
        // SAFETY: 持有一个弱引用；可在任意线程释放。
        unsafe { ffi::obs_weak_source_release(self.0.as_ptr()) };
    }
}
