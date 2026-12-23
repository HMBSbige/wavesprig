//! 音频服务重启：先停依赖服务再停 AudioSrv，按相反顺序启动；失败时在新的期限内把相关服务恢复运行。

use std::collections::BTreeMap;
use std::iter::once;
use std::thread;
use std::time::{Duration, Instant};

use wavesprig_deploy::ports::{
    AudioService, PortError, PortErrorKind, ServiceFailure, ServiceReport, ServiceState,
    ServiceStep,
};
use windows::Win32::Foundation::{
    E_UNEXPECTED, ERROR_MORE_DATA, ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_CANNOT_ACCEPT_CTRL,
    ERROR_SERVICE_NOT_ACTIVE, WIN32_ERROR,
};
use windows::Win32::System::Services::{
    ControlService, ENUM_SERVICE_STATUSW, EnumDependentServicesW, OpenSCManagerW, OpenServiceW,
    QueryServiceStatusEx, SC_HANDLE, SC_MANAGER_CONNECT, SC_STATUS_PROCESS_INFO, SERVICE_ACTIVE,
    SERVICE_CONTINUE_PENDING, SERVICE_CONTROL_STOP, SERVICE_ENUMERATE_DEPENDENTS,
    SERVICE_PAUSE_PENDING, SERVICE_PAUSED, SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START,
    SERVICE_START_PENDING, SERVICE_STATUS, SERVICE_STATUS_CURRENT_STATE, SERVICE_STATUS_PROCESS,
    SERVICE_STOP, SERVICE_STOP_PENDING, SERVICE_STOPPED, StartServiceW,
};
use windows::core::{HSTRING, Owned};

use crate::error::port_error;

const AUDIO_SERVICE: &str = "AudioSrv";

fn state_name(state: SERVICE_STATUS_CURRENT_STATE) -> &'static str {
    match state {
        SERVICE_STOPPED => "stopped",
        SERVICE_START_PENDING => "start pending",
        SERVICE_STOP_PENDING => "stop pending",
        SERVICE_RUNNING => "running",
        SERVICE_CONTINUE_PENDING => "continue pending",
        SERVICE_PAUSE_PENDING => "pause pending",
        SERVICE_PAUSED => "paused",
        _ => "in an unknown state",
    }
}

fn reported_state(state: SERVICE_STATUS_CURRENT_STATE) -> ServiceState {
    match state {
        SERVICE_RUNNING => ServiceState::Running,
        SERVICE_STOPPED => ServiceState::Stopped,
        SERVICE_START_PENDING
        | SERVICE_STOP_PENDING
        | SERVICE_CONTINUE_PENDING
        | SERVICE_PAUSE_PENDING => ServiceState::Pending,
        _ => ServiceState::Unknown,
    }
}

/// 查询与请求之间状态可能已变，请求因此未被接受时不算错误，由调用方按新状态处理。
trait Service {
    fn query(&self) -> Result<SERVICE_STATUS_PROCESS, PortError>;
    fn stop(&self) -> Result<(), PortError>;
    /// 启动请求是否被接受。
    fn start(&self) -> Result<bool, PortError>;
}

trait Clock {
    fn now(&self) -> Instant;
    fn sleep(&self, duration: Duration);
}

struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn sleep(&self, duration: Duration) {
        thread::sleep(duration);
    }
}

fn pause(
    clock: &dyn Clock,
    status: &SERVICE_STATUS_PROCESS,
    deadline: Instant,
) -> Result<(), PortError> {
    let now = clock.now();
    if now >= deadline {
        return Err(PortError::new(
            PortErrorKind::Timeout,
            format!("timed out while {}", state_name(status.dwCurrentState)),
        ));
    }
    let interval = (Duration::from_millis(status.dwWaitHint.into()) / 10)
        .clamp(Duration::from_millis(100), Duration::from_secs(1));
    clock.sleep(interval.min(deadline - now));
    Ok(())
}

fn ensure_stopped(
    service: &dyn Service,
    clock: &dyn Clock,
    deadline: Instant,
) -> Result<(), PortError> {
    loop {
        let status = service.query()?;
        match status.dwCurrentState {
            SERVICE_STOPPED => return Ok(()),
            SERVICE_RUNNING | SERVICE_PAUSED => service.stop()?,
            _ => {}
        }
        pause(clock, &status, deadline)?;
    }
}

