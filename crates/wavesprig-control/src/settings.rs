//! 设置的编辑模型：编辑即时作用于监测会话，保存时原子写入；损坏的文件原样保留，由用户决定是否重置。

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use wavesprig_core::EndpointId;
use wavesprig_settings::{RouteSettings, Settings, SettingsError, Watcher};
use wavesprig_win::io_error;

use crate::model::{RouteEdit, SettingsProblem, SettingsView};

pub(crate) struct SettingsModel {
    watcher: Watcher<Settings>,
    // 最近成功读取或写入的磁盘基准，冲突时也必须更新。
    saved: Settings,
    current: Settings,
    problem: Option<SettingsProblem>,
    changed_on_disk: bool,
    disk_revision: u64,
}

impl RouteEdit {
    pub fn apply(self, route: &mut RouteSettings) {
        match self {
            Self::Layout(layout) => route.output_layout = layout,
            Self::Center(db) => route.center_gain_db = db,
            Self::Surround(db) => route.surround_gain_db = db,
            Self::Lfe(db) => route.lfe_gain_db = db,
            Self::Output(db) => route.output_gain_db = db,
            Self::Limiter(enabled) => route.limiter.enabled = enabled,
            Self::Ceiling(db) => route.limiter.ceiling_db = db,
            Self::Latency(ms) => route.latency_ms = ms,
            Self::Follow(follow) => route.volume_follow = follow,
            Self::Reset => *route = RouteSettings::default(),
        }
        route.normalize();
    }
}

impl SettingsModel {
    pub(crate) fn load(path: impl Into<PathBuf>) -> Self {
        let (watcher, loaded) = Watcher::<Settings>::load(path);
        let mut model = Self {
            saved: Settings::default(),
            current: Settings::default(),
            problem: None,
            changed_on_disk: false,
            disk_revision: 0,
            watcher,
        };
        model.apply(loaded, false);
        model
    }

    fn path(&self) -> &Path {
        self.watcher.path()
    }

