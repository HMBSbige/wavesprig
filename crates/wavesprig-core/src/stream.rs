use std::{fmt, str::FromStr};

use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};

use crate::Qpc;

/// 进程身份。PID 会被复用，因此带上创建时间（FILETIME）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ProcessIdentity {
    pub pid: u32,
    pub created: u64,
}

/// 共享段重建会重置世代号，即使宿主没变也须用打开时刻区分流。
/// 场景与设置只接受规范十进制的 slot-generation-pid-created-opened。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StreamKey {
    pub slot: usize,
    pub generation: u32,
    pub owner: ProcessIdentity,
    pub opened: Qpc,
}

impl fmt::Display for StreamKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}-{}-{}-{}-{}",
            self.slot,
            self.generation,
            self.owner.pid,
            self.owner.created,
            self.opened.ticks()
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParseStreamKeyError;

impl fmt::Display for ParseStreamKeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid stream key")
    }
}

impl std::error::Error for ParseStreamKeyError {}

impl FromStr for StreamKey {
    type Err = ParseStreamKeyError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut fields = s.split('-');
        let key = Self {
            slot: canonical(fields.next())?,
            generation: canonical(fields.next())?,
            owner: ProcessIdentity {
                pid: canonical(fields.next())?,
                created: canonical(fields.next())?,
            },
            opened: Qpc::from_ticks(canonical(fields.next())?),
        };
        fields
            .next()
            .is_none()
            .then_some(key)
            .ok_or(ParseStreamKeyError)
    }
}

fn canonical<T: FromStr>(field: Option<&str>) -> Result<T, ParseStreamKeyError> {
    let field = field.ok_or(ParseStreamKeyError)?;
    if field.starts_with('+') || (field.len() > 1 && field.starts_with('0')) {
        return Err(ParseStreamKeyError);
    }
    field.parse().map_err(|_| ParseStreamKeyError)
}

impl Serialize for StreamKey {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for StreamKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(D::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: StreamKey = StreamKey {
        slot: 63,
        generation: 1_073_741_823,
        owner: ProcessIdentity {
            pid: u32::MAX,
            created: 134_101_234_567_890_123,
        },
        opened: Qpc::from_ticks(u64::MAX),
    };
    const TEXT: &str = "63-1073741823-4294967295-134101234567890123-18446744073709551615";

    #[test]
    fn stream_key_uses_canonical_text() {
        let json = format!("\"{TEXT}\"");
        assert_eq!(serde_json::to_string(&KEY).unwrap(), json);
        assert_eq!(serde_json::from_str::<StreamKey>(&json).unwrap(), KEY);
        assert!("0-0-0-0-0".parse::<StreamKey>().is_ok());
    }

    #[test]
    fn rejects_non_canonical_text() {
        for bad in [
            "",
            "1-2-3-4",
            "1-2-3-4-5-6",
            "1-2-3-4-",
            "-1-2-3-4",
            "01-2-3-4-5",
            "+1-2-3-4-5",
            "1-2-3-4-5 ",
            "1-2-x-4-5",
            "1-4294967296-3-4-5",
            "1-2-3-4-18446744073709551616",
            "１-2-3-4-5",
        ] {
            assert_eq!(
                bad.parse::<StreamKey>(),
                Err(ParseStreamKeyError),
                "{bad:?}"
            );
        }
    }
}
