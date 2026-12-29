//! 应用更新：从 GitHub Releases 检查新版本，经用户确认后下载并替换当前程序，不提权。

use std::fs::{self, File};
use std::io::{self, ErrorKind, Seek, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use serde::Deserialize;
use sha2::{Digest, Sha256};
use tempfile::{NamedTempFile, TempPath};
use wavesprig_deploy::ports::PortError;
use wavesprig_win::{http_get, io_error, port_error, system_folder};

use crate::model::{Release, UpdateError, UpdateState, UpdateView, Version};
use crate::preferences::UpdatePreferences;

const LATEST_RELEASE: &str = "https://api.github.com/repos/HMBSbige/wavesprig/releases/latest";
const RELEASES: &str = "https://github.com/HMBSbige/wavesprig/releases";
const RELEASE_INFO_LIMIT: u64 = 1024 * 1024;
const CHECK_INTERVAL: Duration = Duration::from_hours(24);
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(10);
const PACKAGED_EXE: &str = "wavesprig.exe";
const DELETE: u32 = 0x0001_0000;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 参数与语义同 [`http_get`]。
pub(crate) type Http = dyn Fn(
        &str,
        u64,
        &AtomicBool,
        &mut dyn FnMut(&[u8]) -> Result<(), PortError>,
    ) -> Result<(), PortError>
    + Send
    + Sync;

#[derive(Clone)]
pub(crate) struct Config {
    pub(crate) http: Arc<Http>,
    pub(crate) exe: PathBuf,
}

impl Config {
    pub(crate) fn system() -> Result<Self, String> {
        Ok(Self {
            http: Arc::new(|url, limit, cancelled, receive| {
                http_get(url, limit, cancelled, receive)
            }),
            exe: std::env::current_exe().map_err(|e| format!("locate the executable: {e}"))?,
        })
    }
}

pub(crate) enum Event {
    Checked(Result<Release, PortError>),
    Install(UpdateState),
}

type Notify = dyn Fn(Event) + Send + Sync;

/// 释放时取消并等待线程，避免退出时把替换留在半途。
struct Job {
    cancelled: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Job {
    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

pub(crate) struct Updater {
    config: Config,
    notify: Arc<Notify>,
    view: UpdateView,
    /// 已知有新版本时为空：版本信息不保存，下次启动须重新检查才能提示。
    checked_at: Option<SystemTime>,
    /// 旧文件清理的截止时间：旧版启动新版后可能尚未退出，此时还删不掉。
    cleanup_until: Option<Instant>,
    job: Option<Job>,
}

impl Updater {
    pub(crate) fn new(
        config: Config,
        preferences: &UpdatePreferences,
        notify: impl Fn(Event) + Send + Sync + 'static,
    ) -> Self {
        Self {
            config,
            notify: Arc::new(notify),
            view: UpdateView {
                auto_check: preferences.auto_check,
                state: UpdateState::default(),
            },
            checked_at: preferences.checked_at,
            cleanup_until: Some(Instant::now() + CLEANUP_TIMEOUT),
            job: None,
        }
    }

    pub(crate) fn view(&self) -> &UpdateView {
        &self.view
    }

    pub(crate) fn preferences(&self) -> UpdatePreferences {
        UpdatePreferences {
            auto_check: self.view.auto_check,
            checked_at: self.checked_at,
        }
    }

    pub(crate) fn set_auto_check(&mut self, enabled: bool) {
        self.view.auto_check = enabled;
    }

    /// 定期调用：清理旧文件，到期时自动检查。返回是否开始了检查。
    pub(crate) fn poll(&mut self) -> bool {
        self.clean_up();
        self.view.auto_check
            && self.view.state.release().is_none()
            && check_due(self.checked_at, SystemTime::now())
            && self.check(false)
    }

    pub(crate) fn check(&mut self, manual: bool) -> bool {
        let state = &mut self.view.state;
        if !state.can_check() {
            return false;
        }
        // 自动检查途中改为手动时沿用同一请求，失败后才会提示。
        if let UpdateState::Checking { manual: shown, .. } = state {
            *shown |= manual;
            return false;
        }
        *state = UpdateState::Checking {
            manual,
            known: state.release().cloned(),
        };
        let http = Arc::clone(&self.config.http);
        let spawned =
            self.spawn(move |cancelled, notify| notify(Event::Checked(latest(&*http, cancelled))));
        if let Err(error) = spawned {
            self.handle(Event::Checked(Err(error)));
        }
        true
    }

    /// 能否安装由 [`crate::ControlState::can_install_update`] 判断。
    pub(crate) fn install(&mut self) {
        let Some(release) = self.view.state.release().cloned() else {
            return;
        };
        self.cleanup_until = None;
        self.view.state = UpdateState::Downloading {
            release: release.clone(),
            received: 0,
        };
        let (http, exe) = (Arc::clone(&self.config.http), self.config.exe.clone());
        let spawned = self.spawn({
            let release = release.clone();
            move |cancelled, notify| {
                let report = |state| notify(Event::Install(state));
                let result = install(&*http, &exe, release, cancelled, report);
                report(result);
            }
        });
        if let Err(error) = spawned {
            self.view.state = UpdateState::InstallFailed {
                release,
                error: UpdateError::Failed(error),
            };
        }
    }

    /// 只发出请求；是否取消成功以线程返回的状态为准。
    pub(crate) fn cancel(&self) {
        if self.view.state.installing()
            && let Some(job) = &self.job
        {
            job.cancel();
        }
    }

    pub(crate) fn handle(&mut self, event: Event) {
        match event {
            Event::Checked(result) => {
                // 检查途中开始安装时，检查结果作废。
                let UpdateState::Checking { manual, known } = &mut self.view.state else {
                    return;
                };
                self.view.state = match result {
                    Ok(release) if release.version > Version::current() => {
                        UpdateState::Available(release)
                    }
                    Ok(_) => UpdateState::UpToDate,
                    Err(error) if *manual => UpdateState::CheckFailed {
                        error,
                        known: known.take(),
                    },
                    Err(_) => known
                        .take()
                        .map_or_else(UpdateState::default, UpdateState::Available),
                };
                self.checked_at = self.view.state.release().is_none().then(SystemTime::now);
            }
            Event::Install(state) => self.view.state = state,
        }
    }

    pub(crate) fn stop_job(&mut self) {
        self.job = None;
    }

    fn spawn(
        &mut self,
        work: impl FnOnce(&AtomicBool, &Notify) + Send + 'static,
    ) -> Result<(), PortError> {
        self.stop_job();
        let cancelled = Arc::new(AtomicBool::new(false));
        let thread = thread::Builder::new()
            .name("wavesprig-update".into())
            .spawn({
                let (cancelled, notify) = (Arc::clone(&cancelled), Arc::clone(&self.notify));
                move || work(&cancelled, &*notify)
            })
            .map_err(|e| io_error("spawn thread", &e))?;
        self.job = Some(Job {
            cancelled,
            thread: Some(thread),
        });
        Ok(())
    }

    fn clean_up(&mut self) {
        let Some(deadline) = self.cleanup_until else {
            return;
        };
        let in_use = fs::remove_file(replaced_path(&self.config.exe))
            .is_err_and(|e| e.kind() != ErrorKind::NotFound);
        if !in_use || Instant::now() >= deadline {
            self.cleanup_until = None;
        }
    }
}

/// 上次检查时间晚于现在，说明系统时间被回拨过，按到期处理。
fn check_due(checked_at: Option<SystemTime>, now: SystemTime) -> bool {
    checked_at
        .and_then(|at| now.duration_since(at).ok())
        .is_none_or(|elapsed| elapsed >= CHECK_INTERVAL)
}

impl Version {
    #[expect(
        clippy::expect_used,
        reason = "workspace 版本固定为三段数字，不合格式时测试即失败"
    )]
    fn current() -> Self {
        Self::parse(env!("CARGO_PKG_VERSION")).expect("package version has three numbers")
    }

    fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split('.');
        let mut version = [0; 3];
        for number in &mut version {
            let part = parts.next()?;
            if (part.len() > 1 && part.starts_with('0'))
                || !part.bytes().all(|byte| byte.is_ascii_digit())
            {
                return None;
            }
            *number = part.parse().ok()?;
        }
        parts.next().is_none().then_some(Self(version))
    }
}