    fn apply(&mut self, loaded: Result<Settings, SettingsError>, keep_edits: bool) {
        self.disk_revision += 1;
        self.changed_on_disk = false;
        match loaded {
            Ok(settings) => {
                self.saved = settings;
                if !keep_edits {
                    self.current.clone_from(&self.saved);
                }
                self.problem = None;
                self.changed_on_disk = self.dirty();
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
            disk_revision: self.disk_revision,
        }
    }

    fn dirty(&self) -> bool {
        self.current != self.saved
    }

    pub(crate) fn route(&self, endpoint: EndpointId) -> RouteSettings {
        self.current.route(endpoint)
    }

    pub(crate) fn edit(&mut self, endpoint: EndpointId, edit: RouteEdit) -> bool {
        let mut route = self.route(endpoint);
        edit.apply(&mut route);
        let changed =
            if route == RouteSettings::default() && !self.saved.endpoints.contains_key(&endpoint) {
                self.current.endpoints.remove(&endpoint).is_some()
            } else {
                self.current.endpoints.insert(endpoint, route) != Some(route)
            };
        self.changed_on_disk = self.changed_on_disk && self.dirty();
        changed
    }

    fn requires_reset(&self) -> bool {
        self.problem
            .as_ref()
            .is_some_and(SettingsProblem::requires_reset)
    }

    fn matches_disk(&mut self, revision: u64) -> bool {
        if let Some(loaded) = self.watcher.poll() {
            self.apply(loaded, self.dirty());
        }
        revision == self.disk_revision
    }

    pub(crate) fn save(&mut self, disk_revision: u64) {
        if self.matches_disk(disk_revision) && !self.requires_reset() && self.dirty() {
            self.write();
        }
    }

    fn write(&mut self) {
        match self.watcher.save(&self.current) {
            Ok(()) => {
                self.disk_revision += 1;
                self.saved.clone_from(&self.current);
                self.problem = None;
                self.changed_on_disk = false;
            }
            Err(e) => self.problem = Some(SettingsProblem::SaveFailed(e.to_string())),
        }
    }

    pub(crate) fn revert(&mut self) {
        let loaded = self.watcher.reload();
        if loaded.is_err() {
            self.current.clone_from(&self.saved);
        }
        self.apply(loaded, false);
    }

    pub(crate) fn reset(&mut self, disk_revision: u64) {
        if !self.matches_disk(disk_revision) || !self.requires_reset() {
            return;
        }
        let path = self.path();
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let backup = path.with_file_name(format!("settings.bad-{stamp}.json"));
        if let Err(e) = fs::rename(path, backup)
            && e.kind() != ErrorKind::NotFound
        {
            // 原文件还没有备份，仍须拒绝保存。
            let error = io_error(format_args!("back up {}", path.display()), &e);
            self.problem = Some(SettingsProblem::Unreadable(error.to_string()));
            return;
        }
        // 备份已改变磁盘状态，即使随后写入失败，旧请求也应失效。
        self.disk_revision += 1;
        self.current = Settings::default();
        self.write();
    }

    /// 外部修改也可能只改变冲突或错误提示，仍须发布快照。
    pub(crate) fn poll(&mut self) -> bool {
        let Some(loaded) = self.watcher.poll() else {
            return false;
        };
        self.apply(loaded, self.dirty());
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

    fn write_gain(path: &Path, gain: f32) -> Settings {
        let mut settings = Settings::default();
        settings.endpoints.entry(EP).or_default().output_gain_db = gain;
        settings.save(path).unwrap();
        settings
    }

    #[test]
    fn edits_are_normalized_and_saved_only_on_request() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("settings.json");
        let mut model = SettingsModel::load(&path);
        let revision = model.view().disk_revision;
        model.edit(EP, RouteEdit::Output(-3.0));
        model.edit(EP, RouteEdit::Reset);
        assert!(!model.dirty());

        model.edit(EP, RouteEdit::Layout(OutputLayout::Surround51));
        model.edit(EP, RouteEdit::Latency(9999));
        assert!(!model.edit(EP, RouteEdit::Latency(u32::MAX)));
        let route = model.route(EP);
        assert_eq!(route.output_layout, OutputLayout::Surround51);
        assert_eq!(route.latency_ms, 500);
        assert!(!path.exists());

        model.save(revision);
        assert!(!model.dirty());
        assert!(!model.poll());
        model.edit(EP, RouteEdit::Reset);
        model.save(revision);
        assert_eq!(Settings::load(&path).unwrap().route(EP), route);
        model.revert();
        assert_eq!(model.route(EP), route);
    }

    #[test]
    fn external_changes_reload_only_when_clean() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("settings.json");
        let mut model = SettingsModel::load(&path);
        let outside = write_gain(&path, 6.0);
        assert!(model.poll());
        assert_eq!(model.view().current, outside);
        model.edit(EP, RouteEdit::Output(-6.0));
        Settings::default().save(&path).unwrap();
        assert!(model.poll());
        assert_eq!(model.route(EP).output_gain_db, -6.0);
        model.revert();
        assert_eq!(model.view().current, Settings::default());
        assert!(!model.view().changed_on_disk);

        model.edit(EP, RouteEdit::Output(-6.0));
        fs::write(&path, b"{ broken").unwrap();
        model.save(model.view().disk_revision);
        assert_eq!(fs::read(&path).unwrap(), b"{ broken");
        assert!(!model.view().can_save());
        assert_eq!(model.route(EP).output_gain_db, -6.0);
        model.revert();
        assert!(!model.dirty());
        assert!(matches!(
            model.view().problem,
            Some(SettingsProblem::Corrupt(_))
        ));
    }

    #[test]
    fn an_external_change_must_be_seen_before_it_can_be_overwritten() {
        for polled in [true, false] {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join("settings.json");
            let preserve_timestamp = || {
                File::options()
                    .write(true)
                    .open(&path)
                    .unwrap()
                    .set_modified(UNIX_EPOCH)
                    .unwrap();
            };
            write_gain(&path, 3.0);
            preserve_timestamp();
            let mut model = SettingsModel::load(&path);
            model.edit(EP, RouteEdit::Output(-3.0));
            let revision = model.view().disk_revision;
            let outside = write_gain(&path, 6.0);
            preserve_timestamp();
            if polled {
                assert!(model.poll());
            }

            model.save(revision);
            assert_eq!(Settings::load(&path).unwrap(), outside);
            assert_eq!(model.route(EP).output_gain_db, -3.0);
            let conflict = model.view();
            assert!(conflict.changed_on_disk && conflict.can_save());

            model.save(conflict.disk_revision);
            assert_eq!(Settings::load(&path).unwrap(), conflict.current);
            assert!(!model.view().dirty);
            assert!(!model.view().changed_on_disk);
        }
    }

