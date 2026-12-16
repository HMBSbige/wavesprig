use std::fs::{self, OpenOptions};
use std::hash::{BuildHasher, RandomState};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use wavesprig_core::EndpointState;
use wavesprig_deploy::SignatureStatus;
use wavesprig_deploy::ports::{ModuleProbe, PortErrorKind};
use wavesprig_win::{Endpoints, LoadedModules, dll_signature, shield_icon, ui_languages};
use windows::Win32::Media::Audio::Apo::{APO_FLAG_DEFAULT, APO_FLAG_INPLACE};
use windows::Win32::Media::Audio::{IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator};
use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::LibraryLoader::LoadLibraryW;
use windows::core::{HSTRING, Owned};

/// 名称不作要求：正在卸载的设备可能仍以活动端点出现，名称为空。
#[test]
fn active_endpoints_report_consistent_info_volume_and_peak() {
    let endpoints = Endpoints::new().unwrap();
    let _watch = endpoints.watch(|_| {}).unwrap();
    let list = endpoints.list().unwrap();
    if list.is_empty() {
        eprintln!("no playback endpoints; skipped");
        return;
    }
    assert!(list.iter().filter(|e| e.is_default).count() <= 1);
    for info in list.iter().filter(|e| e.state == EndpointState::Active) {
        assert_eq!(endpoints.info(info.id).unwrap().as_ref(), Some(info));
        let volume = endpoints
            .watch_volume(info.id, || {})
            .unwrap()
            .level()
            .unwrap();
        assert!(volume.db.is_finite() && volume.db <= volume.max_db);
        let peak = endpoints.meter(info.id).unwrap().peak().unwrap();
        assert!((0.0..=1.0).contains(&peak));
    }
}

#[test]
fn shield_icon_is_extracted_at_physical_size() {
    for size in [16, 24] {
        let icon = shield_icon(size).unwrap();
        assert_eq!((icon.width, icon.height), (size.into(), size.into()));
        let (pixels, rest) = icon.pixels.as_chunks::<4>();
        assert!(rest.is_empty() && pixels.len() == usize::from(size * size));
        assert!(pixels.iter().any(|p| p[3] == 0), "{size}: transparent");
        assert!(pixels.iter().any(|p| p[3] == 255), "{size}: opaque");
    }
}

#[test]
fn ui_languages_are_bcp47_tags() {
    let languages = ui_languages().unwrap();
    assert!(!languages.is_empty());
    for tag in &languages {
        assert!(
            tag.split('-')
                .all(|part| !part.is_empty() && part.chars().all(char::is_alphanumeric)),
            "{languages:?}"
        );
    }
}

#[test]
fn device_format_property_matches_mix_format() {
    let endpoints = Endpoints::new().unwrap();
    // SAFETY: 测试线程使用已保持的 MTA；接口只读调用，返回的格式以 CoTaskMemFree 释放。
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).unwrap();
        for info in endpoints.list().unwrap() {
            if info.state != EndpointState::Active {
                continue;
            }
            let format = info.mix_format.expect("活动端点应有设备格式");
            let device = enumerator
                .GetDevice(&HSTRING::from(info.id.mmdevice_id()))
                .unwrap();
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None).unwrap();
            let mix = client.GetMixFormat().unwrap();
            let (rate, channels) = ((*mix).nSamplesPerSec, (*mix).nChannels);
            CoTaskMemFree(Some(mix.cast()));
            assert_eq!(
                (format.sample_rate(), format.channels()),
                (rate, usize::from(channels)),
                "{}",
                info.friendly_name
            );
        }
    }
}

#[test]
fn unsigned_binaries_are_detected() {
    let exe = std::env::current_exe().unwrap();
    assert_eq!(dll_signature(&exe).unwrap(), SignatureStatus::Unsigned);
    assert!(dll_signature(&exe.with_extension("missing")).is_err());
}

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let random = RandomState::new().hash_one(std::time::SystemTime::now());
        let dir = std::env::temp_dir().join(format!(
            "wavesprig-probe-{}-{random:016x}",
            std::process::id()
        ));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn is_loaded(path: &Path) -> bool {
    LoadedModules.is_loaded(path.to_str().unwrap()).unwrap()
}

#[test]
fn loaded_modules_follow_load_library() {
    let dir = TempDir::new();
    let system =
        PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\version.dll");
    let dll = dir.0.join("wavesprig-probe.dll");
    fs::copy(&system, &dll).unwrap();

    assert!(!is_loaded(&dll), "复制后尚未加载");
    // SAFETY: 加载系统 version.dll 的副本；Owned 独占本次加载的引用。
    let module = unsafe { Owned::new(LoadLibraryW(&HSTRING::from(dll.as_path())).unwrap()) };
    assert!(is_loaded(&dll), "加载期间");
    drop(module);
    assert!(!is_loaded(&dll), "释放后");

    // 别的句柄不允许写共享时无法区分，按已加载处理。
    let reader = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0)
        .open(&dll)
        .unwrap();
    assert!(is_loaded(&dll));
    drop(reader);

    assert!(!is_loaded(&dir.0.join("missing.dll")));
    let error = LoadedModules
        .is_loaded(dir.0.to_str().unwrap())
        .unwrap_err();
    assert_eq!(error.kind, PortErrorKind::AccessDenied, "{error}");
}

#[test]
fn apo_flags_allow_in_place_processing() {
    assert_eq!(
        wavesprig_core::apo::APO_FLAGS,
        (APO_FLAG_INPLACE.0 | APO_FLAG_DEFAULT.0).cast_unsigned()
    );
}

/// `WAVESPRIG_SIGNATURE_SAMPLES` 为 `路径=期望;...`，期望取 unsigned、invalid、
/// third_party 或 microsoft。
#[test]
#[ignore = "需提供签名样例文件"]
fn local_signature_samples() {
    let samples = std::env::var("WAVESPRIG_SIGNATURE_SAMPLES").unwrap();
    for sample in samples.split(';').filter(|s| !s.is_empty()) {
        let (path, expected) = sample.rsplit_once('=').unwrap();
        let actual = dll_signature(path.as_ref()).unwrap();
        let actual = serde_json::to_value(actual).unwrap();
        assert_eq!(actual.as_str(), Some(expected), "{path}");
    }
}
