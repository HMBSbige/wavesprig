//! 检测安装版与 Steam 版 OBS。插件独立安装到 ProgramData，不要求已安装 OBS。

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use wavesprig_deploy::ports::{ModuleProbe, PortError};
use wavesprig_win::{
    Hive, LoadedModules, RegistryView, file_version, io_error, port_error, read_registry_string,
};

use crate::model::{ObsError, ObsInstall, ObsResult, ObsSource, ObsView, PluginState};

/// 插件模块名：OBS 按 DLL 文件名识别模块。
pub const MODULE: &str = "wavesprig";
pub(crate) const SOURCE_NAME: &str = "wavesprig_obs.dll";
const STEAM_APP: &str = "1905180";

pub(crate) fn default_plugins_dir() -> Option<PathBuf> {
    let data = std::env::var_os("ProgramData").filter(|v| !v.is_empty())?;
    Some(PathBuf::from(data).join(r"obs-studio\plugins"))
}

fn plugin_path(root: &Path) -> PathBuf {
    root.join(MODULE).join(format!("{MODULE}.dll"))
}

fn plugin_state(root: &Path, source: &Path) -> PluginState {
    let path = plugin_path(root);
    if !path.is_file() {
        return PluginState::NotInstalled;
    }
    match (fs::read(source), fs::read(&path)) {
        (Ok(wanted), Ok(actual)) if wanted == actual => PluginState::Current,
        _ => PluginState::Outdated,
    }
}

pub(crate) fn install(root: &Path, source: &Path) -> ObsResult {
    install_inner(root, source).unwrap_or_else(ObsResult::Failed)
}

fn install_inner(root: &Path, source: &Path) -> Result<ObsResult, ObsError> {
    let data = fs::read(source).map_err(|e| ObsError::SourceMissing {
        path: source.to_owned(),
        error: io_error(format!("read {}", source.display()), &e),
    })?;
    let target = plugin_path(root);
    let existed = target.is_file();
    if existed && fs::read(&target).is_ok_and(|bytes| bytes == data) {
        return Ok(ObsResult::AlreadyCurrent);
    }
    let dir = target.parent().expect("plugin paths have a parent");
    fs::create_dir_all(dir).map_err(|e| write_error(dir, &e))?;
    replace(&target, &data)?;
    Ok(if existed {
        ObsResult::Updated { path: target }
    } else {
        ObsResult::Installed { path: target }
    })
}

pub(crate) fn remove(root: &Path) -> ObsResult {
    let path = plugin_path(root);
    let result = match fs::remove_file(&path) {
        Ok(()) => ObsResult::Removed,
        Err(e) if e.kind() == io::ErrorKind::NotFound => ObsResult::NotInstalled,
        Err(e) => return ObsResult::Failed(in_use_or(&path, &e)),
    };
    prune(&root.join(MODULE));
    result
}

fn replace(target: &Path, data: &[u8]) -> Result<(), ObsError> {
    let temp = target.with_added_extension(format!("{}.tmp", std::process::id()));
    let written = (|| {
        let mut file = fs::File::create(&temp)?;
        file.write_all(data)?;
        file.sync_all()
    })();
    if let Err(e) = written {
        _ = fs::remove_file(&temp);
        return Err(write_error(&temp, &e));
    }
    fs::rename(&temp, target).map_err(|e| {
        _ = fs::remove_file(&temp);
        in_use_or(target, &e)
    })
}

fn in_use_or(path: &Path, error: &io::Error) -> ObsError {
    if LoadedModules
        .is_loaded(&path.to_string_lossy())
        .unwrap_or(false)
    {
        ObsError::InUse {
            path: path.to_owned(),
        }
    } else {
        write_error(path, error)
    }
}

fn write_error(path: &Path, error: &io::Error) -> ObsError {
    ObsError::Write {
        path: path.to_owned(),
        error: io_error(format!("write {}", path.display()), error),
    }
}

// 扫描 DLL 的程序可能短暂留下文件；只重试删除空目录，不碰其他文件。
fn prune(dir: &Path) {
    let deadline = Instant::now() + Duration::from_secs(1);
    while let Err(e) = fs::remove_dir(dir)
        && e.kind() == io::ErrorKind::DirectoryNotEmpty
        && Instant::now() < deadline
    {
        thread::sleep(Duration::from_millis(10));
    }
}

