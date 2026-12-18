//! 检测安装版与 Steam 版 OBS。插件独立安装到 ProgramData，不要求已安装 OBS。

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use wavesprig_deploy::ports::{ModuleProbe, PortError};
use wavesprig_win::{
    Hive, LoadedModules, RegistryView, file_version, io_error, port_error, read_registry_string,
};

use crate::model::{ObsError, ObsInstall, ObsResult, ObsSource, ObsView, PluginState};

/// 插件模块名：OBS 按 DLL 文件名识别模块。
const MODULE: &str = "wavesprig";
const STEAM_APP: &str = "1905180";

pub(crate) struct Plugin {
    path: PathBuf,
    data: &'static [u8],
}

impl Plugin {
    pub(crate) fn system(data: &'static [u8]) -> Option<Self> {
        let root = std::env::var_os("ProgramData").filter(|v| !v.is_empty())?;
        Some(Self::new(
            &Path::new(&root).join(r"obs-studio\plugins"),
            data,
        ))
    }

    pub(crate) fn new(root: &Path, data: &'static [u8]) -> Self {
        Self {
            path: root.join(MODULE).join(format!("{MODULE}.dll")),
            data,
        }
    }

    #[expect(
        clippy::expect_used,
        reason = "Plugin::new 总在模块目录下追加 DLL 文件名，之后路径不变"
    )]
    fn dir(&self) -> &Path {
        self.path.parent().expect("plugin has a module directory")
    }

    fn state(&self) -> PluginState {
        match fs::read(&self.path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => PluginState::NotInstalled,
            Ok(actual) if actual == self.data => PluginState::Current,
            _ => PluginState::Outdated,
        }
    }

    pub(crate) fn view(&self, last_result: Option<ObsResult>) -> ObsView {
        let (installs, detection_errors) = detect();
        ObsView {
            installs,
            detection_errors,
            plugin_dir: self.dir().to_owned(),
            plugin: self.state(),
            last_result,
        }
    }

    pub(crate) fn install(&self) -> ObsResult {
        let state = self.state();
        if state == PluginState::Current {
            return ObsResult::AlreadyCurrent;
        }
        if let Err(e) = wavesprig_win::replace_dll(&self.path, self.data) {
            return self.failed(e);
        }
        let path = self.path.clone();
        if state == PluginState::Outdated {
            ObsResult::Updated { path }
        } else {
            ObsResult::Installed { path }
        }
    }

    pub(crate) fn remove(&self) -> ObsResult {
        let result = match fs::remove_file(&self.path) {
            Ok(()) => ObsResult::Removed,
            Err(e) if e.kind() == io::ErrorKind::NotFound => ObsResult::NotInstalled,
            Err(e) => {
                return self.failed(io_error(format_args!("remove {}", self.path.display()), &e));
            }
        };
        prune(self.dir());
        result
    }

    fn failed(&self, error: PortError) -> ObsResult {
        let path = self.path.clone();
        ObsResult::Failed(
            if LoadedModules
                .is_loaded(&path.to_string_lossy())
                .unwrap_or(false)
            {
                ObsError::InUse { path }
            } else {
                ObsError::Write { path, error }
            },
        )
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
                problems.push(port_error(format!("read {path}"), &e));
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

#[cfg(test)]
mod tests {
    use std::fs::OpenOptions;
    use std::os::windows::fs::OpenOptionsExt;

    use super::*;

    #[test]
    fn install_update_and_remove() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("plugins");
        let v1 = Plugin::new(&root, b"v1");
        let v2 = Plugin::new(&root, b"v2");
        let target = root.join(r"wavesprig\wavesprig.dll");
        assert_eq!(v1.state(), PluginState::NotInstalled);
        assert_eq!(
            v1.install(),
            ObsResult::Installed {
                path: target.clone()
            }
        );
        assert_eq!(fs::read(&target).unwrap(), b"v1");
        assert_eq!(v1.install(), ObsResult::AlreadyCurrent);

        assert_eq!(v2.state(), PluginState::Outdated);
        assert_eq!(
            v2.install(),
            ObsResult::Updated {
                path: target.clone()
            }
        );
        assert_eq!(fs::read(&target).unwrap(), b"v2");

        assert_eq!(v2.remove(), ObsResult::Removed);
        assert!(!root.join(MODULE).exists());
        assert_eq!(v2.remove(), ObsResult::NotInstalled);
        assert!(root.is_dir());
    }

    #[test]
    fn remove_waits_for_transient_files() {
        let temp = tempfile::tempdir().unwrap();
        let plugin = Plugin::new(temp.path(), b"v1");
        assert!(plugin.install().succeeded());
        let foreign = plugin.path.with_extension("DLL.tmp");
        fs::write(&foreign, b"copy").unwrap();
        let scanner = thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            fs::remove_file(foreign).unwrap();
        });
        assert_eq!(plugin.remove(), ObsResult::Removed);
        scanner.join().unwrap();
        assert!(!plugin.dir().exists());
    }

    #[test]
    fn file_in_use_is_reported_and_left_intact() {
        let temp = tempfile::tempdir().unwrap();
        assert!(Plugin::new(temp.path(), b"v1").install().succeeded());
        let plugin = Plugin::new(temp.path(), b"v2");
        // 只允许读共享（FILE_SHARE_READ），像已加载的映像一样拒绝写入与删除。
        let held = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&plugin.path)
            .unwrap();
        let in_use = ObsResult::Failed(ObsError::InUse {
            path: plugin.path.clone(),
        });
        assert_eq!(plugin.install(), in_use);
        assert_eq!(plugin.remove(), in_use);
        drop(held);
        assert_eq!(fs::read(&plugin.path).unwrap(), b"v1");
        let names: Vec<_> = fs::read_dir(plugin.dir())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, [std::ffi::OsString::from("wavesprig.dll")]);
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
        assert_eq!(vdf_values("\"unterminated", "x"), Vec::<String>::new());
    }
}