fn ensure_running(
    service: &dyn Service,
    clock: &dyn Clock,
    deadline: Instant,
) -> Result<(), PortError> {
    let mut started = false;
    loop {
        let status = service.query()?;
        match status.dwCurrentState {
            SERVICE_RUNNING => return Ok(()),
            SERVICE_STOPPED if started => {
                let exit = status.dwWin32ExitCode;
                return Err(
                    PortError::other(format!("stopped after starting, exit code {exit}"))
                        .with_code(WIN32_ERROR(exit).to_hresult().0.cast_unsigned()),
                );
            }
            SERVICE_STOPPED => started = service.start()?,
            SERVICE_PAUSED => return Err(PortError::other("service is paused")),
            _ => {}
        }
        pause(clock, &status, deadline)?;
    }
}

fn restart(
    clock: &dyn Clock,
    audio: (&str, &dyn Service),
    dependents: &[(&str, &dyn Service)],
    timeout: Duration,
) -> ServiceReport {
    let start_order = || once(audio).chain(dependents.iter().rev().copied());
    let failure = |service: &str, step, error| ServiceFailure {
        service: service.to_owned(),
        step,
        error,
    };
    let mut stopped = Vec::new();
    let deadline = clock.now() + timeout;
    let mut attempt = || -> Result<(), ServiceFailure> {
        for &(name, service) in dependents.iter().chain(once(&audio)) {
            ensure_stopped(service, clock, deadline)
                .map_err(|e| failure(name, ServiceStep::Stop, e))?;
            stopped.push(name.to_owned());
        }
        for (name, service) in start_order() {
            ensure_running(service, clock, deadline)
                .map_err(|e| failure(name, ServiceStep::Start, e))?;
        }
        Ok(())
    };
    let mut failures = Vec::new();
    if let Err(error) = attempt() {
        failures.push(error);
        let deadline = clock.now() + timeout;
        for (name, service) in start_order() {
            if let Err(e) = ensure_running(service, clock, deadline) {
                failures.push(failure(name, ServiceStep::Restore, e));
            }
        }
    }
    let final_states = start_order()
        .map(|(name, service)| {
            let state = service
                .query()
                .map_or(ServiceState::Unknown, |s| reported_state(s.dwCurrentState));
            (name.to_owned(), state)
        })
        .collect::<BTreeMap<_, _>>();
    ServiceReport {
        stopped,
        final_states,
        failures,
    }
}

pub struct AudioServiceControl;

struct ServiceHandle(Owned<SC_HANDLE>);

impl ServiceHandle {
    fn status(&self) -> windows::core::Result<SERVICE_STATUS_PROCESS> {
        let mut status = SERVICE_STATUS_PROCESS::default();
        let mut needed = 0;
        // SAFETY: 缓冲区正是 SERVICE_STATUS_PROCESS 的大小与对齐。
        unsafe {
            QueryServiceStatusEx(
                *self.0,
                SC_STATUS_PROCESS_INFO,
                Some(std::slice::from_raw_parts_mut(
                    (&raw mut status).cast(),
                    size_of::<SERVICE_STATUS_PROCESS>(),
                )),
                &raw mut needed,
            )?;
        }
        Ok(status)
    }

    /// 正在运行的依赖服务，按应停止的先后排列。
    fn active_dependents(&self) -> windows::core::Result<Vec<String>> {
        let mut needed = 0;
        let mut count = 0;
        // SAFETY: 先以空缓冲区查询所需大小。
        match unsafe {
            EnumDependentServicesW(
                *self.0,
                SERVICE_ACTIVE,
                None,
                0,
                &raw mut needed,
                &raw mut count,
            )
        } {
            Ok(()) => return Ok(Vec::new()),
            Err(e) if e.code() == ERROR_MORE_DATA.to_hresult() => {}
            Err(e) => return Err(e),
        }
        let entries = (needed as usize).div_ceil(size_of::<ENUM_SERVICE_STATUSW>());
        let mut buffer = vec![ENUM_SERVICE_STATUSW::default(); entries];
        // SAFETY: 缓冲区按 ENUM_SERVICE_STATUSW 对齐，大小不小于所需字节；返回的字符串指向缓冲区内部。
        unsafe {
            EnumDependentServicesW(
                *self.0,
                SERVICE_ACTIVE,
                Some(buffer.as_mut_ptr()),
                needed,
                &raw mut needed,
                &raw mut count,
            )?;
            buffer
                .get(..count as usize)
                .ok_or(E_UNEXPECTED)?
                .iter()
                .map(|s| s.lpServiceName.to_string().map_err(Into::into))
                .collect()
        }
    }
}

impl Service for ServiceHandle {
    fn query(&self) -> Result<SERVICE_STATUS_PROCESS, PortError> {
        self.status().map_err(|e| port_error("query status", &e))
    }

