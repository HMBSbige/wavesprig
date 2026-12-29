//! COM 对象在控制线程上创建和释放，MTA 由 [`Endpoints`] 保持；系统通知回调只投递消息。

use std::panic::{self, AssertUnwindSafe};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use wavesprig_core::EndpointId;
use wavesprig_deploy::ports::StateStore;
use wavesprig_dsp::db_to_gain;
use wavesprig_identify::CaptureMode;
use wavesprig_settings::{RouteSettings, Settings, VolumeFollow, Watcher};
use wavesprig_win::{
    EndpointEvent, EndpointWatcher, Endpoints, RegistryStore, VolumeLevel, VolumeWatcher,
    port_error,
};

use crate::scope::CaptureScope;
use crate::status::{StopReason, VolumeStatus};
use crate::watch::{Observer, Registry, Subscriber};
use crate::{EndpointChoice, SessionConfig, SettingsSource, Shared, lock, panic_message};

const SETTINGS_POLL: Duration = Duration::from_millis(250);
/// 重试失败的系统调用与刷新部署状态的间隔。
const RETRY: Duration = Duration::from_secs(2);

pub(crate) enum Message {
    Stop,
    Settings(SettingsSource, u64),
    Scope(CaptureScope, u64),
    Endpoint(EndpointEvent),
    Volume,
}

#[derive(Clone, Debug)]
pub(crate) struct ControlReport {
    pub endpoint: Option<EndpointId>,
    /// 每次应用路由都递增，包括文件热更新和端点切换。0 表示尚未初始化。
    pub route_revision: u64,
    pub route: RouteSettings,
    pub settings_error: Option<String>,
    pub volume: VolumeStatus,
    pub deployed: Option<bool>,
    pub error: Option<String>,
    pub settings_request: u64,
}

impl ControlReport {
    pub(crate) fn new(route: RouteSettings) -> Self {
        Self {
            endpoint: None,
            route_revision: 0,
            route,
            settings_error: None,
            volume: VolumeStatus {
                level: None,
                gain: 1.0,
                error: None,
            },
            deployed: None,
            error: None,
            settings_request: 0,
        }
    }
}

pub(crate) fn run(
    shared: &Shared,
    registry: Arc<Registry>,
    config: SessionConfig,
    rx: &Receiver<Message>,
    tx: Sender<Message>,
) {
    let result = panic::catch_unwind(AssertUnwindSafe(|| {
        let mut control = Control::new(shared, registry, config, tx);
        control.start();
        control.run(rx);
    }));
    if let Err(payload) = result {
        shared.stop_capture(StopReason::ControlPanicked(panic_message(&*payload)));
    }
}

enum SettingsState {
    Fixed(RouteSettings),
    File {
        watcher: Watcher<Settings>,
        settings: Settings,
        next_poll: Instant,
    },
}

impl SettingsState {
    fn load(source: SettingsSource) -> (Self, Option<String>) {
        match source {
            SettingsSource::Fixed(route) => (Self::Fixed(route), None),
            SettingsSource::File(path) => {
                let (watcher, loaded) = Watcher::<Settings>::load(path);
                let error = loaded.as_ref().err().map(ToString::to_string);
                (
                    Self::File {
                        watcher,
                        settings: loaded.unwrap_or_default(),
                        next_poll: Instant::now() + SETTINGS_POLL,
                    },
                    error,
                )
            }
        }
    }
}

struct Control<'a> {
    shared: &'a Shared,
    registry: Arc<Registry>,
    tx: Sender<Message>,
    choice: EndpointChoice,
    settings: SettingsState,
    scope: CaptureScope,
    scope_request: u64,
    observer: Option<Observer>,
    report: ControlReport,
    endpoints: Option<(Endpoints, EndpointWatcher)>,
    volume: Option<VolumeWatcher>,
}

impl<'a> Control<'a> {
    fn new(
        shared: &'a Shared,
        registry: Arc<Registry>,
        config: SessionConfig,
        tx: Sender<Message>,
    ) -> Self {
        let mut report = lock(&shared.control).clone();
        let (settings, error) = SettingsState::load(config.settings);
        report.settings_error = error;
        Self {
            shared,
            registry,
            tx,
            choice: config.endpoint,
            settings,
            scope: config.scope,
            scope_request: 0,
            observer: None,
            report,
            endpoints: None,
            volume: None,
        }
    }

