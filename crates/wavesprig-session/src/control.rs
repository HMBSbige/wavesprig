//! COM 对象在控制线程的 MTA 中创建和释放，系统通知回调只投递消息。

use std::panic::{self, AssertUnwindSafe};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use wavesprig_core::EndpointId;
use wavesprig_deploy::ports::StateStore;
use wavesprig_dsp::db_to_gain;
use wavesprig_identify::CaptureMode;
use wavesprig_settings::{RouteSettings, Settings, SettingsWatcher, VolumeFollow};
use wavesprig_win::{
    EndpointEvent, EndpointWatcher, Endpoints, RegistryLayout, RegistryStateStore, VolumeLevel,
    VolumeWatcher, port_error,
};

use crate::os::ComApartment;
use crate::scope::CaptureScope;
use crate::status::VolumeStatus;
use crate::watch::{Observer, Registry, Subscriber};
use crate::{
    EndpointChoice, SessionConfig, SettingsSource, Shared, Target, lock, mix_config, panic_message,
};

const SETTINGS_POLL: Duration = Duration::from_millis(250);
/// 重试失败的系统调用与刷新部署状态的间隔。
const RETRY: Duration = Duration::from_secs(2);

pub(crate) enum Message {
    Stop,
    Route(RouteSettings),
    Scope(CaptureScope, u64),
    Endpoint(EndpointEvent),
    Volume,
}

#[derive(Clone, Debug)]
pub(crate) struct ControlReport {
    pub endpoint: Option<EndpointId>,
    pub route: RouteSettings,
    pub settings_error: Option<String>,
    pub volume: VolumeStatus,
    pub deployed: Option<bool>,
    pub error: Option<String>,
    // 首次发布前的快照不能用于判断范围是否已生效。
    pub published: bool,
}

impl ControlReport {
    pub(crate) fn new(route: RouteSettings) -> Self {
        Self {
            endpoint: None,
            route,
            settings_error: None,
            volume: VolumeStatus {
                level: None,
                gain: 1.0,
                error: None,
            },
            deployed: None,
            error: None,
            published: false,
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
    let _com = ComApartment::multithreaded();
    let result = panic::catch_unwind(AssertUnwindSafe(|| {
        let mut control = Control::new(shared, registry, config, tx);
        control.start();
        control.run(rx);
    }));
    if let Err(payload) = result {
        let mut report = lock(&shared.control);
        report.error = Some(format!(
            "control thread panicked: {}",
            panic_message(&*payload)
        ));
        report.published = true;
    }
}

enum SettingsState {
    Fixed(RouteSettings),
    File {
        watcher: SettingsWatcher,
        settings: Settings,
    },
}

struct Control<'a> {
    shared: &'a Shared,
    registry: Arc<Registry>,
    tx: Sender<Message>,
    choice: EndpointChoice,
    settings: SettingsState,
    scope: CaptureScope,
    generation: u64,
    observer: Option<Observer>,
    report: ControlReport,
    sent: Option<Target>,
    endpoints: Option<(Endpoints, EndpointWatcher)>,
    volume: Option<VolumeWatcher>,
    next_retry: Instant,
}

impl<'a> Control<'a> {
    fn new(
        shared: &'a Shared,
        registry: Arc<Registry>,
        config: SessionConfig,
        tx: Sender<Message>,
    ) -> Self {
        let mut report = lock(&shared.control).clone();
        report.published = true;
        let settings = match config.settings {
            SettingsSource::Fixed(route) => SettingsState::Fixed(route),
            SettingsSource::File(path) => {
                // 先建监视器，再读文件，避免漏掉读取期间的修改。
                let watcher = SettingsWatcher::new(path);
                let settings = Settings::load(watcher.path()).unwrap_or_else(|e| {
                    report.settings_error = Some(e.to_string());
                    Settings::default()
                });
                SettingsState::File { watcher, settings }
            }
        };
        Self {
            shared,
            registry,
            tx,
            choice: config.endpoint,
            settings,
            scope: config.scope,
            generation: 0,
            observer: None,
            report,
            sent: None,
            endpoints: None,
            volume: None,
            next_retry: Instant::now(),
        }
    }

    fn start(&mut self) {
        self.connect_endpoints();
        let endpoint = match self.choice {
            EndpointChoice::Fixed(id) => Some(id),
            EndpointChoice::Default => self.default_endpoint(),
        };
        self.set_endpoint(endpoint);
        self.next_retry = Instant::now() + RETRY;
    }

    fn run(&mut self, rx: &Receiver<Message>) {
        loop {
            let timeout = match self.settings {
                SettingsState::File { .. } => SETTINGS_POLL,
                SettingsState::Fixed(_) => RETRY,
            };
            match rx.recv_timeout(timeout) {
                Ok(Message::Stop) | Err(RecvTimeoutError::Disconnected) => return,
                Ok(Message::Route(route)) => self.set_route(route),
                // 并发 set_scope 的投递顺序可能与取代次的顺序不同。
                Ok(Message::Scope(_, generation)) if generation <= self.generation => continue,
                Ok(Message::Scope(scope, generation)) => {
                    self.scope = scope;
                    self.generation = generation;
                    self.apply_scope();
                }
                Ok(Message::Endpoint(event)) => self.on_endpoint_event(&event),
                Ok(Message::Volume) => self.refresh_volume(),
                Err(RecvTimeoutError::Timeout) => {}
            }
            self.poll_settings();
            if Instant::now() >= self.next_retry {
                self.next_retry = Instant::now() + RETRY;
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
            EndpointEvent::Added(id) | EndpointEvent::StateChanged(id, _)
                if Some(id) == current =>
            {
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
        if self.sent.is_some() && endpoint == self.report.endpoint {
            return;
        }
        self.report.endpoint = endpoint;
        self.report.volume.level = None;
        self.apply_route();
        self.apply_scope();
        self.subscribe_volume();
        self.refresh_deployed();
        self.publish();
    }

    fn follow(&self) -> VolumeFollow {
        self.report.route.volume_follow
    }

    fn set_route(&mut self, route: RouteSettings) {
        self.settings = SettingsState::Fixed(route);
        self.report.settings_error = None;
        self.route_changed();
    }

    fn poll_settings(&mut self) {
        let SettingsState::File { watcher, settings } = &mut self.settings else {
            return;
        };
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
        let target = Target {
            endpoint: self.report.endpoint,
            mix: mix_config(&route),
        };
        if self.sent != Some(target) {
            self.shared.target.post(target);
            self.sent = Some(target);
        }
        self.apply_gain();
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
            self.generation,
            endpoint,
            self.observer.as_ref(),
        );
    }

    fn subscribe_volume(&mut self) {
        self.volume = None;
        self.report.volume.error = None;
        if self.follow() == VolumeFollow::Ignore {
            self.apply_gain();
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
        self.apply_gain();
        self.publish();
    }

    fn apply_gain(&mut self) {
        let gain = follow_gain(self.follow(), self.report.volume.level);
        self.report.volume.gain = gain;
        self.shared.gain.set(gain);
    }

    fn refresh_deployed(&mut self) {
        self.report.deployed = self.report.endpoint.and_then(|id| {
            RegistryStateStore::new(&RegistryLayout::system())
                .reader(id)
                .ok()
                .map(|sid| sid.is_some())
        });
    }

    fn publish(&self) {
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
