#![forbid(unsafe_code)]

//! 每端点分流设置与流来源确认的持久化。

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use wavesprig_core::{EndpointId, OutputLayout};

mod streams;
mod watch;

pub use streams::{Confirmation, Confirmations, ConfirmationsWatcher, Present};
pub use watch::SettingsWatcher;

pub const FOLD_GAIN_DB_RANGE: RangeInclusive<f32> = -60.0..=12.0;
/// LFE 默认不并入（`lfe_gain_db` 为 `None`），开启并入时的初值。
pub const LFE_FOLD_DEFAULT_DB: f32 = -6.0;
pub const OUTPUT_GAIN_DB_RANGE: RangeInclusive<f32> = -60.0..=24.0;
pub const CEILING_DB_RANGE: RangeInclusive<f32> = -24.0..=0.0;
pub const LATENCY_MS_RANGE: RangeInclusive<u32> = 10..=500;

pub fn default_path() -> Option<PathBuf> {
    data_dir().map(|dir| dir.join("settings.json"))
}

fn data_dir() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA").filter(|v| !v.is_empty())?;
    Some(PathBuf::from(appdata).join("WaveSprig"))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    version: u32,
    #[serde(default)]
    pub endpoints: BTreeMap<EndpointId, RouteSettings>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: Self::VERSION,
            endpoints: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum VolumeFollow {
    #[default]
    Ignore,
    Mute,
    MuteAndVolume,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LimiterSettings {
    pub enabled: bool,
    pub ceiling_db: f32,
}

impl Default for LimiterSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            ceiling_db: -1.0,
        }
    }
}

/// 折叠增益仅用于目标布局缺失的声道，其余声道以 0 dB 直通。
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RouteSettings {
    pub output_layout: OutputLayout,
    pub center_gain_db: f32,
    pub surround_gain_db: f32,
    /// `None` 表示 LFE 不并入其他声道。
    pub lfe_gain_db: Option<f32>,
    pub output_gain_db: f32,
    pub limiter: LimiterSettings,
    /// 从分流点到输出块的总延迟预算。
    pub latency_ms: u32,
    pub volume_follow: VolumeFollow,
}

impl Default for RouteSettings {
    fn default() -> Self {
        Self {
            output_layout: OutputLayout::Stereo,
            center_gain_db: -3.0,
            surround_gain_db: -3.0,
            lfe_gain_db: None,
            output_gain_db: 0.0,
            limiter: LimiterSettings::default(),
            latency_ms: 40,
            volume_follow: VolumeFollow::Ignore,
        }
    }
}

impl RouteSettings {
    pub fn normalize(&mut self) {
        let clamp =
            |v: &mut f32, range: &RangeInclusive<f32>| *v = v.clamp(*range.start(), *range.end());
        clamp(&mut self.center_gain_db, &FOLD_GAIN_DB_RANGE);
        clamp(&mut self.surround_gain_db, &FOLD_GAIN_DB_RANGE);
        if let Some(lfe) = &mut self.lfe_gain_db {
            clamp(lfe, &FOLD_GAIN_DB_RANGE);
        }
        clamp(&mut self.output_gain_db, &OUTPUT_GAIN_DB_RANGE);
        clamp(&mut self.limiter.ceiling_db, &CEILING_DB_RANGE);
        self.latency_ms = self
            .latency_ms
            .clamp(*LATENCY_MS_RANGE.start(), *LATENCY_MS_RANGE.end());
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error("read {}: {}", path.display(), io_detail(source))]
    Read { path: PathBuf, source: io::Error },
    #[error("{} is corrupt and was left unchanged: {source}", path.display())]
    Corrupt {
        path: PathBuf,
        source: serde_json::Error,
    },
    #[error("{} has unsupported version {found} (supported: {supported})", path.display())]
    UnsupportedVersion {
        path: PathBuf,
        found: serde_json::Value,
        supported: u32,
    },
    #[error("write {}: {}", path.display(), io_detail(source))]
    Write { path: PathBuf, source: io::Error },
    #[error("lock {}: {}", path.display(), io_detail(source))]
    Lock { path: PathBuf, source: io::Error },
}

trait Document: Default + Serialize + serde::de::DeserializeOwned {
    const VERSION: u32;

    fn normalize(&mut self) {}

    fn from_read(read: io::Result<Option<Vec<u8>>>, path: &Path) -> Result<Self, SettingsError> {
        let Some(bytes) = read.map_err(|source| SettingsError::Read {
            path: path.to_owned(),
            source,
        })?
        else {
            return Ok(Self::default());
        };
        let corrupt = |source| SettingsError::Corrupt {
            path: path.to_owned(),
            source,
        };
        // 先检查版本，避免把未知格式当作损坏文件重建。
        let document: serde_json::Value = serde_json::from_slice(&bytes).map_err(corrupt)?;
        let version = document.get("version").unwrap_or(&serde_json::Value::Null);
        if *version != Self::VERSION {
            return Err(SettingsError::UnsupportedVersion {
                path: path.to_owned(),
                found: version.clone(),
                supported: Self::VERSION,
            });
        }
        let mut parsed: Self = serde_json::from_value(document).map_err(corrupt)?;
        parsed.normalize();
        Ok(parsed)
    }

    fn save_to(&self, path: &Path) -> Result<(), SettingsError> {
        let fail = |source| SettingsError::Write {
            path: path.to_owned(),
            source,
        };
        let json = serde_json::to_vec_pretty(self).map_err(|e| fail(e.into()))?;
        write_atomic(path, &json).map_err(fail)
    }
}