fn vdf_values(text: &str, key: &str) -> Vec<String> {
    let mut pending = None;
    let mut values = Vec::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '{' | '}' => pending = None,
            '"' => {
                let mut value = String::new();
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => match chars.next() {
                            Some('n') => value.push('\n'),
                            Some('t') => value.push('\t'),
                            Some(other) => value.push(other),
                            None => {}
                        },
                        other => value.push(other),
                    }
                }
                // 连续两个字符串才是键值对；括号会中断配对。
                match pending.take() {
                    Some(true) => values.push(value),
                    Some(false) => {}
                    None => pending = Some(value.eq_ignore_ascii_case(key)),
                }
            }
            _ => {}
        }
    }
    values
}

fn detect() -> (Vec<ObsInstall>, Vec<PortError>) {
    let mut problems = Vec::new();
    let mut read =
        |hive, view, path: &str, name: &str| match read_registry_string(hive, view, path, name) {
            Ok(value) => value.filter(|v| !v.is_empty()),
            Err(e) => {
                problems.push(port_error(format!("read {path}"), e));
                None
            }
        };
    let views = [RegistryView::Native, RegistryView::Wow32];
    let mut candidates: Vec<(ObsSource, PathBuf)> = Vec::new();
    let uninstall =
        format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\Steam App {STEAM_APP}");
    for view in views {
        if let Some(path) = read(Hive::LocalMachine, view, r"SOFTWARE\OBS Studio", "") {
            candidates.push((ObsSource::Installer, path.into()));
        }
        if let Some(path) = read(Hive::LocalMachine, view, &uninstall, "InstallLocation") {
            candidates.push((ObsSource::Steam, path.into()));
        }
    }
    let steam_roots = [
        read(
            Hive::CurrentUser,
            RegistryView::Native,
            r"Software\Valve\Steam",
            "SteamPath",
        ),
        read(
            Hive::LocalMachine,
            RegistryView::Wow32,
            r"SOFTWARE\Valve\Steam",
            "InstallPath",
        ),
    ];
    for library in steam_libraries(steam_roots.into_iter().flatten().map(PathBuf::from)) {
        let manifest = library.join(format!(r"steamapps\appmanifest_{STEAM_APP}.acf"));
        if let Ok(text) = fs::read_to_string(&manifest)
            && let Some(dir) = vdf_values(&text, "installdir").into_iter().next()
        {
            candidates.push((
                ObsSource::Steam,
                library.join(r"steamapps\common").join(dir),
            ));
        }
    }

    let mut seen = BTreeSet::new();
    let mut installs = Vec::new();
    for (source, path) in candidates {
        let exe = path.join(r"bin\64bit\obs64.exe");
        if !exe.is_file() {
            continue;
        }
        let key = fs::canonicalize(&path)
            .unwrap_or_else(|_| path.clone())
            .to_string_lossy()
            .to_lowercase();
        if !seen.insert(key) {
            continue;
        }
        installs.push(ObsInstall {
            source,
            version: file_version(&exe).ok().flatten(),
            running: LoadedModules
                .is_loaded(&exe.to_string_lossy())
                .unwrap_or(false),
            path,
        });
    }
    (installs, problems)
}

fn steam_libraries(roots: impl Iterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut libraries = Vec::new();
    for root in roots {
        libraries.push(root.clone());
        for file in [
            r"steamapps\libraryfolders.vdf",
            r"config\libraryfolders.vdf",
        ] {
            if let Ok(text) = fs::read_to_string(root.join(file)) {
                libraries.extend(vdf_values(&text, "path").into_iter().map(PathBuf::from));
            }
        }
    }
    let mut seen = BTreeSet::new();
    libraries.retain(|l| seen.insert(l.to_string_lossy().to_lowercase().replace('/', "\\")));
    libraries
}

pub(crate) fn view(root: &Path, source: &Path, last_result: Option<ObsResult>) -> ObsView {
    let (installs, detection_errors) = detect();
    ObsView {
        installs,
        detection_errors,
        plugins_dir: root.to_owned(),
        source: source.to_owned(),
        source_present: source.is_file(),
        plugin: plugin_state(root, source),
        last_result,
    }
}