    fn stop(&self) -> Result<(), PortError> {
        let mut status = SERVICE_STATUS::default();
        // SAFETY: 句柄具有 SERVICE_STOP 权限；status 为有效输出缓冲区。
        unsafe { ControlService(*self.0, SERVICE_CONTROL_STOP, &raw mut status) }.or_else(|e| {
            match WIN32_ERROR::from_error(&e) {
                Some(ERROR_SERVICE_NOT_ACTIVE | ERROR_SERVICE_CANNOT_ACCEPT_CTRL) => Ok(()),
                _ => Err(port_error("stop", &e)),
            }
        })
    }

    fn start(&self) -> Result<bool, PortError> {
        // SAFETY: 句柄具有 SERVICE_START 权限，不传启动参数。
        match unsafe { StartServiceW(*self.0, None) } {
            Ok(()) => Ok(true),
            Err(e) => match WIN32_ERROR::from_error(&e) {
                // 已有实例，包括仍在停止中的实例。
                Some(ERROR_SERVICE_ALREADY_RUNNING | ERROR_SERVICE_CANNOT_ACCEPT_CTRL) => Ok(false),
                _ => Err(port_error("start", &e)),
            },
        }
    }
}

fn open_manager() -> Result<Owned<SC_HANDLE>, PortError> {
    // SAFETY: 默认数据库，只申请连接权限；成功返回独占句柄。
    unsafe { OpenSCManagerW(None, None, SC_MANAGER_CONNECT).map(|h| Owned::new(h)) }
        .map_err(|e| port_error("connect to the service manager", &e))
}

fn open_service(
    manager: &Owned<SC_HANDLE>,
    name: &str,
    access: u32,
) -> Result<ServiceHandle, PortError> {
    // SAFETY: manager 有效，名称以 NUL 结尾；服务句柄由调用方关闭。
    unsafe {
        OpenServiceW(**manager, &HSTRING::from(name), access).map(|h| ServiceHandle(Owned::new(h)))
    }
    .map_err(|e| port_error(format_args!("open {name}"), &e))
}

impl AudioService for AudioServiceControl {
    fn process_id(&self) -> Result<Option<u32>, PortError> {
        let manager = open_manager()?;
        let audio = open_service(&manager, AUDIO_SERVICE, SERVICE_QUERY_STATUS)?;
        let status = audio
            .status()
            .map_err(|e| port_error("query AudioSrv", &e))?;
        Ok((status.dwProcessId != 0).then_some(status.dwProcessId))
    }
}