fn read(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

impl Document for Settings {
    const VERSION: u32 = 1;

    fn normalize(&mut self) {
        self.endpoints
            .values_mut()
            .for_each(RouteSettings::normalize);
    }
}

impl Settings {
    pub fn load(path: &Path) -> Result<Self, SettingsError> {
        Self::from_read(read(path), path)
    }

    pub fn save(&self, path: &Path) -> Result<(), SettingsError> {
        self.save_to(path)
    }

    pub fn route(&self, endpoint: EndpointId) -> RouteSettings {
        self.endpoints.get(&endpoint).copied().unwrap_or_default()
    }
}

// 系统错误只显示类别与错误码，避免混入系统语言。
fn io_detail(error: &io::Error) -> String {
    match error.raw_os_error() {
        Some(code) => format!("{} (os error {code})", error.kind()),
        None => error.to_string(),
    }
}

fn ensure_parent(path: &Path) -> io::Result<&Path> {
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(dir)?;
    Ok(dir)
}

pub fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    let dir = ensure_parent(path)?;
    let mut temp = NamedTempFile::new_in(dir)?;
    temp.write_all(data)?;
    temp.as_file().sync_all()?;
    let (_file, temp) = temp.keep()?;
    // 目标正被读取时 persist 会失败，fs::rename 则改用 POSIX 语义替换。
    fs::rename(&temp, path).inspect_err(|_| _ = fs::remove_file(&temp))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: EndpointId = EndpointId::from_u128(0x64634a52_d17a_46b5_8915_4c2ee5695a3f);

    #[test]
    fn atomic_write_replaces_a_file_that_is_being_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        write_atomic(&path, b"old").unwrap();
        let mut reader = fs::File::open(&path).unwrap();
        write_atomic(&path, b"new").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert_eq!(io::read_to_string(&mut reader).unwrap(), "old");
    }

    #[test]
    fn json_shape_is_stable() {
        let json = serde_json::to_value(RouteSettings {
            output_layout: OutputLayout::Surround51,
            center_gain_db: -4.0,
            surround_gain_db: -6.0,
            lfe_gain_db: Some(-12.0),
            output_gain_db: 2.0,
            limiter: LimiterSettings {
                enabled: false,
                ceiling_db: -3.0,
            },
            latency_ms: 60,
            volume_follow: VolumeFollow::MuteAndVolume,
        })
        .unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "outputLayout": "5.1",
                "centerGainDb": -4.0,
                "surroundGainDb": -6.0,
                "lfeGainDb": -12.0,
                "outputGainDb": 2.0,
                "limiter": { "enabled": false, "ceilingDb": -3.0 },
                "latencyMs": 60,
                "volumeFollow": "muteAndVolume",
            })
        );
    }

    #[test]
    fn tolerates_unknown_and_missing_fields_and_normalizes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let json = serde_json::json!({
            "version": 1,
            "futureField": [1, 2],
            "endpoints": { ID.to_string(): {
                "outputLayout": "7.1",
                "latencyMs": 5000,
                "centerGainDb": -500,
                "lfeGainDb": 99,
                "limiter": { "ceilingDb": 3 },
                "somethingNew": true
            }}
        });
        fs::write(&path, json.to_string()).unwrap();
        let settings = Settings::load(&path).unwrap();
        let route = settings.route(ID);
        assert_eq!(route.output_layout, OutputLayout::Surround71);
        assert_eq!(route.latency_ms, 500);
        assert_eq!(route.center_gain_db, -60.0);
        assert_eq!(route.surround_gain_db, -3.0);
        assert_eq!(route.lfe_gain_db, Some(12.0));
        assert!(route.limiter.enabled);
        assert_eq!(route.limiter.ceiling_db, 0.0);
    }

    #[test]
    fn corrupt_file_is_kept_and_reported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        for data in [
            r#"{ "version": 1, "endpoints": { "not-a-guid": {} } }"#,
            "{ truncated",
        ] {
            fs::write(&path, data).unwrap();
            assert!(matches!(
                Settings::load(&path),
                Err(SettingsError::Corrupt { .. })
            ));
            assert_eq!(fs::read_to_string(&path).unwrap(), data);
        }
        fs::write(&path, br#"{ "version": 99, "endpoints": [] }"#).unwrap();
        assert!(matches!(
            Settings::load(&path),
            Err(SettingsError::UnsupportedVersion {
                found,
                supported: 1,
                ..
            }) if found == 99
        ));
    }

    #[test]
    fn watcher_reports_changes_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/settings.json");
        let mut watcher = SettingsWatcher::new(&path);
        assert!(watcher.poll().is_none());
        let mut settings = Settings::default();
        settings.endpoints.insert(ID, RouteSettings::default());
        settings.save(&path).unwrap();
        assert_eq!(watcher.poll().unwrap().unwrap(), settings);
        settings.endpoints.get_mut(&ID).unwrap().latency_ms = 50;
        settings.save(&path).unwrap();
        assert_eq!(watcher.poll().unwrap().unwrap(), settings);
        assert!(watcher.poll().is_none());
        fs::remove_file(&path).unwrap();
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 0);
        assert_eq!(watcher.poll().unwrap().unwrap(), Settings::default());
        assert!(watcher.poll().is_none());
    }
}
