//! 设置的编辑模型：编辑即时作用于监测会话，保存时原子写入；损坏的文件原样保留，由用户决定是否重置。

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use wavesprig_core::EndpointId;
use wavesprig_settings::{RouteSettings, Settings, SettingsError, SettingsWatcher};
use wavesprig_win::io_error;

use crate::model::{SettingsProblem, SettingsView};

pub(crate) struct SettingsModel {
    watcher: SettingsWatcher,
    saved: Settings,
    current: Settings,
    problem: Option<SettingsProblem>,
    changed_on_disk: bool,
}

impl SettingsModel {
    pub(crate) fn load(path: impl Into<PathBuf>) -> Self {
        let watcher = SettingsWatcher::new(path);
        let mut model = Self {
            saved: Settings::default(),
            current: Settings::default(),
            problem: None,
            changed_on_disk: false,
            watcher,
        };
        model.apply(Settings::load(model.watcher.path()));
        model
    }

    fn path(&self) -> &Path {
        self.watcher.path()
    }

    fn apply(&mut self, loaded: Result<Settings, SettingsError>) {
        match loaded {
            Ok(settings) => {
                self.saved = settings.clone();
                self.current = settings;
                self.problem = None;
                self.changed_on_disk = false;
            }
            Err(e @ SettingsError::Corrupt { .. }) => {
                self.problem = Some(SettingsProblem::Corrupt(e.to_string()));
            }
            Err(e) => self.problem = Some(SettingsProblem::Unreadable(e.to_string())),
        }
    }

    pub(crate) fn view(&self) -> SettingsView {
        SettingsView {
            path: self.path().to_owned(),
            current: self.current.clone(),
            dirty: self.dirty(),
            problem: self.problem.clone(),
            changed_on_disk: self.changed_on_disk,
        }
    }

    fn dirty(&self) -> bool {
        self.current != self.saved
    }

    pub(crate) fn route(&self, endpoint: EndpointId) -> RouteSettings {
        self.current.route(endpoint)
    }

    pub(crate) fn edit(&mut self, endpoint: EndpointId, mut route: RouteSettings) {
        route.normalize();
        self.current.endpoints.insert(endpoint, route);
    }

    /// 文件无法读取时拒绝保存，以免覆盖它；须先 [`Self::reset`]。
    pub(crate) fn save(&mut self) -> Result<(), SettingsProblem> {
        if let Some(problem @ (SettingsProblem::Corrupt(_) | SettingsProblem::Unreadable(_))) =
            &self.problem
        {
            return Err(problem.clone());
        }
        match self.current.save(self.path()) {
            Ok(()) => {
                self.saved.clone_from(&self.current);
                self.problem = None;
                self.changed_on_disk = false;
                // 以刚写入的文件为基准，不把自己的保存当作外部修改。
                self.watcher = SettingsWatcher::new(self.path());
                Ok(())
            }
            Err(e) => {
                let problem = SettingsProblem::SaveFailed(e.to_string());
                self.problem = Some(problem.clone());
                Err(problem)
            }
        }
    }

    pub(crate) fn revert(&mut self) {
        self.watcher = SettingsWatcher::new(self.path());
        let loaded = Settings::load(self.path());
        if loaded.is_err() {
            self.current.clone_from(&self.saved);
        }
        self.apply(loaded);
    }

    pub(crate) fn reset(&mut self) -> Result<Option<PathBuf>, SettingsProblem> {
        let path = self.path().to_owned();
        let backup = path.exists().then(|| {
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            path.with_file_name(format!("settings.bad-{stamp}.json"))
        });
        if let Some(backup) = &backup {
            fs::rename(&path, backup).map_err(|e| {
                // 原文件还没有备份，仍须拒绝保存。
                let problem = SettingsProblem::Unreadable(
                    io_error(format!("back up {}", path.display()), &e).to_string(),
                );
                self.problem = Some(problem.clone());
                problem
            })?;
        }
        self.problem = None;
        self.current = Settings::default();
        self.save()?;
        Ok(backup)
    }

    /// 外部修改也可能只改变冲突或错误提示，仍须发布快照。
    pub(crate) fn poll(&mut self) -> bool {
        let Some(loaded) = self.watcher.poll() else {
            return false;
        };
        if self.dirty() {
            self.changed_on_disk = true;
        } else {
            self.apply(loaded);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::os::windows::fs::OpenOptionsExt;

    use wavesprig_core::OutputLayout;

    use super::*;

    const EP: EndpointId = EndpointId::from_u128(7);

    #[test]
    fn edit_save_and_revert() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("settings.json");
        let mut model = SettingsModel::load(&path);
        assert_eq!(model.view().problem, None);
        assert!(!model.dirty());

        model.edit(
            EP,
            RouteSettings {
                output_layout: OutputLayout::Surround51,
                latency_ms: 9999,
                ..RouteSettings::default()
            },
        );
        let route = model.route(EP);
        assert_eq!(route.latency_ms, 500);
        assert!(model.dirty());
        assert!(!path.exists(), "editing must not write the file");
        model.save().unwrap();
        assert!(!model.dirty());
        assert_eq!(Settings::load(&path).unwrap().route(EP), route);
        assert!(!model.poll(), "our own save is not an external change");

        model.edit(EP, RouteSettings::default());
        model.revert();
        assert_eq!(model.route(EP), route);
        assert!(!model.dirty());
    }

    #[test]
    fn external_changes_reload_only_when_clean() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("settings.json");
        let mut model = SettingsModel::load(&path);
        let mut outside = Settings::default();
        outside.endpoints.insert(
            EP,
            RouteSettings {
                output_gain_db: 6.0,
                ..RouteSettings::default()
            },
        );
        outside.save(&path).unwrap();
        assert!(model.poll());
        assert_eq!(model.route(EP).output_gain_db, 6.0);

        model.edit(
            EP,
            RouteSettings {
                output_gain_db: -6.0,
                ..RouteSettings::default()
            },
        );
        outside.endpoints.clear();
        outside.save(&path).unwrap();
        assert!(model.poll());
        let view = model.view();
        assert!(view.changed_on_disk && view.dirty);
        assert_eq!(model.route(EP).output_gain_db, -6.0);
    }

    #[test]
    fn corrupt_file_is_kept_until_reset() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("settings.json");
        let mut model = SettingsModel::load(&path);
        fs::write(&path, b"{ broken").unwrap();
        assert!(model.poll());
        let reloaded = SettingsModel::load(&path);
        assert_eq!(model.view().problem, reloaded.view().problem);
        assert!(matches!(
            model.view().problem,
            Some(SettingsProblem::Corrupt(_))
        ));
        model.edit(EP, RouteSettings::default());
        assert!(model.save().is_err());
        assert_eq!(fs::read(&path).unwrap(), b"{ broken");

        // 被其他程序占用时无法备份；占用解除后仍不能直接保存。
        let held = File::options()
            .read(true)
            .share_mode(1)
            .open(&path)
            .unwrap();
        assert!(model.reset().is_err());
        drop(held);
        assert!(model.save().is_err());
        assert_eq!(fs::read(&path).unwrap(), b"{ broken");

        let backup = model.reset().unwrap().unwrap();
        assert_eq!(fs::read(&backup).unwrap(), b"{ broken");
        assert_eq!(Settings::load(&path).unwrap(), Settings::default());
        assert_eq!(model.view().problem, None);
        assert!(!model.dirty());
    }
}
