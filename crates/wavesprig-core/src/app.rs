use std::cmp::Ordering;
use std::hash::{Hash, Hasher};
use std::{fmt, str::FromStr};

use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};

/// 可执行文件名：保留原样，按 Unicode 小写比较、排序和哈希。
#[derive(Clone, Debug)]
pub struct AppName(Box<str>);

impl AppName {
    pub fn new(name: &str) -> Result<Self, AppNameError> {
        if name.is_empty() {
            return Err(AppNameError::Empty);
        }
        match name
            .chars()
            .find(|c| c.is_control() || r#"<>:"/\|?*"#.contains(*c))
        {
            Some(c) => Err(AppNameError::Character(c)),
            None => Ok(Self(name.into())),
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn folded(&self) -> impl Iterator<Item = char> {
        self.0.chars().flat_map(char::to_lowercase)
    }
}

impl FromStr for AppName {
    type Err = AppNameError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

impl PartialEq for AppName {
    fn eq(&self, other: &Self) -> bool {
        self.folded().eq(other.folded())
    }
}

impl Eq for AppName {}

impl Hash for AppName {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.folded().for_each(|c| c.hash(state));
        // 分隔相邻字段，避免前缀歧义。
        state.write_u8(0xff);
    }
}

impl Ord for AppName {
    fn cmp(&self, other: &Self) -> Ordering {
        self.folded().cmp(other.folded())
    }
}

impl PartialOrd for AppName {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for AppName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppNameError {
    Empty,
    Character(char),
}

impl fmt::Display for AppNameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("executable name is empty"),
            Self::Character(c) => write!(f, "executable name contains {c:?}"),
        }
    }
}

impl std::error::Error for AppNameError {}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum App {
    SystemSounds,
    Process(AppName),
}

// 尖括号不能出现在文件名中。
const SYSTEM_SOUNDS: &str = "<system-sounds>";

impl fmt::Display for App {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SystemSounds => f.write_str(SYSTEM_SOUNDS),
            Self::Process(name) => name.fmt(f),
        }
    }
}

impl FromStr for App {
    type Err = AppNameError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s == SYSTEM_SOUNDS {
            Ok(Self::SystemSounds)
        } else {
            s.parse().map(Self::Process)
        }
    }
}

impl Serialize for App {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for App {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(D::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    fn name(s: &str) -> AppName {
        AppName::new(s).unwrap()
    }

    #[test]
    fn compares_case_insensitively_and_displays_original() {
        let a = name("Discord.exe");
        let b = name("DISCORD.EXE");
        assert_eq!(a, b);
        assert_eq!(a.cmp(&b), Ordering::Equal);
        assert_eq!(HashSet::from([a.clone(), b]).len(), 1);
        assert_eq!(a.to_string(), "Discord.exe");
        assert_eq!(name("ÄPFEL.EXE"), name("äpfel.exe"));
        assert!(name("a.exe") < name("B.exe") && name("B.exe") < name("c.exe"));
        assert!(name("ab") < name("abc"));
    }

    #[test]
    fn rejects_paths_reserved_and_control_characters() {
        assert_eq!(AppName::new(""), Err(AppNameError::Empty));
        for (s, c) in [
            (r"C:\x.exe", ':'),
            (r"dir\x.exe", '\\'),
            ("dir/x.exe", '/'),
            ("<x>", '<'),
            ("x\0.exe", '\0'),
            ("x\n", '\n'),
            ("x?.exe", '?'),
        ] {
            assert_eq!(AppName::new(s), Err(AppNameError::Character(c)), "{s:?}");
        }
        assert!(AppName::new("my app (x86).exe").is_ok());
    }

    #[test]
    fn app_json_reserves_system_sounds() {
        let apps = [App::SystemSounds, App::Process(name("obs64.exe"))];
        let json = r#"["<system-sounds>","obs64.exe"]"#;
        assert_eq!(serde_json::to_string(&apps).unwrap(), json);
        assert_eq!(serde_json::from_str::<[App; 2]>(json).unwrap(), apps);
        for bad in [r#""<SYSTEM-SOUNDS>""#, r#""""#, r#""a\\b""#] {
            assert!(serde_json::from_str::<App>(bad).is_err());
        }
    }
}