    fn start(&mut self) {
        self.connect_endpoints();
        let endpoint = match self.choice {
            EndpointChoice::Fixed(id) => Some(id),
            EndpointChoice::Default => self.default_endpoint(),
        };
        self.set_endpoint(endpoint);
        self.publish();
    }

    fn run(&mut self, rx: &Receiver<Message>) {
        // 控制时间只向前推进；通知不会重置文件检查或重试的截止时间。
        let mut now = Instant::now();
        let mut next_retry = now + RETRY;
        loop {
            now = now.max(Instant::now());
            let deadline = match self.settings {
                SettingsState::File { next_poll, .. } => next_poll.min(next_retry),
                SettingsState::Fixed(_) => next_retry,
            };
            match rx.recv_timeout(deadline.saturating_duration_since(now)) {
                Ok(Message::Stop) | Err(RecvTimeoutError::Disconnected) => return,
                Ok(Message::Settings(settings, generation))
                    if generation > self.report.settings_request =>
                {
                    self.report.settings_request = generation;
                    self.set_settings(settings);
                }
                Ok(Message::Scope(scope, generation)) if generation > self.scope_request => {
                    self.scope = scope;
                    self.scope_request = generation;
                    self.apply_scope();
                }
                // 并发投递可能乱序；忽略落后请求，但仍检查定时任务。
                Ok(Message::Endpoint(event)) => self.on_endpoint_event(&event),
                Ok(Message::Volume) => {
                    self.refresh_volume();
                    self.publish();
                }
                Ok(Message::Settings(..) | Message::Scope(..)) | Err(RecvTimeoutError::Timeout) => {
                }
            }
            now = now.max(Instant::now());
            self.poll_settings(now);
            if now >= next_retry {
                next_retry = now + RETRY;
                self.retry();
            }
        }
    }

    fn connect_endpoints(&mut self) {
        let result = Endpoints::new().and_then(|endpoints| {
            let tx = self.tx.clone();
            let watcher = endpoints.watch(move |event| {
                let _ = tx.send(Message::Endpoint(event));
            })?;
            Ok((endpoints, watcher))
        });
        match result {
            Ok(subscription) => {
                self.endpoints = Some(subscription);
                self.report.error = None;
            }
            Err(e) => {
                self.report.error = Some(port_error("access audio endpoints", &e).to_string());
            }
        }
    }

    fn default_endpoint(&mut self) -> Option<EndpointId> {
        let (endpoints, _) = self.endpoints.as_ref()?;
        let result = endpoints.default_endpoint();
        self.report.error = result
            .as_ref()
            .err()
            .map(|e| port_error("query the default playback device", e).to_string());
        result.unwrap_or_default()
    }

    fn retry(&mut self) {
        if self.endpoints.is_none() {
            self.connect_endpoints();
        }
        if self.choice == EndpointChoice::Default && self.report.endpoint.is_none() {
            let endpoint = self.default_endpoint();
            self.set_endpoint(endpoint);
        }
        if self.volume.is_none() && self.follow() != VolumeFollow::Ignore {
            self.subscribe_volume();
        }
        self.refresh_deployed();
        self.publish();
    }

    fn on_endpoint_event(&mut self, event: &EndpointEvent) {
        let current = self.report.endpoint;
        match *event {
            EndpointEvent::DefaultChanged(id) if self.choice == EndpointChoice::Default => {
                self.report.error = None;
                self.set_endpoint(id);
            }
            EndpointEvent::Added(id) | EndpointEvent::StateChanged(id) if Some(id) == current => {
                self.subscribe_volume();
            }
            EndpointEvent::Removed(id) if Some(id) == current => {
                // 保留最后的增益：端点不在时也没有声音经过它。
                self.volume = None;
            }
            _ => return,
        }
        self.publish();
    }

    /// 首次调用总会发出目标，让采集线程开始工作。
    fn set_endpoint(&mut self, endpoint: Option<EndpointId>) {
        if self.report.route_revision != 0 && self.report.endpoint == endpoint {
            return;
        }
        self.report.endpoint = endpoint;
        self.report.volume.level = None;
        self.apply_route();
        self.apply_scope();
        self.subscribe_volume();
        self.refresh_deployed();
    }

    fn follow(&self) -> VolumeFollow {
        self.report.route.volume_follow
    }

