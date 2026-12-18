//! APO 托管与部署共用的只读注册查询。

use std::path::Path;

use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows::Win32::System::Registry::{KEY_QUERY_VALUE, KEY_WOW64_64KEY};
use windows::core::HSTRING;
use windows_registry::{Key, Type};

/// 根键枚举失败时返回错误；跳过不可读的实例（如 Properties）与缺失的注册。
pub fn device_class_server(
    class: &Key,
    name: &str,
) -> windows_registry::Result<Option<DeviceClassServer>> {
    let path = format!(r"Classes\CLSID\{name}\InprocServer32");
    let access = (KEY_QUERY_VALUE | KEY_WOW64_64KEY).0;
    let candidates = class.keys()?.filter_map(|instance| {
        let key = class.options().access(access).open(&instance).ok()?;
        let server = key.options().access(access).open(&path).ok()?;
        Some(DeviceClassServer {
            instance,
            path: server_path(&server)?,
            version: key
                .get_string("DriverVersion")
                .ok()
                .and_then(|v| parse_driver_version(&v)),
        })
    });
    Ok(choose_device_class_server(candidates, Path::is_file))
}

pub fn server_path(server: &Key) -> Option<String> {
    let value = server.get_value("").ok()?;
    let expand = value.ty() == Type::ExpandString;
    let text = String::try_from(value).ok()?;
    if !expand {
        return Some(text);
    }
    let source = HSTRING::from(&text);
    let mut buffer = vec![0u16; source.len() + 1];
    loop {
        // SAFETY: HSTRING 以 NUL 结尾，输出切片独占；返回长度含 NUL。
        let needed = unsafe { ExpandEnvironmentStringsW(&source, Some(&mut buffer)) } as usize;
        match needed {
            0 => return None,
            n if n > buffer.len() => buffer.resize(n, 0),
            n => {
                buffer.truncate(n - 1);
                return String::from_utf16(&buffer).ok();
            }
        }
    }
}

pub struct DeviceClassServer {
    pub instance: String,
    pub path: String,
    version: Option<[u32; 4]>,
}

// 同一 CLSID 可能由多个驱动包注册。只加载已有文件的绝对路径，优先最新驱动，再按实例名打破平局。
fn choose_device_class_server(
    candidates: impl IntoIterator<Item = DeviceClassServer>,
    exists: impl Fn(&Path) -> bool,
) -> Option<DeviceClassServer> {
    candidates
        .into_iter()
        .filter(|c| {
            let path = Path::new(&c.path);
            path.is_absolute() && exists(path)
        })
        .max_by(|a, b| {
            a.version
                .cmp(&b.version)
                .then_with(|| b.instance.cmp(&a.instance))
        })
}

fn parse_driver_version(text: &str) -> Option<[u32; 4]> {
    let mut version = [0; 4];
    for (i, part) in text.trim().split('.').enumerate() {
        *version.get_mut(i)? = part.parse().ok()?;
    }
    Some(version)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn driver_versions_parse() {
        assert_eq!(
            parse_driver_version("2024.7.60.8851"),
            Some([2024, 7, 60, 8851])
        );
        assert_eq!(parse_driver_version("10.0"), Some([10, 0, 0, 0]));
        assert_eq!(parse_driver_version("1.2.3.4.5"), None);
        assert_eq!(parse_driver_version("1.x"), None);
    }

    #[test]
    fn device_class_choice_prefers_existing_newest_then_lowest_instance() {
        let candidate = |instance: &str, path: &str, version| DeviceClassServer {
            instance: instance.into(),
            path: path.into(),
            version,
        };
        let exists = |p: &Path| !p.ends_with("gone.dll");
        let chosen = |list| choose_device_class_server(list, exists).map(|c| c.instance);
        assert_eq!(
            chosen(vec![
                candidate("0000", r"C:\a\old.dll", Some([1, 0, 0, 0])),
                candidate("0003", r"C:\c\gone.dll", Some([9, 0, 0, 0])),
                candidate("0002", r"C:\b\new.dll", Some([2, 0, 0, 0])),
                candidate("0001", r"C:\b\same.dll", Some([2, 0, 0, 0])),
                candidate("0004", r"C:\d\unknown.dll", None),
                candidate("0000", r"relative\new.dll", Some([9, 0, 0, 0])),
            ]),
            Some("0001".into())
        );
        assert_eq!(
            chosen(vec![
                candidate("0005", r"C:\x.dll", None),
                candidate("0004", r"C:\y.dll", None),
            ]),
            Some("0004".into())
        );
        assert_eq!(chosen(vec![candidate("0000", r"C:\gone.dll", None)]), None);
    }
}
