//! 端口的内存实现，可在任意一次写入处注入失败或中断，供本 crate 与上层测试使用。

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::time::Duration;

use uuid::Uuid;
use wavesprig_core::EndpointId;

use crate::component::{ApoRegistration, ComponentRegistration};
use crate::key::PropertyKey;
use crate::ports::{
    AudioProtection, AudioService, ComponentRegistry, EffectStore, ModuleProbe, PortError,
    ServiceControl, ServiceReport, ServiceState, StateStore,
};
use crate::snapshot::FxSnapshot;
use crate::value::FxValue;

/// 按写入次序注入的故障；所有端口的写入共用一个计数。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// 第 n 次写入（从 0 计）失败且不生效，之后恢复正常。
    FailWrite(usize),
    /// 成功完成 n 次写入后进程中断：此后读写全部失败，直到 [`MemorySystem::restart`]。
    CrashAfter(usize),
}

#[derive(Default)]
pub struct MemorySystem {
    world: RefCell<World>,
    modules: RefCell<BTreeMap<String, Result<bool, PortError>>>,
    audio: RefCell<AudioHost>,
    fault: Cell<Option<Fault>>,
    crashed: Cell<bool>,
    writes: Cell<usize>,
}

struct AudioHost {
    query: Result<Option<u32>, PortError>,
    next_pid: u32,
}

impl Default for AudioHost {
    fn default() -> Self {
        Self {
            query: Ok(Some(1000)),
            next_pid: 1004,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct World {
    pub endpoints: BTreeMap<EndpointId, FxSnapshot>,
    pub state: Option<String>,
    pub readers: BTreeMap<EndpointId, String>,
    pub components: BTreeMap<Uuid, ComponentRegistration>,
    pub apos: BTreeMap<Uuid, ApoRegistration>,
    pub last_operation: Option<String>,
    /// `DisableProtectedAudioDG` 为 DWORD 1，即音频保护已关闭。
    pub protection_disabled: bool,
}

impl MemorySystem {
    pub fn new(world: World) -> Self {
        Self {
            world: RefCell::new(world),
            ..Self::default()
        }
    }

    pub fn world(&self) -> World {
        self.world.borrow().clone()
    }

    /// 绕过故障注入直接修改，模拟驱动或用户的外部改动。
    pub fn external(&self, change: impl FnOnce(&mut World)) {
        change(&mut self.world.borrow_mut());
    }

    pub fn set_module(&self, path: impl Into<String>, loaded: Result<bool, PortError>) {
        self.modules.borrow_mut().insert(path.into(), loaded);
    }

    pub fn set_audio_service(&self, pid: Result<Option<u32>, PortError>) {
        self.audio.borrow_mut().query = pid;
    }

    pub fn inject(&self, fault: Option<Fault>) {
        self.fault.set(fault);
        self.writes.set(0);
    }

    pub fn restart(&self) {
        self.crashed.set(false);
        self.inject(None);
    }

    /// 自上次 [`Self::inject`] 以来成功完成的写入次数。
    pub fn writes(&self) -> usize {
        self.writes.get()
    }

    fn view<T>(&self, f: impl FnOnce(&World) -> T) -> Result<T, PortError> {
        if self.crashed.get() {
            return Err(PortError::other("process interrupted"));
        }
        Ok(f(&self.world.borrow()))
    }

    fn mutate(&self, f: impl FnOnce(&mut World)) -> Result<(), PortError> {
        if self.crashed.get() {
            return Err(PortError::other("process interrupted"));
        }
        let n = self.writes.get();
        match self.fault.get() {
            Some(Fault::FailWrite(at)) if at == n => {
                self.fault.set(None);
                return Err(PortError::other(format!("injected failure of write {n}")));
            }
            Some(Fault::CrashAfter(at)) if at == n => {
                self.crashed.set(true);
                return Err(PortError::other(format!(
                    "injected interruption before write {n}"
                )));
            }
            _ => {}
        }
        f(&mut self.world.borrow_mut());
        self.writes.set(n + 1);
        Ok(())
    }
}

impl EffectStore for MemorySystem {
    fn endpoints(&self) -> Result<Vec<EndpointId>, PortError> {
        self.view(|w| {
            w.endpoints
                .iter()
                .filter(|(_, s)| s.store_present)
                .map(|(id, _)| *id)
                .collect()
        })
    }

    fn snapshot(&self, endpoint: EndpointId) -> Result<FxSnapshot, PortError> {
        self.view(|w| w.endpoints.get(&endpoint).cloned().unwrap_or_default())
    }

    fn read(&self, endpoint: EndpointId, key: &PropertyKey) -> Result<Option<FxValue>, PortError> {
        self.view(|w| w.endpoints.get(&endpoint)?.get(key).cloned())
    }

    fn write(
        &self,
        endpoint: EndpointId,
        key: &PropertyKey,
        value: Option<&FxValue>,
    ) -> Result<(), PortError> {
        let present = self.view(|w| w.endpoints.get(&endpoint).is_some_and(|s| s.store_present))?;
        if !present {
            return Err(PortError::other(format!(
                "endpoint {endpoint} has no effect store"
            )));
        }
        self.mutate(|w| {
            #[expect(
                clippy::expect_used,
                reason = "已确认端点存在，故障注入不会修改端点集合"
            )]
            let values = &mut w
                .endpoints
                .get_mut(&endpoint)
                .expect("presence checked above")
                .values;
            match value {
                Some(value) => values.insert(*key, value.clone()),
                None => values.remove(key),
            };
        })
    }
}

impl StateStore for MemorySystem {
    fn load_state(&self) -> Result<Option<String>, PortError> {
        self.view(|w| w.state.clone())
    }