impl AudioServiceControl {
    /// 失败时另给一个 `timeout` 尽力恢复原有服务。
    pub fn restart_audio(&self, timeout: Duration) -> Result<ServiceReport, PortError> {
        const ACCESS: u32 = SERVICE_STOP | SERVICE_START | SERVICE_QUERY_STATUS;
        let manager = open_manager()?;
        let audio = open_service(
            &manager,
            AUDIO_SERVICE,
            ACCESS | SERVICE_ENUMERATE_DEPENDENTS,
        )?;
        let dependents: Vec<(String, ServiceHandle)> = audio
            .active_dependents()
            .map_err(|e| port_error("enumerate AudioSrv dependents", &e))?
            .into_iter()
            .map(|name| {
                let handle = open_service(&manager, &name, ACCESS)?;
                Ok((name, handle))
            })
            .collect::<Result<_, PortError>>()?;
        let dependents: Vec<(&str, &dyn Service)> = dependents
            .iter()
            .map(|(name, handle)| (name.as_str(), handle as &dyn Service))
            .collect();
        Ok(restart(
            &SystemClock,
            (AUDIO_SERVICE, &audio),
            &dependents,
            timeout,
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;

    const TIMEOUT: Duration = Duration::from_secs(10);

    #[test]
    fn audio_service_process_id_is_readable() {
        assert_ne!(AudioServiceControl.process_id().unwrap(), Some(0));
    }

    struct FakeClock {
        now: Cell<Instant>,
        sleeps: Cell<usize>,
    }

    impl FakeClock {
        fn new() -> Self {
            Self {
                now: Cell::new(Instant::now()),
                sleeps: Cell::new(0),
            }
        }
    }

    impl Clock for FakeClock {
        fn now(&self) -> Instant {
            self.now.get()
        }

        fn sleep(&self, duration: Duration) {
            assert!(!duration.is_zero(), "a zero wait would spin");
            self.sleeps.set(self.sleeps.get() + 1);
            assert!(self.sleeps.get() < 10_000, "too many waits");
            self.now.set(self.now.get() + duration);
        }
    }

    struct FakeService<'a> {
        name: &'static str,
        clock: &'a FakeClock,
        log: &'a RefCell<Vec<String>>,
        state: Cell<SERVICE_STATUS_CURRENT_STATE>,
        pending: Cell<Option<(Instant, SERVICE_STATUS_CURRENT_STATE)>>,
        stop_takes: Duration,
        start_takes: Duration,
        stop_error: Option<&'static str>,
        start_error: Option<&'static str>,
        dies_on_start: bool,
        requires: Option<&'a FakeService<'a>>,
    }

    impl<'a> FakeService<'a> {
        fn new(name: &'static str, clock: &'a FakeClock, log: &'a RefCell<Vec<String>>) -> Self {
            Self {
                name,
                clock,
                log,
                state: Cell::new(SERVICE_RUNNING),
                pending: Cell::new(None),
                stop_takes: Duration::from_secs(1),
                start_takes: Duration::from_secs(1),
                stop_error: None,
                start_error: None,
                dies_on_start: false,
                requires: None,
            }
        }

        fn current(&self) -> SERVICE_STATUS_CURRENT_STATE {
            if let Some((at, next)) = self.pending.get()
                && self.clock.now() >= at
            {
                self.state.set(next);
                self.pending.set(None);
            }
            self.state.get()
        }

        fn begin(
            &self,
            now: SERVICE_STATUS_CURRENT_STATE,
            takes: Duration,
            then: SERVICE_STATUS_CURRENT_STATE,
        ) {
            self.state.set(now);
            self.pending.set(Some((self.clock.now() + takes, then)));
        }
    }

    impl Service for FakeService<'_> {
        fn query(&self) -> Result<SERVICE_STATUS_PROCESS, PortError> {
            Ok(SERVICE_STATUS_PROCESS {
                dwCurrentState: self.current(),
                dwWaitHint: 3_000,
                dwWin32ExitCode: 1067,
                ..Default::default()
            })
        }

        fn stop(&self) -> Result<(), PortError> {
            if self.current() != SERVICE_RUNNING {
                return Ok(());
            }
            if let Some(e) = self.stop_error {
                return Err(PortError::other(e));
            }
            self.log.borrow_mut().push(format!("stop {}", self.name));
            self.begin(SERVICE_STOP_PENDING, self.stop_takes, SERVICE_STOPPED);
            Ok(())
        }

        fn start(&self) -> Result<bool, PortError> {
            if self.current() != SERVICE_STOPPED {
                return Ok(false);
            }
            if let Some(e) = self.start_error {
                return Err(PortError::other(e));
            }
            if self
                .requires
                .is_some_and(|r| r.current() != SERVICE_RUNNING)
            {
                return Err(PortError::other("dependency is not running"));
            }
            self.log.borrow_mut().push(format!("start {}", self.name));
            let then = if self.dies_on_start {
                SERVICE_STOPPED
            } else {
                SERVICE_RUNNING
            };
            self.begin(SERVICE_START_PENDING, self.start_takes, then);
            Ok(true)
        }
    }

    fn run(audio: &FakeService<'_>, dependents: &[&FakeService<'_>]) -> ServiceReport {
        let dependents: Vec<(&str, &dyn Service)> = dependents
            .iter()
            .map(|s| (s.name, *s as &dyn Service))
            .collect();
        restart(audio.clock, (audio.name, audio), &dependents, TIMEOUT)
    }

    fn states(pairs: &[(&str, ServiceState)]) -> BTreeMap<String, ServiceState> {
        pairs.iter().map(|(n, s)| ((*n).to_owned(), *s)).collect()
    }

    fn failures(report: &ServiceReport) -> Vec<(&str, ServiceStep, PortErrorKind)> {
        report
            .failures
            .iter()
            .map(|f| (f.service.as_str(), f.step, f.error.kind))
            .collect()
    }

    #[test]
    fn restarts_dependents_around_the_audio_service() {
        use ServiceState::Running;

        let (clock, log) = (FakeClock::new(), RefCell::default());
        let audio = FakeService::new("AudioSrv", &clock, &log);
        let a = FakeService {
            requires: Some(&audio),
            ..FakeService::new("A", &clock, &log)
        };
        let b = FakeService {
            requires: Some(&audio),
            ..FakeService::new("B", &clock, &log)
        };
        let report = run(&audio, &[&a, &b]);
        assert_eq!(report.failures, []);
        assert_eq!(report.stopped, ["A", "B", "AudioSrv"]);
        assert_eq!(
            *log.borrow(),
            [
                "stop A",
                "stop B",
                "stop AudioSrv",
                "start AudioSrv",
                "start B",
                "start A"
            ]
        );
        assert_eq!(
            report.final_states,
            states(&[("AudioSrv", Running), ("A", Running), ("B", Running)])
        );
    }