impl Release {
    pub fn page(&self) -> String {
        format!("{RELEASES}/tag/v{}", self.version)
    }

    fn url(&self) -> String {
        let version = self.version;
        format!("{RELEASES}/download/v{version}/{}", package_name(version))
    }
}

fn package_name(version: Version) -> String {
    format!("WaveSprig-{version}-win-x64.zip")
}

fn latest(http: &Http, cancelled: &AtomicBool) -> Result<Release, PortError> {
    let mut json = Vec::new();
    http(
        LATEST_RELEASE,
        RELEASE_INFO_LIMIT,
        cancelled,
        &mut |chunk| {
            json.extend_from_slice(chunk);
            Ok(())
        },
    )?;
    parse_release(&json)
}

fn parse_release(json: &[u8]) -> Result<Release, PortError> {
    #[derive(Deserialize)]
    struct Latest {
        tag_name: String,
        assets: Vec<Asset>,
    }
    #[derive(Deserialize)]
    struct Asset {
        name: String,
        digest: Option<String>,
        size: u64,
    }

    let latest: Latest = serde_json::from_slice(json)
        .map_err(|e| PortError::other(format!("parse the latest release: {e}")))?;
    let tag = &latest.tag_name;
    let version = tag
        .strip_prefix('v')
        .and_then(Version::parse)
        .ok_or_else(|| PortError::other(format!("unexpected release tag {tag}")))?;
    let name = package_name(version);
    let asset = latest
        .assets
        .into_iter()
        .find(|asset| asset.name == name)
        .ok_or_else(|| PortError::other(format!("release {tag} has no {name}")))?;
    let sha256 = asset
        .digest
        .as_deref()
        .and_then(|digest| digest.strip_prefix("sha256:"))
        .filter(|digest| digest.len() == 64)
        .and_then(|digest| {
            let mut bytes = [0; 32];
            for (byte, [high, low]) in bytes.iter_mut().zip(digest.as_bytes().as_chunks::<2>().0) {
                *byte =
                    (char::from(*high).to_digit(16)? * 16 + char::from(*low).to_digit(16)?) as u8;
            }
            Some(bytes)
        })
        .ok_or_else(|| PortError::other(format!("{name} has no valid SHA-256 digest")))?;
    Ok(Release {
        version,
        size: asset.size,
        sha256,
    })
}

