use std::{fmt, str::FromStr};

use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};
use uuid::Uuid;

/// 仅接受播放端点的 MMDevice ID 或带连字符的 GUID（花括号可选）。
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EndpointId(Uuid);

const RENDER_PREFIX: &str = "{0.0.0.00000000}.";

impl EndpointId {
    pub const fn from_u128(value: u128) -> Self {
        Self(Uuid::from_u128(value))
    }

    pub fn mmdevice_id(self) -> String {
        format!("{RENDER_PREFIX}{self}")
    }
}

impl fmt::Display for EndpointId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.braced().fmt(f)
    }
}

impl fmt::Debug for EndpointId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "EndpointId({self})")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParseEndpointIdError;

impl fmt::Display for ParseEndpointIdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid playback endpoint ID")
    }
}

impl std::error::Error for ParseEndpointIdError {}

impl FromStr for EndpointId {
    type Err = ParseEndpointIdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let guid = match s.strip_prefix(RENDER_PREFIX) {
            Some(guid) if guid.len() == 38 => guid,
            None if matches!(s.len(), 36 | 38) => s,
            _ => return Err(ParseEndpointIdError),
        };
        Uuid::try_parse(guid)
            .map(Self)
            .map_err(|_| ParseEndpointIdError)
    }
}

impl Serialize for EndpointId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for EndpointId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(D::Error::custom)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndpointState {
    Active,
    Disabled,
    NotPresent,
    Unplugged,
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: EndpointId = EndpointId::from_u128(0x64634a52_d17a_46b5_8915_4c2ee5695a3f);
    const TEXT: &str = "{64634a52-d17a-46b5-8915-4c2ee5695a3f}";

    #[test]
    fn playback_id_forms() {
        assert_eq!(serde_json::to_string(&ID).unwrap(), format!("\"{TEXT}\""));
        assert_eq!(ID.mmdevice_id(), format!("{{0.0.0.00000000}}.{TEXT}"));
        for s in [
            "64634a52-d17a-46b5-8915-4c2ee5695a3f",
            "{64634A52-D17A-46B5-8915-4C2EE5695A3F}",
            "{0.0.0.00000000}.{64634a52-d17a-46b5-8915-4c2ee5695a3f}",
        ] {
            assert_eq!(s.parse::<EndpointId>(), Ok(ID), "{s}");
        }
    }

    #[test]
    fn rejects_malformed_and_capture_ids() {
        for s in [
            "64634a52d17a46b589154c2ee5695a3f",
            "g4634a52-d17a-46b5-8915-4c2ee5695a3f",
            "{0.0.0.00000000}.64634a52-d17a-46b5-8915-4c2ee5695a3f",
            "{0.0.1.00000000}.{64634a52-d17a-46b5-8915-4c2ee5695a3f}",
        ] {
            assert_eq!(s.parse::<EndpointId>(), Err(ParseEndpointIdError), "{s}");
        }
    }
}
