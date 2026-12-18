//! libobs ABI。MSVC 下枚举按 4 字节 int 传递。

use std::ffi::{c_char, c_int, c_void};
use std::mem::{offset_of, size_of};

macro_rules! opaque {
    ($($name:ident),*) => {
        $(
            #[repr(C)]
            pub(crate) struct $name {
                _private: [u8; 0],
            }
        )*
    };
}

opaque!(
    ObsSource,
    ObsWeakSource,
    ObsData,
    ObsDataArray,
    ObsDataItem,
    ObsProperties,
    ObsProperty,
    ObsModule
);

/// 本插件不使用的回调，只占位。
type Unused = Option<unsafe extern "C" fn()>;

pub(crate) const LOG_ERROR: c_int = 100;
pub(crate) const LOG_WARNING: c_int = 200;
pub(crate) const LOG_INFO: c_int = 300;

/// libobs ABI 基准版本：33.0.0。
pub(crate) const LIBOBS_API_VER: u32 = 33 << 24;

pub(crate) const OBS_SOURCE_TYPE_INPUT: c_int = 0;
pub(crate) const OBS_SOURCE_AUDIO: u32 = 1 << 1;
pub(crate) const OBS_SOURCE_DO_NOT_DUPLICATE: u32 = 1 << 7;
/// 监听设备与源的 `device_id` 相同时 libobs 不监听，避免把分流再送回同一设备形成回授。
pub(crate) const OBS_SOURCE_DO_NOT_SELF_MONITOR: u32 = 1 << 9;
pub(crate) const OBS_ICON_TYPE_AUDIO_OUTPUT: c_int = 5;

pub(crate) const SPEAKERS_STEREO: c_int = 2;
pub(crate) const SPEAKERS_5POINT1: c_int = 6;
pub(crate) const SPEAKERS_7POINT1: c_int = 8;
pub(crate) const AUDIO_FORMAT_FLOAT_PLANAR: c_int = 8;
pub(crate) const MAX_AV_PLANES: usize = 8;

pub(crate) const OBS_COMBO_TYPE_LIST: c_int = 2;
pub(crate) const OBS_EDITABLE_LIST_TYPE_STRINGS: c_int = 0;
pub(crate) const OBS_GROUP_NORMAL: c_int = 1;
pub(crate) const OBS_COMBO_FORMAT_STRING: c_int = 3;
pub(crate) const OBS_TEXT_INFO: c_int = 3;
pub(crate) const OBS_TEXT_INFO_NORMAL: c_int = 0;
pub(crate) const OBS_TEXT_INFO_WARNING: c_int = 1;
pub(crate) const OBS_TEXT_INFO_ERROR: c_int = 2;

pub(crate) type ClickedFn =
    unsafe extern "C" fn(*mut ObsProperties, *mut ObsProperty, *mut c_void) -> bool;
pub(crate) type ModifiedFn =
    unsafe extern "C" fn(*mut ObsProperties, *mut ObsProperty, *mut ObsData) -> bool;
pub(crate) type DestroyFn = unsafe extern "C" fn(*mut c_void);