fn install(
    http: &Http,
    exe: &Path,
    release: Release,
    cancelled: &AtomicBool,
    progress: impl Fn(UpdateState),
) -> UpdateState {
    if let Err(error) = restore(exe) {
        return UpdateState::InstallFailed { release, error };
    }
    let staged = stage(http, exe, &release, cancelled, progress);
    if cancelled.load(Ordering::Relaxed) {
        return UpdateState::Available(release);
    }
    match staged.and_then(|new| replace(exe, new)) {
        Ok(()) => UpdateState::Installed,
        Err(error) => UpdateState::InstallFailed { release, error },
    }
}

/// 新程序放在当前程序旁边，保证同卷可以改名。
fn stage(
    http: &Http,
    exe: &Path,
    release: &Release,
    cancelled: &AtomicBool,
    progress: impl Fn(UpdateState),
) -> Result<TempPath, UpdateError> {
    let dir = exe.parent().unwrap_or(exe);
    let mut package = create_package(exe, dir)?;
    download(http, release, &mut package, cancelled, |received| {
        progress(UpdateState::Downloading {
            release: release.clone(),
            received,
        });
    })
    .map_err(UpdateError::Download)?;
    progress(UpdateState::Installing(release.clone()));
    extract(package, dir).map_err(UpdateError::Failed)
}