    #[test]
    fn failed_initial_or_revert_reads_recover_before_saving() {
        for reverting in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join("settings.json");
            let outside = write_gain(&path, 6.0);
            File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(UNIX_EPOCH)
                .unwrap();
            let model = reverting.then(|| SettingsModel::load(&path));
            let held = File::options()
                .read(true)
                .share_mode(0)
                .open(&path)
                .unwrap();
            let mut model = match model {
                Some(mut model) => {
                    model.edit(EP, RouteEdit::Output(-9.0));
                    model.revert();
                    assert!(!model.dirty());
                    model
                }
                None => SettingsModel::load(&path),
            };
            assert!(matches!(
                model.view().problem,
                Some(SettingsProblem::Unreadable(_))
            ));
            model.edit(EP, RouteEdit::Output(-3.0));
            let revision = model.view().disk_revision;
            model.save(revision);
            assert_eq!(model.view().disk_revision, revision);
            assert!(!model.poll());

            drop(held);
            model.save(revision);
            assert_eq!(Settings::load(&path).unwrap(), outside);
            assert_eq!(model.route(EP).output_gain_db, -3.0);
            let recovered = model.view();
            assert_eq!(recovered.problem, None);
            assert!(recovered.changed_on_disk && recovered.can_save());
            model.save(recovered.disk_revision);
            assert_eq!(Settings::load(&path).unwrap(), recovered.current);
            assert!(!model.dirty());
            assert!(!model.poll());
        }
    }

    #[test]
    fn restoring_defaults_after_a_conflict_uses_the_new_disk_baseline() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("settings.json");
        let mut model = SettingsModel::load(&path);
        model.edit(EP, RouteEdit::Output(-3.0));
        write_gain(&path, 6.0);
        assert!(model.poll());

        model.edit(EP, RouteEdit::Reset);
        assert_eq!(model.route(EP), RouteSettings::default());
        assert!(model.view().changed_on_disk && model.view().can_save());

        model.edit(EP, RouteEdit::Output(6.0));
        assert!(!model.dirty());
        assert!(!model.view().changed_on_disk);
    }

    #[test]
    fn reset_does_not_replace_a_repaired_file() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("settings.json");
        fs::write(&path, b"{ broken").unwrap();
        let mut model = SettingsModel::load(&path);
        let revision = model.view().disk_revision;
        let repaired = write_gain(&path, 6.0);

        model.reset(revision);
        assert_eq!(Settings::load(&path).unwrap(), repaired);
        assert_eq!(model.view().current, repaired);
        assert_eq!(model.view().problem, None);
    }

    #[test]
    fn corrupt_file_is_kept_until_reset() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("settings.json");
        let mut model = SettingsModel::load(&path);
        fs::write(&path, b"{ broken").unwrap();
        assert!(model.poll());
        assert!(matches!(
            model.view().problem,
            Some(SettingsProblem::Corrupt(_))
        ));
        model.edit(EP, RouteEdit::Output(6.0));
        model.save(model.view().disk_revision);
        assert_eq!(fs::read(&path).unwrap(), b"{ broken");

        let revision = model.view().disk_revision;
        fs::write(&path, b"{ still broken").unwrap();
        assert!(model.poll());
        model.reset(revision);
        assert_eq!(fs::read(&path).unwrap(), b"{ still broken");

        // 被其他程序占用时无法备份；占用解除后仍不能直接保存。
        let held = File::options()
            .read(true)
            .share_mode(1)
            .open(&path)
            .unwrap();
        let revision = model.view().disk_revision;
        model.reset(revision);
        assert!(matches!(
            model.view().problem,
            Some(SettingsProblem::Unreadable(_))
        ));
        assert_eq!(model.view().disk_revision, revision);
        drop(held);
        model.save(revision);
        assert_eq!(fs::read(&path).unwrap(), b"{ still broken");

        model.reset(revision);
        let backup = fs::read_dir(&temp)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|p| p.to_string_lossy().contains("settings.bad-"))
            .unwrap();
        assert_eq!(fs::read(backup).unwrap(), b"{ still broken");
        assert_eq!(Settings::load(&path).unwrap(), Settings::default());
        assert_eq!(model.view().problem, None);
        assert!(!model.dirty());
        assert!(!model.poll());
    }
}