    fn save_state(&self, json: Option<&str>) -> Result<(), PortError> {
        self.mutate(|w| w.state = json.map(str::to_owned))
    }

    fn reader(&self, endpoint: EndpointId) -> Result<Option<String>, PortError> {
        self.view(|w| w.readers.get(&endpoint).cloned())
    }

    fn set_reader(&self, endpoint: EndpointId, sid: Option<&str>) -> Result<(), PortError> {
        self.mutate(|w| match sid {
            Some(sid) => {
                w.readers.insert(endpoint, sid.to_owned());
            }
            None => {
                w.readers.remove(&endpoint);
            }
        })
    }

    fn readers(&self) -> Result<Vec<EndpointId>, PortError> {
        self.view(|w| w.readers.keys().copied().collect())
    }

    fn last_operation(&self) -> Result<Option<String>, PortError> {
        self.view(|w| w.last_operation.clone())
    }

    fn save_last_operation(&self, json: &str) -> Result<(), PortError> {
        self.mutate(|w| w.last_operation = Some(json.to_owned()))
    }
}

impl ComponentRegistry for MemorySystem {
    fn read(&self, clsid: Uuid) -> Result<Option<ComponentRegistration>, PortError> {
        self.view(|w| w.components.get(&clsid).cloned())
    }

    fn write(
        &self,
        clsid: Uuid,
        registration: Option<&ComponentRegistration>,
    ) -> Result<(), PortError> {
        self.mutate(|w| match registration {
            Some(r) => {
                w.components.insert(clsid, r.clone());
            }
            None => {
                w.components.remove(&clsid);
            }
        })
    }

    /// WaveSprig 自己的组件也注册在 `Classes` 下，优先于 [`World::apos`]；内存中不模拟文件，DLL 视为存在。
    fn find(&self, clsid: Uuid) -> Result<Option<ApoRegistration>, PortError> {
        self.view(|w| match w.components.get(&clsid) {
            Some(r) => Some(ApoRegistration {
                server_path: r.server_path.clone(),
                server_present: true,
                properties: Some(r.properties.clone()),
                hosts: r.hosts,
            }),
            None => w.apos.get(&clsid).cloned(),
        })
    }
}

impl ModuleProbe for MemorySystem {
    fn is_loaded(&self, path: &str) -> Result<bool, PortError> {
        self.view(|_| ())?;
        self.modules
            .borrow()
            .get(path)
            .cloned()
            .unwrap_or(Ok(false))
    }
}

impl AudioService for MemorySystem {
    fn process_id(&self) -> Result<Option<u32>, PortError> {
        self.view(|_| ())?;
        self.audio.borrow().query.clone()
    }
}

impl AudioProtection for MemorySystem {
    fn protected(&self) -> Result<bool, PortError> {
        self.view(|w| !w.protection_disabled)
    }

    fn set_protected(&self, protected: bool) -> Result<(), PortError> {
        self.mutate(|w| w.protection_disabled = !protected)
    }
}

impl ServiceControl for MemorySystem {
    fn restart_audio(&self, _timeout: Duration) -> Result<ServiceReport, PortError> {
        self.mutate(|_| ())?;
        let mut audio = self.audio.borrow_mut();
        audio.query = Ok(Some(audio.next_pid));
        audio.next_pid += 4;
        drop(audio);
        Ok(ServiceReport {
            stopped: vec!["AudioSrv".into()],
            final_states: BTreeMap::from([("AudioSrv".into(), ServiceState::Running)]),
            failures: Vec::new(),
        })
    }
}
