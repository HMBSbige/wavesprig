use serde::{Deserialize, Serialize};

/// 注册表值类型码，数值与 Win32 `REG_*` 一致。
pub mod kind {
    pub const SZ: u32 = 1;
    pub const BINARY: u32 = 3;
    pub const DWORD: u32 = 4;
    pub const MULTI_SZ: u32 = 7;
}

/// 只解码能逐字节重建的值，其余连同类型码原样保留。
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum FxValue {
    String(String),
    MultiString(Vec<String>),
    DWord(u32),
    Binary(Vec<u8>),
    Other { kind: u32, bytes: Vec<u8> },
}

impl FxValue {
    pub fn from_raw(kind: u32, bytes: &[u8]) -> Self {
        let typed = match kind {
            kind::SZ => decode_wide(bytes)
                .as_deref()
                .and_then(decode_sz)
                .map(Self::String),
            kind::MULTI_SZ => decode_wide(bytes)
                .as_deref()
                .and_then(decode_multi_sz)
                .map(Self::MultiString),
            kind::DWORD => bytes
                .try_into()
                .ok()
                .map(|b| Self::DWord(u32::from_le_bytes(b))),
            kind::BINARY => Some(Self::Binary(bytes.to_vec())),
            _ => None,
        };
        typed.unwrap_or_else(|| Self::Other {
            kind,
            bytes: bytes.to_vec(),
        })
    }

    pub fn kind(&self) -> u32 {
        match self {
            Self::String(_) => kind::SZ,
            Self::MultiString(_) => kind::MULTI_SZ,
            Self::DWord(_) => kind::DWORD,
            Self::Binary(_) => kind::BINARY,
            Self::Other { kind, .. } => *kind,
        }
    }

    pub fn to_raw(&self) -> Vec<u8> {
        match self {
            Self::String(s) => encode_wide(s.encode_utf16().chain([0])),
            Self::MultiString(list) if list.is_empty() => vec![0, 0],
            Self::MultiString(list) => encode_wide(
                list.iter()
                    .flat_map(|s| s.encode_utf16().chain([0]))
                    .chain([0]),
            ),
            Self::DWord(v) => v.to_le_bytes().to_vec(),
            Self::Binary(bytes) | Self::Other { bytes, .. } => bytes.clone(),
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s),
            _ => None,
        }
    }

    pub(crate) fn as_multi(&self) -> Option<&[String]> {
        match self {
            Self::MultiString(list) => Some(list),
            _ => None,
        }
    }
}

fn encode_wide(units: impl Iterator<Item = u16>) -> Vec<u8> {
    units.flat_map(u16::to_le_bytes).collect()
}

fn decode_wide(bytes: &[u8]) -> Option<Vec<u16>> {
    let (chunks, rest) = bytes.as_chunks::<2>();
    rest.is_empty()
        .then(|| chunks.iter().map(|c| u16::from_le_bytes(*c)).collect())
}

fn decode_sz(units: &[u16]) -> Option<String> {
    let body = units.strip_suffix(&[0])?;
    if body.contains(&0) {
        return None;
    }
    String::from_utf16(body).ok()
}

fn decode_multi_sz(units: &[u16]) -> Option<Vec<String>> {
    if units == [0] {
        return Some(Vec::new());
    }
    let body = units.strip_suffix(&[0, 0])?;
    // 规范的 REG_MULTI_SZ 不含空串，空串只能出现在非规范编码里。
    body.split(|&u| u == 0)
        .map(|s| {
            (!s.is_empty())
                .then(|| String::from_utf16(s).ok())
                .flatten()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wide(s: &str) -> Vec<u8> {
        encode_wide(s.encode_utf16())
    }

    #[test]
    fn canonical_values_decode_to_typed_variants() {
        let cases = [
            (kind::SZ, wide("{A}\0"), FxValue::String("{A}".into())),
            (
                kind::MULTI_SZ,
                wide("{A}\0{b}\0\0"),
                FxValue::MultiString(vec!["{A}".into(), "{b}".into()]),
            ),
            (kind::MULTI_SZ, wide("\0"), FxValue::MultiString(Vec::new())),
            (kind::DWORD, vec![0x64, 0, 0, 0], FxValue::DWord(100)),
            (kind::BINARY, vec![1, 2, 3], FxValue::Binary(vec![1, 2, 3])),
        ];
        for (kind, bytes, expected) in cases {
            let value = FxValue::from_raw(kind, &bytes);
            assert_eq!(value, expected);
            assert_eq!(value.to_raw(), bytes);
            assert_eq!(value.kind(), kind);
        }
    }

    #[test]
    fn non_canonical_values_are_kept_verbatim() {
        const EXPAND_SZ: u32 = 2;
        let cases = [
            (kind::SZ, wide("{A}")),
            (kind::SZ, wide("{A}\0\0")),
            (kind::SZ, vec![0x41]),
            (kind::SZ, encode_wide([0xd800, 0].into_iter())),
            (kind::MULTI_SZ, encode_wide([0xd800, 0, 0].into_iter())),
            (kind::MULTI_SZ, wide("{A}\0")),
            (kind::MULTI_SZ, wide("{A}\0\0\0")),
            (kind::MULTI_SZ, wide("{A}\0\0{B}\0\0")),
            (kind::MULTI_SZ, wide("\0\0")),
            (kind::DWORD, vec![1, 0, 0]),
            (EXPAND_SZ, wide("%x%\0")),
            (11, vec![0; 8]),
        ];
        for (kind, bytes) in cases {
            let value = FxValue::from_raw(kind, &bytes);
            assert_eq!(
                value,
                FxValue::Other {
                    kind,
                    bytes: bytes.clone()
                }
            );
            assert_eq!(value.to_raw(), bytes);
        }
    }
}