#[repr(C)]
#[derive(Default)]
pub(crate) struct SourceInfo {
    pub id: *const c_char,
    pub kind: c_int,
    pub output_flags: u32,
    pub get_name: Option<unsafe extern "C" fn(*mut c_void) -> *const c_char>,
    pub create: Option<unsafe extern "C" fn(*mut ObsData, *mut ObsSource) -> *mut c_void>,
    pub destroy: Option<DestroyFn>,
    pub get_width: Unused,
    pub get_height: Unused,
    pub get_defaults: Option<unsafe extern "C" fn(*mut ObsData)>,
    pub get_properties: Option<unsafe extern "C" fn(*mut c_void) -> *mut ObsProperties>,
    pub update: Option<unsafe extern "C" fn(*mut c_void, *mut ObsData)>,
    pub activate: Option<unsafe extern "C" fn(*mut c_void)>,
    pub deactivate: Option<unsafe extern "C" fn(*mut c_void)>,
    pub show: Option<unsafe extern "C" fn(*mut c_void)>,
    pub hide: Option<unsafe extern "C" fn(*mut c_void)>,
    pub video_tick: Unused,
    pub video_render: Unused,
    pub filter_video: Unused,
    pub filter_audio: Unused,
    pub enum_active_sources: Unused,
    pub save: Unused,
    pub load: Unused,
    pub mouse_click: Unused,
    pub mouse_move: Unused,
    pub mouse_wheel: Unused,
    pub focus: Unused,
    pub key_click: Unused,
    pub filter_remove: Unused,
    pub type_data: *mut c_void,
    pub free_type_data: Unused,
    pub audio_render: Unused,
    pub enum_all_sources: Unused,
    pub transition_start: Unused,
    pub transition_stop: Unused,
    pub get_defaults2: Unused,
    pub get_properties2: Unused,
    pub audio_mix: Unused,
    pub icon_type: c_int,
    pub media_play_pause: Unused,
    pub media_restart: Unused,
    pub media_stop: Unused,
    pub media_next: Unused,
    pub media_previous: Unused,
    pub media_get_duration: Unused,
    pub media_get_time: Unused,
    pub media_set_time: Unused,
    pub media_get_state: Unused,
    pub version: u32,
    pub unversioned_id: *const c_char,
    pub missing_files: Unused,
    pub video_get_color_space: Unused,
    pub filter_add: Unused,
    pub get_dark_icon: Unused,
    pub get_light_icon: Unused,
}

const _: () = {
    assert!(size_of::<SourceInfo>() == 424);
    assert!(offset_of!(SourceInfo, kind) == 8);
    assert!(offset_of!(SourceInfo, output_flags) == 12);
    assert!(offset_of!(SourceInfo, get_name) == 16);
    assert!(offset_of!(SourceInfo, create) == 24);
    assert!(offset_of!(SourceInfo, destroy) == 32);
    assert!(offset_of!(SourceInfo, get_defaults) == 56);
    assert!(offset_of!(SourceInfo, get_properties) == 64);
    assert!(offset_of!(SourceInfo, update) == 72);
    assert!(offset_of!(SourceInfo, activate) == 80);
    assert!(offset_of!(SourceInfo, deactivate) == 88);
    assert!(offset_of!(SourceInfo, show) == 96);
    assert!(offset_of!(SourceInfo, hide) == 104);
    assert!(offset_of!(SourceInfo, type_data) == 216);
    assert!(offset_of!(SourceInfo, audio_render) == 232);
    assert!(offset_of!(SourceInfo, get_properties2) == 272);
    assert!(offset_of!(SourceInfo, icon_type) == 288);
    assert!(offset_of!(SourceInfo, media_play_pause) == 296);
    assert!(offset_of!(SourceInfo, version) == 368);
    assert!(offset_of!(SourceInfo, unversioned_id) == 376);
    assert!(offset_of!(SourceInfo, filter_add) == 400);
    assert!(offset_of!(SourceInfo, get_dark_icon) == 408);
    assert!(offset_of!(SourceInfo, get_light_icon) == 416);
};

#[repr(C)]
pub(crate) struct SourceAudio {
    pub data: [*const u8; MAX_AV_PLANES],
    pub frames: u32,
    pub speakers: c_int,
    pub format: c_int,
    pub samples_per_sec: u32,
    /// 与 `os_gettime_ns` 同源的纳秒。
    pub timestamp: u64,
}

const _: () = {
    assert!(size_of::<SourceAudio>() == 88);
    assert!(offset_of!(SourceAudio, frames) == 64);
    assert!(offset_of!(SourceAudio, speakers) == 68);
    assert!(offset_of!(SourceAudio, format) == 72);
    assert!(offset_of!(SourceAudio, samples_per_sec) == 76);
    assert!(offset_of!(SourceAudio, timestamp) == 80);
};

