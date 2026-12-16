use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use uuid::{Uuid, uuid};

/// 属性键，对应注册表值名 `{属性集 GUID},PID`。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PropertyKey {
    pub fmtid: Uuid,
    pub pid: u32,
}

impl PropertyKey {
    pub const fn new(fmtid: Uuid, pid: u32) -> Self {
        Self { fmtid, pid }
    }

    pub const fn fx(pid: u32) -> Self {
        Self::new(FX_SET, pid)
    }
}

impl fmt::Display for PropertyKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{},{}", self.fmtid.braced(), self.pid)
    }
}

impl FromStr for PropertyKey {
    type Err = InvalidPropertyKey;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        let (set, pid) = name.rsplit_once(',').ok_or(InvalidPropertyKey)?;
        let fmtid = parse_clsid(set).ok_or(InvalidPropertyKey)?;
        let pid = pid.parse().map_err(|_| InvalidPropertyKey)?;
        Ok(Self { fmtid, pid })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("property key must have the form {{GUID}},PID")]
pub struct InvalidPropertyKey;

impl Serialize for PropertyKey {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for PropertyKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

/// 端点效果属性集（`PKEY_FX_*`、`PKEY_CompositeFX_*`）。
pub const FX_SET: Uuid = uuid!("d04e05a6-594b-4fb6-a80d-01af5eed7d1d");
/// 流处理模式属性集（`PKEY_*_ProcessingModes_Supported_For_Streaming`）。
const MODE_SET: Uuid = uuid!("d3993a3f-99c2-4402-b5ec-a92a0367664b");
/// `AUDIO_SIGNALPROCESSINGMODE_DEFAULT`。
pub(crate) const DEFAULT_MODE: Uuid = uuid!("c18e2f7e-933d-4965-b7d1-1eef228d2af3");
/// `PKEY_AudioEndpoint_Disable_SysFx`，值为 1 表示用户或系统停用了音效。
pub const DISABLE_SYSFX: PropertyKey =
    PropertyKey::new(uuid!("1da5d803-d492-4edd-8c23-e0c0ffee7f0e"), 5);

pub mod pid {
    pub const PRE_MIX: u32 = 1;
    pub const POST_MIX: u32 = 2;
    pub const SFX: u32 = 5;
    pub const MFX: u32 = 6;
    pub const EFX: u32 = 7;
    pub const COMPOSITE_SFX: u32 = 13;
    pub const COMPOSITE_MFX: u32 = 14;
    pub const COMPOSITE_EFX: u32 = 15;
}

/// 旧式 LFX（`PKEY_FX_PreMixEffectClsid`）。
pub const LFX: PropertyKey = PropertyKey::fx(pid::PRE_MIX);
pub const SFX: PropertyKey = PropertyKey::fx(pid::SFX);
pub const COMPOSITE_SFX: PropertyKey = PropertyKey::fx(pid::COMPOSITE_SFX);
pub const SFX_MODES: PropertyKey = PropertyKey::new(MODE_SET, 5);
/// LFX 与单个 SFX 是 CLSID 文本，组合 SFX 是 CLSID 列表。
pub const ENTRY_KEYS: [PropertyKey; 3] = [LFX, SFX, COMPOSITE_SFX];

pub fn parse_clsid(text: &str) -> Option<Uuid> {
    text.starts_with('{')
        .then(|| Uuid::try_parse(text).ok())
        .flatten()
}

/// 新写入列表时采用与系统一致的大写花括号形式。
pub fn format_clsid(id: Uuid) -> String {
    format!("{:X}", id.braced())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn property_key_round_trips_and_ignores_case() {
        let key: PropertyKey = "{D04E05A6-594B-4FB6-A80D-01AF5EED7D1D},13".parse().unwrap();
        assert_eq!(key, COMPOSITE_SFX);
        assert_eq!(key.to_string(), "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},13");
        assert_eq!(
            serde_json::to_string(&key).unwrap(),
            "\"{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},13\""
        );
        for bad in [
            "d04e05a6-594b-4fb6-a80d-01af5eed7d1d,13",
            "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d}",
            "{x},1",
            "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},-1",
        ] {
            assert!(bad.parse::<PropertyKey>().is_err(), "{bad}");
        }
    }

    #[test]
    fn clsid_text_is_case_insensitive() {
        assert_eq!(
            parse_clsid("{c18e2f7e-933d-4965-B7D1-1EEF228D2AF3}"),
            Some(DEFAULT_MODE)
        );
        assert_eq!(parse_clsid("c18e2f7e-933d-4965-b7d1-1eef228d2af3"), None);
        assert_eq!(
            format_clsid(DEFAULT_MODE),
            "{C18E2F7E-933D-4965-B7D1-1EEF228D2AF3}"
        );
    }
}