/// 下载前就确认替换所需的权限：给程序改名，以及在旁边新建文件。
fn create_package(exe: &Path, dir: &Path) -> Result<File, UpdateError> {
    File::options()
        .access_mode(DELETE)
        .open(exe)
        .and_then(|_| tempfile::tempfile_in(dir))
        .map_err(|e| match e.kind() {
            ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => {
                UpdateError::NotWritable {
                    dir: dir.to_owned(),
                }
            }
            _ => UpdateError::Failed(io_error(format_args!("write to {}", dir.display()), &e)),
        })
}

fn download(
    http: &Http,
    release: &Release,
    package: &mut File,
    cancelled: &AtomicBool,
    progress: impl Fn(u64),
) -> Result<(), PortError> {
    let url = release.url();
    let mut hasher = Sha256::new();
    let mut received = 0;
    let mut reported = Instant::now();
    http(&url, release.size, cancelled, &mut |chunk| {
        package
            .write_all(chunk)
            .map_err(|e| io_error("save the package", &e))?;
        hasher.update(chunk);
        received += chunk.len() as u64;
        if reported.elapsed() >= PROGRESS_INTERVAL {
            reported = Instant::now();
            progress(received);
        }
        Ok(())
    })?;
    if received != release.size || hasher.finalize() != release.sha256 {
        return Err(PortError::other(format!(
            "{url}: size or SHA-256 does not match the release"
        )));
    }
    Ok(())
}

fn extract(mut package: File, dir: &Path) -> Result<TempPath, PortError> {
    let failed = |e: io::Error| io_error(format_args!("extract {PACKAGED_EXE}"), &e);
    let tar = system_folder()
        .map_err(|e| port_error("locate the system folder", &e))?
        .join("tar.exe");
    package.rewind().map_err(failed)?;
    let new = NamedTempFile::new_in(dir).map_err(failed)?;
    let output = Command::new(&tar)
        .args(["-xOf", "-", PACKAGED_EXE])
        .stdin(package)
        .stdout(new.reopen().map_err(failed)?)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| io_error(format_args!("run {}", tar.display()), &e))?;
    if !output.status.success() {
        return Err(PortError::other(format!(
            "extract {PACKAGED_EXE}: {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    // 改名前落盘，避免断电后留下不完整的程序。
    new.as_file().sync_all().map_err(failed)?;
    Ok(new.into_temp_path())
}

fn replaced_path(exe: &Path) -> PathBuf {
    exe.with_added_extension("replaced")
}

/// 运行中的程序不能覆盖，但可以改名。
fn replace(exe: &Path, new: TempPath) -> Result<(), UpdateError> {
    fs::rename(exe, replaced_path(exe)).map_err(|e| UpdateError::Failed(rename_error(exe, &e)))?;
    new.persist(exe).map_err(|e| {
        let error = UpdateError::Failed(rename_error(&e.path, &e.error));
        restore(exe).err().unwrap_or(error)
    })
}

/// 替换失败后把旧程序改回原名；上次没能改回的，下次更新前再试。
fn restore(exe: &Path) -> Result<(), UpdateError> {
    let backup = replaced_path(exe);
    if exe.exists() || !backup.exists() {
        return Ok(());
    }
    fs::rename(&backup, exe).map_err(|e| UpdateError::NotRestored {
        error: rename_error(&backup, &e),
        backup,
    })
}

fn rename_error(path: &Path, error: &io::Error) -> PortError {
    io_error(format_args!("rename {}", path.display()), error)
}

#[cfg(test)]
mod tests;
