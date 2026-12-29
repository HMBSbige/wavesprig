//! 每端点枚举会话，订阅激活通知。首次枚举后，新发现且已活动的会话补报一次。
//! 其他登录用户的音频会话可能不可见，用未知活动会话阻止错误的唯一归属。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use wavesprig_core::{App, AppName, EndpointId, Qpc};
use wavesprig_identify::{Session, SessionActivated, SessionId, SessionState, Snapshot};
use windows::Win32::Foundation::{E_UNEXPECTED, S_OK};
use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::{
    AudioSessionDisconnectReason, AudioSessionState, AudioSessionStateExpired,
    AudioSessionStateInactive, IAudioSessionControl, IAudioSessionControl2, IAudioSessionEvents,
    IAudioSessionEvents_Impl, IAudioSessionManager2, IAudioSessionNotification,
    IAudioSessionNotification_Impl, ISimpleAudioVolume,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Performance::QueryPerformanceCounter;
use windows::Win32::System::RemoteDesktop::{
    ProcessIdToSessionId, WTS_CONNECTSTATE_CLASS, WTS_CURRENT_SERVER_HANDLE, WTS_SESSION_INFO_1W,
    WTSActive, WTSDisconnected, WTSEnumerateSessionsExW, WTSFreeMemoryExW,
    WTSTypeSessionInfoLevel1,
};
use windows::core::{BOOL, GUID, HRESULT, Interface, Owned, PCWSTR, Ref, implement};

use crate::Endpoints;
use crate::playback::RAW_PREVIEW_SESSION;

const OTHER_USERS_INTERVAL: Duration = Duration::from_secs(1);

fn qpc_now() -> Qpc {
    let mut ticks = 0;
    // SAFETY: 输出指针有效。
    _ = unsafe { QueryPerformanceCounter(&raw mut ticks) };
    Qpc::from_ticks(ticks.cast_unsigned())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Origin {
    SystemSounds,
    Process(u32),
    Unknown,
}

/// 系统提示音也可能返回多进程成功码；仅 S_OK 且非零的 PID 可用。
fn origin(system_sounds: HRESULT, process: HRESULT, pid: u32) -> windows::core::Result<Origin> {
    if system_sounds == S_OK {
        return Ok(Origin::SystemSounds);
    }
    // 查询失败时回滚本次枚举，不把临时错误缓存为该会话的永久来源。
    process.ok()?;
    Ok(if process == S_OK && pid != 0 {
        Origin::Process(pid)
    } else {
        Origin::Unknown
    })
}

/// 未知的状态值按活动处理：活动会话不会被排除，这是最保守的解读。
fn session_state(state: AudioSessionState) -> SessionState {
    if state == AudioSessionStateInactive {
        SessionState::Inactive
    } else if state == AudioSessionStateExpired {
        SessionState::Expired
    } else {
        SessionState::Active
    }
}

/// 只排除带专属标记的 RAW 试听；读取失败不能作为排除证据。
fn is_preview(control: &IAudioSessionControl) -> bool {
    // SAFETY: 会话控制接口有效，只读查询。
    unsafe { control.GetGroupingParam() }.is_ok_and(|group| group == RAW_PREVIEW_SESSION)
}

fn exe_name(raw: &[u16]) -> Option<AppName> {
    let name = raw.split(|&c| c == 0).next()?;
    AppName::new(&String::from_utf16(name).ok()?).ok()
}

/// 下一个会话标识，进程内所有扫描器共用，重建扫描器后也不复用。
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn allocate() -> SessionId {
    SessionId::new(NEXT_ID.fetch_add(1, Ordering::Relaxed))
}

#[derive(Default)]
struct Tracker {
    entries: HashMap<String, Tracked>,
}

struct Tracked {
    id: SessionId,
    seen: bool,
    fresh: bool,
    app: Option<App>,
    meter: Option<Meter>,
    watch: Option<Watch>,
}

impl Tracker {
    fn begin(&mut self) {
        self.entries.values_mut().for_each(|e| e.seen = false);
    }

    fn visit(&mut self, key: String) -> &mut Tracked {
        let entry = self.entries.entry(key).or_insert_with(|| Tracked {
            id: allocate(),
            seen: false,
            fresh: true,
            app: None,
            meter: None,
            watch: None,
        });
        entry.seen = true;
        entry
    }

    fn commit(&mut self) {
        self.entries.retain(|_, e| {
            e.fresh = false;
            e.seen
        });
    }

    fn rollback(&mut self) {
        self.entries.retain(|_, e| !e.fresh);
    }

    fn get(&self, id: SessionId) -> Option<&Tracked> {
        self.entries.values().find(|e| e.id == id)
    }
}

struct Meter {
    peak: IAudioMeterInformation,
    volume: ISimpleAudioVolume,
    audible: bool,
}

impl Meter {
    fn refresh(&mut self) {
        // SAFETY: 接口有效，只读查询。
        self.audible = unsafe {
            self.volume.GetMute().is_ok_and(|m| !m.as_bool())
                && self.volume.GetMasterVolume().is_ok_and(|v| v > 0.0)
        };
    }
}

impl Tracked {
    fn is_preview(&self) -> bool {
        self.watch.as_ref().is_some_and(|w| is_preview(&w.control))
    }

    fn update_meter(&mut self, control: &IAudioSessionControl2, state: SessionState) {
        if state == SessionState::Expired {
            self.meter = None;
            return;
        }
        if self.meter.is_none() {
            self.meter = meter(control);
        }
        if let Some(meter) = &mut self.meter {
            meter.refresh();
        }
    }
}

/// 注销会等待回调，持锁期间禁止调用 COM；晚到的回调通过 Arc 保持收件箱有效。
struct Inbox {
    rescan: AtomicBool,
    activated: Mutex<Vec<SessionActivated>>,
    wake: Box<dyn Fn() + Send + Sync>,
}

#[implement(IAudioSessionNotification)]
struct CreatedSink {
    inbox: Arc<Inbox>,
}

impl IAudioSessionNotification_Impl for CreatedSink_Impl {
    fn OnSessionCreated(&self, _: Ref<IAudioSessionControl>) -> windows::core::Result<()> {
        self.inbox.rescan.store(true, Ordering::Release);
        (self.inbox.wake)();
        Ok(())
    }
}

#[implement(IAudioSessionEvents)]
struct StateSink {
    id: SessionId,
    inbox: Arc<Inbox>,
}

impl IAudioSessionEvents_Impl for StateSink_Impl {
    fn OnDisplayNameChanged(&self, _: &PCWSTR, _: *const GUID) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnIconPathChanged(&self, _: &PCWSTR, _: *const GUID) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnSimpleVolumeChanged(&self, _: f32, _: BOOL, _: *const GUID) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnChannelVolumeChanged(
        &self,
        _: u32,
        _: *const f32,
        _: u32,
        _: *const GUID,
    ) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnGroupingParamChanged(&self, _: *const GUID, _: *const GUID) -> windows::core::Result<()> {
        self.inbox.rescan.store(true, Ordering::Release);
        (self.inbox.wake)();
        Ok(())
    }

    fn OnStateChanged(&self, state: AudioSessionState) -> windows::core::Result<()> {
        let at = qpc_now();
        if session_state(state) == SessionState::Active {
            let inbox = &self.inbox;
            inbox
                .activated
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(SessionActivated { id: self.id, at });
            (inbox.wake)();
        }
        Ok(())
    }

    fn OnSessionDisconnected(&self, _: AudioSessionDisconnectReason) -> windows::core::Result<()> {
        Ok(())
    }
}

struct Watch {
    control: IAudioSessionControl2,
    sink: Option<IAudioSessionEvents>,
}

impl Drop for Watch {
    fn drop(&mut self) {
        if let Some(sink) = &self.sink {
            // SAFETY: 注销本对象注册的同一回调，不在回调中。
            _ = unsafe { self.control.UnregisterAudioSessionNotification(sink) };
        }
    }
}

struct Notifications {
    manager: IAudioSessionManager2,
    sink: IAudioSessionNotification,
    inbox: Arc<Inbox>,
}

impl Notifications {
    fn register(
        manager: &IAudioSessionManager2,
        wake: Box<dyn Fn() + Send + Sync>,
    ) -> Option<Self> {
        let inbox = Arc::new(Inbox {
            rescan: AtomicBool::new(false),
            activated: Mutex::default(),
            wake,
        });
        let sink: IAudioSessionNotification = CreatedSink {
            inbox: Arc::clone(&inbox),
        }
        .into();
        // SAFETY: 先取枚举器以接收通知；持有回调至注销。
        unsafe {
            manager.GetSessionEnumerator().ok()?;
            manager.RegisterSessionNotification(&sink).ok()?;
        }
        Some(Self {
            manager: manager.clone(),
            sink,
            inbox,
        })
    }

    fn watch(&self, control: &IAudioSessionControl2, id: SessionId) -> Option<IAudioSessionEvents> {
        let sink: IAudioSessionEvents = StateSink {
            id,
            inbox: Arc::clone(&self.inbox),
        }
        .into();
        // SAFETY: 会话控制接口有效；回调对象由 Watch 持有，释放时注销。
        unsafe { control.RegisterAudioSessionNotification(&sink) }.ok()?;
        Some(sink)
    }
}

impl Drop for Notifications {
    fn drop(&mut self) {
        // SAFETY: 注销本对象注册的同一回调，不在回调中。失败时无从补救。
        _ = unsafe { self.manager.UnregisterSessionNotification(&self.sink) };
    }
}

pub struct SessionScanner {
    manager: IAudioSessionManager2,
    notifications: Option<Notifications>,
    tracker: Tracker,
    listed: bool,
    activated: Vec<SessionActivated>,
    others: Option<SessionId>,
    others_checked: Option<Instant>,
}

impl SessionScanner {
    /// 收到通知时调用 `wake`（在系统的回调线程上，须立即返回）。
    pub fn new(
        endpoints: &Endpoints,
        endpoint: EndpointId,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> windows::core::Result<Self> {
        let manager: IAudioSessionManager2 = endpoints.activate(endpoint)?;
        Ok(Self {
            notifications: Notifications::register(&manager, Box::new(wake)),
            manager,
            tracker: Tracker::default(),
            listed: false,
            activated: Vec::new(),
            others: None,
            others_checked: None,
        })
    }

    /// 残缺的会话列表不能作排除证据，任一会话读取失败即放弃本次枚举。
    pub fn scan(&mut self) -> windows::core::Result<Snapshot> {
        let started = qpc_now();
        self.tracker.begin();
        let mut activated = Vec::new();
        let result = self.enumerate(&mut activated);
        // 注册回调或查询进程名期间可能补上标记。先注销，再排除已经投递的事件。
        let excluded: Vec<_> = self
            .tracker
            .entries
            .extract_if(|_, e| e.is_preview())
            .map(|(_, e)| e.id)
            .collect();
        if !excluded.is_empty() {
            self.collect_activations();
            self.activated.retain(|event| !excluded.contains(&event.id));
        }
        let mut sessions = result.inspect_err(|_| self.tracker.rollback())?;
        sessions.retain(|session| !excluded.contains(&session.id));
        activated.retain(|event| !excluded.contains(&event.id));
        self.tracker.commit();
        if self.listed {
            self.activated.append(&mut activated);
        }
        self.listed = true;
        self.refresh_others();
        if let Some(id) = self.others {
            sessions.push(Session {
                id,
                app: None,
                state: SessionState::Active,
            });
        }
        Ok(Snapshot {
            started,
            finished: qpc_now(),
            sessions,
        })
    }

    /// 返回 true 时应尽快扫描，处理新会话及分组变化。
    pub fn take_notifications(&mut self, activated: &mut Vec<SessionActivated>) -> bool {
        self.collect_activations();
        activated.extend(
            self.activated
                .drain(..)
                .filter(|event| !self.tracker.get(event.id).is_some_and(Tracked::is_preview)),
        );
        self.notifications
            .as_ref()
            .is_some_and(|n| n.inbox.rescan.swap(false, Ordering::AcqRel))
    }

    fn collect_activations(&mut self) {
        if let Some(n) = &self.notifications {
            self.activated.append(
                &mut n
                    .inbox
                    .activated
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner),
            );
        }
    }

    fn refresh_others(&mut self) {
        if self
            .others_checked
            .is_some_and(|t| t.elapsed() < OTHER_USERS_INTERVAL)
        {
            return;
        }
        self.others_checked = Some(Instant::now());
        if !other_users_logged_on() {
            self.others = None;
        } else if self.others.is_none() {
            self.others = Some(allocate());
        }
    }

    fn enumerate(
        &mut self,
        activated: &mut Vec<SessionActivated>,
    ) -> windows::core::Result<Vec<Session>> {
        // SAFETY: 管理器有效，枚举器持有会话引用。
        let (enumerator, count) = unsafe {
            let enumerator = self.manager.GetSessionEnumerator()?;
            let count = enumerator.GetCount()?;
            (enumerator, count)
        };
        let mut sessions = Vec::with_capacity(count.max(0) as usize);
        let mut fresh = Vec::new();
        for i in 0..count {
            // SAFETY: 下标在 GetCount 之内。
            let control: IAudioSessionControl2 = unsafe { enumerator.GetSession(i)? }.cast()?;
            // SAFETY: GetSessionInstanceIdentifier 转交 COM 分配的实例 ID。
            let key = unsafe { crate::take_com_string(control.GetSessionInstanceIdentifier()?)? };
            if !self.tracker.entries.contains_key(&key) && is_preview(&control) {
                continue;
            }
            let entry = self.tracker.visit(key);
            let mut session = Session {
                id: entry.id,
                app: entry.app.clone(),
                state: SessionState::Inactive,
            };
            if entry.fresh {
                fresh.push((sessions.len(), process_origin(&control)?, control));
            } else {
                // SAFETY: 会话控制接口有效，只读查询。
                session.state = session_state(unsafe { control.GetState()? });
                entry.update_meter(&control, session.state);
            }
            sessions.push(session);
        }
        let pids: Vec<u32> = fresh
            .iter()
            .filter_map(|&(_, origin, _)| match origin {
                Origin::Process(pid) => Some(pid),
                _ => None,
            })
            .collect();
        let names = if pids.is_empty() {
            HashMap::new()
        } else {
            process_names(&pids)?
        };
        for (index, origin, control) in fresh {
            let mut app = match origin {
                Origin::SystemSounds => Some(App::SystemSounds),
                Origin::Process(pid) => names.get(&pid).cloned().map(App::Process),
                Origin::Unknown => None,
            };
            let session = sessions.get_mut(index).ok_or(E_UNEXPECTED)?;
            let id = session.id;
            let watch = Watch {
                sink: self
                    .notifications
                    .as_ref()
                    .and_then(|n| n.watch(&control, id)),
                control,
            };
            // SAFETY: 会话控制接口有效，只读查询。
            let state = session_state(unsafe { watch.control.GetState()? });
            if state == SessionState::Active {
                activated.push(SessionActivated { id, at: qpc_now() });
            }
            // 取名后再查状态，过期会话的 PID 可能已复用。
            if matches!(origin, Origin::Process(_)) && state == SessionState::Expired {
                app = None;
            }
            if let Some(known) = self.tracker.entries.values_mut().find(|e| e.id == id) {
                known.app.clone_from(&app);
                known.update_meter(&watch.control, state);
                known.watch = Some(watch);
            }
            *session = Session { id, app, state };
        }
        Ok(sessions)
    }

    /// 静音或音量为零时峰值不能反映流的起伏，按缺测处理。
    pub fn level(&self, id: SessionId) -> windows::core::Result<Option<f32>> {
        let Some(entry) = self.tracker.get(id) else {
            return Ok(None);
        };
        match entry.meter.as_ref() {
            // SAFETY: 接口有效，只读查询。
            Some(meter) if meter.audible && !entry.is_preview() => unsafe {
                meter.peak.GetPeakValue().map(Some)
            },
            _ => Ok(None),
        }
    }
}

/// 查询失败也按有其他用户处理，避免把其声音归给当前用户的应用。
fn other_users_logged_on() -> bool {
    let mut current = 0;
    // SAFETY: 输出指针有效。
    if unsafe { ProcessIdToSessionId(std::process::id(), &raw mut current) }.is_err() {
        return true;
    }
    let (mut level, mut info, mut count) = (1, std::ptr::null_mut(), 0);
    // SAFETY: 输出指针有效；成功时返回的数组以 WTSFreeMemoryExW 释放。
    if unsafe {
        WTSEnumerateSessionsExW(
            Some(WTS_CURRENT_SERVER_HANDLE),
            &raw mut level,
            0,
            &raw mut info,
            &raw mut count,
        )
    }
    .is_err()
        || info.is_null()
    {
        return true;
    }
    // SAFETY: 成功时 `info` 指向 `count` 个条目，释放前有效。
    let sessions: &[WTS_SESSION_INFO_1W] =
        unsafe { std::slice::from_raw_parts(info, count as usize) };
    let found = others_logged_on(
        current,
        sessions.iter().map(|s| {
            // SAFETY: 用户名为空指针或以 NUL 结尾的字符串，释放前有效。
            let user = !s.pUserName.is_null() && unsafe { *s.pUserName.0 } != 0;
            (s.SessionId, s.State, user)
        }),
    );
    // SAFETY: 释放上面成功返回的数组，类别与条目数与之相同。
    _ = unsafe { WTSFreeMemoryExW(WTSTypeSessionInfoLevel1, info.cast(), count) };
    found
}

fn others_logged_on(
    current: u32,
    mut sessions: impl Iterator<Item = (u32, WTS_CONNECTSTATE_CLASS, bool)>,
) -> bool {
    sessions.any(|(id, state, user)| {
        id != 0 && id != current && user && (state == WTSActive || state == WTSDisconnected)
    })
}

/// 安全封装把 `S_OK` 与多进程码都变成 `Ok`，所以经 vtable 取原始 HRESULT。
fn process_origin(control: &IAudioSessionControl2) -> windows::core::Result<Origin> {
    let mut pid = 0;
    // SAFETY: 接口有效；按 IAudioSessionControl2 的 vtable 布局调用，输出指针有效。
    let (system_sounds, process) = unsafe {
        (
            control.IsSystemSoundsSession(),
            (Interface::vtable(control).GetProcessId)(Interface::as_raw(control), &raw mut pid),
        )
    };
    origin(system_sounds, process, pid)
}

/// 取不到计量或音量接口时该会话没有电平，按缺测处理。
fn meter(control: &IAudioSessionControl2) -> Option<Meter> {
    Some(Meter {
        peak: control.cast().ok()?,
        volume: control.cast().ok()?,
        audible: false,
    })
}

fn process_names(pids: &[u32]) -> windows::core::Result<HashMap<u32, AppName>> {
    // SAFETY: 只读快照，句柄在本函数内关闭。
    let snapshot = unsafe { Owned::new(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)?) };
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut names = HashMap::new();
    // SAFETY: 句柄有效，条目的 dwSize 已设置；遍历结束时返回 ERROR_NO_MORE_FILES。
    let mut more = unsafe { Process32FirstW(*snapshot, &raw mut entry) }.is_ok();
    while more {
        if pids.contains(&entry.th32ProcessID)
            && let Some(name) = exe_name(&entry.szExeFile)
        {
            names.insert(entry.th32ProcessID, name);
        }
        // SAFETY: 快照有效，条目大小已设置。
        more = unsafe { Process32NextW(*snapshot, &raw mut entry) }.is_ok();
    }
    Ok(names)
}

#[cfg(test)]
mod tests {
    use windows::Win32::Foundation::{E_FAIL, S_FALSE};
    use windows::Win32::Media::Audio::AudioSessionStateActive;

    use super::*;

    const AUDCLNT_S_NO_SINGLE_PROCESS: HRESULT = HRESULT(0x0889_000d);

    #[test]
    fn origin_distinguishes_shared_sessions_from_failed_queries() {
        assert_eq!(origin(S_OK, E_FAIL, 0).unwrap(), Origin::SystemSounds);
        assert_eq!(
            origin(S_OK, AUDCLNT_S_NO_SINGLE_PROCESS, 0).unwrap(),
            Origin::SystemSounds
        );
        assert_eq!(origin(S_FALSE, S_OK, 1234).unwrap(), Origin::Process(1234));
        assert_eq!(
            origin(S_FALSE, AUDCLNT_S_NO_SINGLE_PROCESS, 1234).unwrap(),
            Origin::Unknown
        );
        assert_eq!(origin(S_FALSE, S_OK, 0).unwrap(), Origin::Unknown);
        assert_eq!(origin(S_FALSE, E_FAIL, 0).unwrap_err().code(), E_FAIL);
        assert_eq!(origin(E_FAIL, S_OK, 7).unwrap(), Origin::Process(7));
    }

    #[test]
    fn states_map_conservatively() {
        assert_eq!(
            session_state(AudioSessionStateInactive),
            SessionState::Inactive
        );
        assert_eq!(session_state(AudioSessionStateActive), SessionState::Active);
        assert_eq!(
            session_state(AudioSessionStateExpired),
            SessionState::Expired
        );
        assert_eq!(session_state(AudioSessionState(7)), SessionState::Active);
    }

    #[test]
    fn other_users_are_logged_on_active_or_disconnected_sessions() {
        use windows::Win32::System::RemoteDesktop::{WTSConnected, WTSListen};
        let others = |sessions: &[(u32, WTS_CONNECTSTATE_CLASS, bool)]| {
            others_logged_on(1, sessions.iter().copied())
        };
        assert!(!others(&[(0, WTSDisconnected, true), (1, WTSActive, true)]));
        assert!(!others(&[
            (65536, WTSListen, false),
            (2, WTSConnected, false)
        ]));
        assert!(!others(&[(2, WTSActive, false)]));
        assert!(others(&[(1, WTSActive, true), (2, WTSDisconnected, true)]));
        assert!(others(&[(3, WTSActive, true)]));
    }

    #[test]
    fn exe_name_reads_up_to_nul() {
        let raw: Vec<_> = "Discord.exe\0tail".encode_utf16().collect();
        assert_eq!(exe_name(&raw).unwrap().as_str(), "Discord.exe");
        assert_eq!(exe_name(&[0; 4]), None);
        let full: Vec<u16> = "a.exe".encode_utf16().collect();
        assert_eq!(exe_name(&full).unwrap().as_str(), "a.exe");
        assert_eq!(exe_name(&[0xd800, 0x61, 0]), None);
    }

    #[test]
    fn tracker_keeps_ids_stable_and_never_reuses_them() {
        let mut tracker = Tracker::default();
        let mut scan = |keys: &[&str], ok: bool| {
            tracker.begin();
            let visited: Vec<_> = keys
                .iter()
                .map(|k| {
                    let entry = tracker.visit((*k).to_owned());
                    (entry.id, entry.fresh)
                })
                .collect();
            if ok {
                tracker.commit();
            } else {
                tracker.rollback();
            }
            visited
        };
        let first = scan(&["a", "bb"], true);
        assert!(first.iter().all(|&(_, fresh)| fresh));
        assert_ne!(first[0].0, first[1].0);
        // 失败的枚举撤销新建的会话，但不释放已有的。
        let failed = scan(&["dddd"], false);
        assert!(failed[0].1);
        let second = scan(&["bb", "ccc", "dddd"], true);
        assert_eq!(second[0], (first[1].0, false));
        assert!(second[1].1 && second[2].1);
        assert_ne!(second[2].0, failed[0].0);
        let third = scan(&["a"], true);
        assert!(third[0].1);
        assert!(![first[0].0, first[1].0, second[1].0].contains(&third[0].0));
        assert!(tracker.get(third[0].0).is_some());
        assert!(tracker.get(first[1].0).is_none());
    }
}