    #[test]
    fn stop_that_finishes_after_the_deadline_is_recovered() {
        let (clock, log) = (FakeClock::new(), RefCell::default());
        let audio = FakeService {
            stop_takes: TIMEOUT + Duration::from_secs(4),
            ..FakeService::new("AudioSrv", &clock, &log)
        };
        let a = FakeService {
            requires: Some(&audio),
            ..FakeService::new("A", &clock, &log)
        };
        let report = run(&audio, &[&a]);
        assert_eq!(
            failures(&report),
            [("AudioSrv", ServiceStep::Stop, PortErrorKind::Timeout)]
        );
        assert_eq!(report.stopped, ["A"]);
        assert_eq!(
            report.final_states,
            states(&[
                ("AudioSrv", ServiceState::Running),
                ("A", ServiceState::Running)
            ])
        );
        assert_eq!(
            *log.borrow(),
            ["stop A", "stop AudioSrv", "start AudioSrv", "start A"]
        );
    }

    #[test]
    fn dependent_stop_failure_restarts_what_was_stopped() {
        let (clock, log) = (FakeClock::new(), RefCell::default());
        let audio = FakeService::new("AudioSrv", &clock, &log);
        let a = FakeService::new("A", &clock, &log);
        let b = FakeService {
            stop_error: Some("access denied"),
            ..FakeService::new("B", &clock, &log)
        };
        let report = run(&audio, &[&a, &b]);
        assert_eq!(
            failures(&report),
            [("B", ServiceStep::Stop, PortErrorKind::Other)]
        );
        assert_eq!(report.stopped, ["A"]);
        assert_eq!(*log.borrow(), ["stop A", "start A"]);
        assert!(
            report
                .final_states
                .values()
                .all(|s| *s == ServiceState::Running)
        );
    }

    #[test]
    fn start_failure_is_reported_with_final_states() {
        let (clock, log) = (FakeClock::new(), RefCell::default());
        let audio = FakeService {
            start_error: Some("service is disabled"),
            ..FakeService::new("AudioSrv", &clock, &log)
        };
        let a = FakeService {
            requires: Some(&audio),
            ..FakeService::new("A", &clock, &log)
        };
        let report = run(&audio, &[&a]);
        assert_eq!(
            failures(&report),
            [
                ("AudioSrv", ServiceStep::Start, PortErrorKind::Other),
                ("AudioSrv", ServiceStep::Restore, PortErrorKind::Other),
                ("A", ServiceStep::Restore, PortErrorKind::Other),
            ]
        );
        assert_eq!(report.stopped, ["A", "AudioSrv"]);
        assert_eq!(
            report.final_states,
            states(&[
                ("AudioSrv", ServiceState::Stopped),
                ("A", ServiceState::Stopped)
            ])
        );
    }

    #[test]
    fn service_that_dies_while_starting_is_not_waited_on() {
        let (clock, log) = (FakeClock::new(), RefCell::default());
        let audio = FakeService {
            dies_on_start: true,
            ..FakeService::new("AudioSrv", &clock, &log)
        };
        let begin = clock.now();
        let report = run(&audio, &[]);
        let error = &report.failures[0];
        assert_eq!(
            (error.service.as_str(), error.step),
            ("AudioSrv", ServiceStep::Start)
        );
        assert_eq!(error.error.code, Some(0x8007_042B));
        assert_eq!(
            *log.borrow(),
            ["stop AudioSrv", "start AudioSrv", "start AudioSrv"]
        );
        assert!(clock.now() - begin < TIMEOUT);
    }

    #[test]
    fn exhausted_recovery_deadline_is_reported() {
        let (clock, log) = (FakeClock::new(), RefCell::default());
        let audio = FakeService {
            stop_takes: TIMEOUT * 3,
            ..FakeService::new("AudioSrv", &clock, &log)
        };
        let begin = clock.now();
        let report = run(&audio, &[]);
        let restore = report.failures.last().unwrap();
        assert_eq!(restore.step, ServiceStep::Restore);
        assert_eq!(restore.error.kind, PortErrorKind::Timeout);
        assert_eq!(
            report.final_states,
            states(&[("AudioSrv", ServiceState::Pending)])
        );
        assert!(clock.now() - begin <= TIMEOUT * 2);
    }
}