#[cfg(test)]
mod tests {
    use std::fs::OpenOptions;
    use std::os::windows::fs::OpenOptionsExt;

    use super::*;
    use crate::testing::TempDir;

    #[test]
    fn install_update_and_remove() {
        let temp = TempDir::new("obs");
        let root = temp.path().join("plugins");
        let source = temp.path().join(SOURCE_NAME);
        fs::write(&source, b"v1").unwrap();
        let state = || plugin_state(&root, &source);
        assert_eq!(state(), PluginState::NotInstalled);

        let target = root.join(r"wavesprig\wavesprig.dll");
        assert_eq!(
            install(&root, &source),
            ObsResult::Installed {
                path: target.clone()
            }
        );
        assert_eq!(fs::read(&target).unwrap(), b"v1");
        assert_eq!(state(), PluginState::Current);
        assert_eq!(install(&root, &source), ObsResult::AlreadyCurrent);

        fs::write(&source, b"v2").unwrap();
        assert_eq!(state(), PluginState::Outdated);
        assert_eq!(
            install(&root, &source),
            ObsResult::Updated {
                path: target.clone()
            }
        );
        assert_eq!(fs::read(&target).unwrap(), b"v2");

        assert_eq!(remove(&root), ObsResult::Removed);
        assert!(!root.join(MODULE).exists());
        assert_eq!(remove(&root), ObsResult::NotInstalled);
        assert!(root.is_dir());
    }

    #[test]
    fn remove_waits_for_transient_files() {
        let temp = TempDir::new("obs-transient");
        let root = temp.path().join("plugins");
        let source = temp.path().join(SOURCE_NAME);
        fs::write(&source, b"v1").unwrap();
        assert!(install(&root, &source).succeeded());
        let foreign = plugin_path(&root).with_extension("DLL.tmp");
        fs::write(&foreign, b"copy").unwrap();
        let scanner = thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            fs::remove_file(foreign).unwrap();
        });
        assert_eq!(remove(&root), ObsResult::Removed);
        scanner.join().unwrap();
        assert!(!root.join(MODULE).exists());
    }

    #[test]
    fn file_in_use_is_reported_and_left_intact() {
        let temp = TempDir::new("obs-busy");
        let root = temp.path().join("plugins");
        let source = temp.path().join(SOURCE_NAME);
        fs::write(&source, b"v1").unwrap();
        assert!(install(&root, &source).succeeded());
        let target = plugin_path(&root);
        // 只允许读共享（FILE_SHARE_READ），像已加载的映像一样拒绝写入与删除。
        let held = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&target)
            .unwrap();
        fs::write(&source, b"v2").unwrap();
        let in_use = ObsResult::Failed(ObsError::InUse {
            path: target.clone(),
        });
        assert_eq!(install(&root, &source), in_use);
        assert_eq!(remove(&root), in_use);
        drop(held);
        assert_eq!(fs::read(&target).unwrap(), b"v1");
        let names: Vec<_> = fs::read_dir(target.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, [std::ffi::OsString::from("wavesprig.dll")]);
    }

    #[test]
    fn missing_source_is_explained() {
        let temp = TempDir::new("obs-missing");
        let result = install(&temp.path().join("plugins"), &temp.path().join(SOURCE_NAME));
        assert!(
            matches!(&result, ObsResult::Failed(ObsError::SourceMissing { error, .. })
                if error.code == Some(0x8007_0002)),
            "{result:?}"
        );
    }

    #[test]
    fn vdf_values_are_parsed_by_structure() {
        let text = r#""libraryfolders"
{
	"0"
	{
		"path"		"C:\\Program Files (x86)\\Steam"
		"label"		"path"
		"apps" { "1905180" "1" }
	}
	"1" { "path" "D:\\SteamLibrary" "label" "" }
}"#;
        assert_eq!(
            vdf_values(text, "path"),
            [r"C:\Program Files (x86)\Steam", r"D:\SteamLibrary"]
        );
        let acf =
            "\"AppState\"\n{\n\t\"appid\"\t\t\"1905180\"\n\t\"installdir\"\t\t\"OBS Studio\"\n}";
        assert_eq!(vdf_values(acf, "installdir"), ["OBS Studio"]);
        assert!(vdf_values("\"unterminated", "x").is_empty());
    }
}