#[repr(C)]
#[derive(Default)]
pub(crate) struct AudioInfo {
    pub samples_per_sec: u32,
    pub speakers: c_int,
}

const _: () = assert!(size_of::<AudioInfo>() == 8);

#[link(name = "obs", kind = "raw-dylib")]
unsafe extern "C" {
    pub(crate) fn blog(level: c_int, format: *const c_char, ...);
    pub(crate) fn obs_register_source_s(info: *const SourceInfo, size: usize);
    pub(crate) fn obs_source_output_audio(source: *mut ObsSource, audio: *const SourceAudio);
    pub(crate) fn obs_get_audio_info(info: *mut AudioInfo) -> bool;

    pub(crate) fn obs_source_get_settings(source: *mut ObsSource) -> *mut ObsData;
    pub(crate) fn obs_source_update(source: *mut ObsSource, settings: *mut ObsData);
    pub(crate) fn obs_source_release(source: *mut ObsSource);
    pub(crate) fn obs_source_showing(source: *mut ObsSource) -> bool;
    pub(crate) fn obs_source_active(source: *mut ObsSource) -> bool;
    pub(crate) fn obs_source_get_weak_source(source: *mut ObsSource) -> *mut ObsWeakSource;
    pub(crate) fn obs_weak_source_get_source(weak: *mut ObsWeakSource) -> *mut ObsSource;
    pub(crate) fn obs_weak_source_release(weak: *mut ObsWeakSource);

    pub(crate) fn obs_data_create() -> *mut ObsData;
    pub(crate) fn obs_data_release(data: *mut ObsData);
    pub(crate) fn obs_data_has_user_value(data: *mut ObsData, name: *const c_char) -> bool;
    pub(crate) fn obs_data_unset_user_value(data: *mut ObsData, name: *const c_char);
    pub(crate) fn obs_data_erase(data: *mut ObsData, name: *const c_char);
    pub(crate) fn obs_data_get_string(data: *mut ObsData, name: *const c_char) -> *const c_char;
    pub(crate) fn obs_data_get_int(data: *mut ObsData, name: *const c_char) -> i64;
    pub(crate) fn obs_data_get_double(data: *mut ObsData, name: *const c_char) -> f64;
    pub(crate) fn obs_data_get_bool(data: *mut ObsData, name: *const c_char) -> bool;
    pub(crate) fn obs_data_get_array(data: *mut ObsData, name: *const c_char) -> *mut ObsDataArray;
    pub(crate) fn obs_data_set_string(
        data: *mut ObsData,
        name: *const c_char,
        value: *const c_char,
    );
    pub(crate) fn obs_data_set_int(data: *mut ObsData, name: *const c_char, value: i64);
    pub(crate) fn obs_data_set_double(data: *mut ObsData, name: *const c_char, value: f64);
    pub(crate) fn obs_data_set_bool(data: *mut ObsData, name: *const c_char, value: bool);
    pub(crate) fn obs_data_set_array(
        data: *mut ObsData,
        name: *const c_char,
        array: *mut ObsDataArray,
    );
    pub(crate) fn obs_data_set_default_string(
        data: *mut ObsData,
        name: *const c_char,
        value: *const c_char,
    );
    pub(crate) fn obs_data_set_default_int(data: *mut ObsData, name: *const c_char, value: i64);
    pub(crate) fn obs_data_set_default_double(data: *mut ObsData, name: *const c_char, value: f64);
    pub(crate) fn obs_data_set_default_bool(data: *mut ObsData, name: *const c_char, value: bool);
    pub(crate) fn obs_data_first(data: *mut ObsData) -> *mut ObsDataItem;
    pub(crate) fn obs_data_item_next(item: *mut *mut ObsDataItem) -> bool;
    pub(crate) fn obs_data_item_get_name(item: *mut ObsDataItem) -> *const c_char;
    pub(crate) fn obs_data_array_create() -> *mut ObsDataArray;
    pub(crate) fn obs_data_array_release(array: *mut ObsDataArray);
    pub(crate) fn obs_data_array_count(array: *mut ObsDataArray) -> usize;
    pub(crate) fn obs_data_array_item(array: *mut ObsDataArray, index: usize) -> *mut ObsData;
    pub(crate) fn obs_data_array_push_back(array: *mut ObsDataArray, item: *mut ObsData) -> usize;

    pub(crate) fn obs_properties_create() -> *mut ObsProperties;
    pub(crate) fn obs_properties_set_param(
        props: *mut ObsProperties,
        param: *mut c_void,
        destroy: Option<DestroyFn>,
    );
    pub(crate) fn obs_properties_get_param(props: *mut ObsProperties) -> *mut c_void;
    pub(crate) fn obs_properties_get(
        props: *mut ObsProperties,
        name: *const c_char,
    ) -> *mut ObsProperty;
    pub(crate) fn obs_properties_remove_by_name(props: *mut ObsProperties, name: *const c_char);
    pub(crate) fn obs_properties_add_group(
        props: *mut ObsProperties,
        name: *const c_char,
        description: *const c_char,
        kind: c_int,
        group: *mut ObsProperties,
    ) -> *mut ObsProperty;
    pub(crate) fn obs_property_group_content(property: *mut ObsProperty) -> *mut ObsProperties;
    pub(crate) fn obs_properties_add_bool(
        props: *mut ObsProperties,
        name: *const c_char,
        description: *const c_char,
    ) -> *mut ObsProperty;
    pub(crate) fn obs_properties_add_int_slider(
        props: *mut ObsProperties,
        name: *const c_char,
        description: *const c_char,
        min: c_int,
        max: c_int,
        step: c_int,
    ) -> *mut ObsProperty;
    pub(crate) fn obs_properties_add_float_slider(
        props: *mut ObsProperties,
        name: *const c_char,
        description: *const c_char,
        min: f64,
        max: f64,
        step: f64,
    ) -> *mut ObsProperty;
    pub(crate) fn obs_properties_add_editable_list(
        props: *mut ObsProperties,
        name: *const c_char,
        description: *const c_char,
        kind: c_int,
        filter: *const c_char,
        default_path: *const c_char,
    ) -> *mut ObsProperty;
    pub(crate) fn obs_properties_add_list(
        props: *mut ObsProperties,
        name: *const c_char,
        description: *const c_char,
        kind: c_int,
        format: c_int,
    ) -> *mut ObsProperty;
    pub(crate) fn obs_properties_add_text(
        props: *mut ObsProperties,
        name: *const c_char,
        description: *const c_char,
        kind: c_int,
    ) -> *mut ObsProperty;
    pub(crate) fn obs_properties_add_button2(
        props: *mut ObsProperties,
        name: *const c_char,
        text: *const c_char,
        callback: ClickedFn,
        private: *mut c_void,
    ) -> *mut ObsProperty;
    pub(crate) fn obs_property_name(property: *mut ObsProperty) -> *const c_char;
    pub(crate) fn obs_property_set_description(
        property: *mut ObsProperty,
        description: *const c_char,
    );
    pub(crate) fn obs_property_set_visible(property: *mut ObsProperty, visible: bool);
    pub(crate) fn obs_property_set_modified_callback(
        property: *mut ObsProperty,
        modified: ModifiedFn,
    );
    pub(crate) fn obs_property_int_set_suffix(property: *mut ObsProperty, suffix: *const c_char);
    pub(crate) fn obs_property_float_set_suffix(property: *mut ObsProperty, suffix: *const c_char);
    pub(crate) fn obs_property_text_set_info_type(property: *mut ObsProperty, kind: c_int);
    pub(crate) fn obs_property_text_set_info_word_wrap(property: *mut ObsProperty, wrap: bool);
    pub(crate) fn obs_property_list_clear(property: *mut ObsProperty);
    pub(crate) fn obs_property_list_add_string(
        property: *mut ObsProperty,
        name: *const c_char,
        value: *const c_char,
    ) -> usize;
}