    fn set_settings(&mut self, source: SettingsSource) {
        // 重复指定同一文件仍是原监听，不能丢失读取失败前的有效设置。
        let same_file = matches!(
            (&self.settings, &source),
            (SettingsState::File { watcher, .. }, SettingsSource::File(path))
                if watcher.path() == path
        );
        if !same_file {
            (self.settings, self.report.settings_error) = SettingsState::load(source);
        }
        self.route_changed();
    }

    fn poll_settings(&mut self, now: Instant) {
        let SettingsState::File {
            watcher,
            settings,
            next_poll,
        } = &mut self.settings
        else {
            return;
        };
        if now < *next_poll {
            return;
        }
        *next_poll = now + SETTINGS_POLL;
        match watcher.poll() {
            None => return,
            Some(Ok(loaded)) => {
                *settings = loaded;
                self.report.settings_error = None;
            }
            Some(Err(e)) => self.report.settings_error = Some(e.to_string()),
        }
        self.route_changed();
    }

    fn route_changed(&mut self) {
        let follow = self.follow();
        self.apply_route();
        if self.follow() != follow {
            self.subscribe_volume();
        }
        self.publish();
    }

    fn apply_route(&mut self) {
        let mut route = match &self.settings {
            SettingsState::Fixed(route) => *route,
            SettingsState::File { settings, .. } => {
                self.report.endpoint.map_or_default(|id| settings.route(id))
            }
        };
        route.normalize();
        self.report.route = route;
        self.report.route_revision += 1;
    }

    // 旧观察者退出前可能回调本会话，释放时不得持锁。
    fn apply_scope(&mut self) {
        let endpoint = self.report.endpoint;
        let wanted = match self.scope.rule.mode {
            CaptureMode::Include | CaptureMode::Exclude => endpoint,
            CaptureMode::All | CaptureMode::PerStream => None,
        };
        let subscriber: Weak<dyn Subscriber> = Arc::downgrade(&self.shared.scope) as _;
        if self.observer.as_ref().map(Observer::endpoint) != wanted {
            if let Some(old) = self.observer.take() {
                old.unsubscribe(&subscriber);
            }
            self.observer = wanted.map(|endpoint| {
                let observer = self.registry.acquire(endpoint);
                observer.subscribe(subscriber);
                observer
            });
        }
        self.shared.scope.set(
            &self.scope,
            self.scope_request,
            endpoint,
            self.observer.as_ref(),
        );
    }

    fn subscribe_volume(&mut self) {
        self.volume = None;
        self.report.volume.error = None;
        if self.follow() == VolumeFollow::Ignore {
            return;
        }
        let (Some((endpoints, _)), Some(id)) = (&self.endpoints, self.report.endpoint) else {
            return;
        };
        let tx = self.tx.clone();
        match endpoints.watch_volume(id, move || {
            let _ = tx.send(Message::Volume);
        }) {
            Ok(watcher) => {
                self.volume = Some(watcher);
                self.refresh_volume();
            }
            Err(e) => {
                self.report.volume.error =
                    Some(port_error("subscribe to endpoint volume", &e).to_string());
            }
        }
    }

    /// 通知只带滑块标量，实际电平需另行查询。
    fn refresh_volume(&mut self) {
        let Some(watcher) = &self.volume else {
            return;
        };
        match watcher.level() {
            Ok(level) => {
                self.report.volume.level = Some(level);
                self.report.volume.error = None;
            }
            Err(e) => {
                // 端点失效：丢弃订阅，等端点事件或下次重试再订阅。
                self.volume = None;
                self.report.volume.error = Some(port_error("read endpoint volume", &e).to_string());
            }
        }
    }

    fn refresh_deployed(&mut self) {
        self.report.deployed = self.report.endpoint.and_then(|id| {
            RegistryStore::system()
                .reader(id)
                .ok()
                .map(|sid| sid.is_some())
        });
    }

    fn publish(&mut self) {
        self.report.volume.gain = follow_gain(self.follow(), self.report.volume.level);
        *lock(&self.shared.control) = self.report.clone();
    }
}

// 滑块与增益非线性，按实际 dB 相对量程上限衰减，未知时直通。
pub(crate) fn follow_gain(follow: VolumeFollow, level: Option<VolumeLevel>) -> f32 {
    let Some(level) = level else {
        return 1.0;
    };
    match follow {
        VolumeFollow::Ignore => 1.0,
        _ if level.muted => 0.0,
        VolumeFollow::Mute => 1.0,
        VolumeFollow::MuteAndVolume => db_to_gain((level.db - level.max_db).min(0.0)),
    }
}
