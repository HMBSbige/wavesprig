//! 端点清单：设备信息、效果链（CLSID 解析为名称与角色）、部署评估与 Hub 观察。只读。

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use wavesprig_core::{EndpointId, EndpointState, ProcessIdentity, Qpc, QpcFrequency};
use wavesprig_deploy::ports::{AudioProtection, EffectStore, PortError};
use wavesprig_deploy::{
    Assessment, Catalog, DeployError, Deployer, DeploymentState, Environment, FxSnapshot, FxValue,
    Journal, PropertyKey, Role, SignatureStatus, Step, assess, environment_reasons, format_clsid,
    parse_clsid, pid, registrations,
};
use wavesprig_session::receiving;
use wavesprig_shm::{is_process_alive, open_reader, qpc_frequency, qpc_now};
use wavesprig_transport::HubReader;
use wavesprig_win::{
    AudioServiceControl, Endpoints, RegistryAudioProtection, RegistryComponentRegistry,
    RegistryEffectStore, RegistryStateStore, dll_signature, port_error,
};

use crate::health::{self, Inputs};
use crate::model::{
    ComponentStatus, Deployment, Effect, EffectChain, EffectRole, Endpoint, HubView, SystemStatus,
};

pub(crate) struct Inventory {
    pub(crate) system: SystemStatus,
    pub(crate) endpoints: Vec<Endpoint>,
    pub(crate) errors: Vec<PortError>,
}

pub(crate) struct SystemReader {
    pub(crate) endpoints: Endpoints,
    protection: RegistryAudioProtection,
    effects: RegistryEffectStore,
    state: RegistryStateStore,
    components: RegistryComponentRegistry,
    signature: Option<(FileStamp, Option<SignatureStatus>)>,
    component: ComponentCache,
}

#[derive(Clone, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
}

impl FileStamp {
    fn of(path: &Path) -> io::Result<Self> {
        let meta = fs::metadata(path)?;
        Ok(Self {
            len: meta.len(),
            modified: meta.modified().ok(),
        })
    }
}

#[derive(Default)]
struct ComponentCache(HashMap<PathBuf, ([FileStamp; 2], ComponentStatus)>);

impl ComponentCache {
    fn status(&mut self, bundled: &Path, registered: &Path) -> ComponentStatus {
        let registered_stamp = match FileStamp::of(registered) {
            Ok(stamp) => stamp,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return ComponentStatus::Missing,
            Err(_) => return ComponentStatus::Unknown,
        };
        let Ok(bundled_stamp) = FileStamp::of(bundled) else {
            return ComponentStatus::Unknown;
        };
        let stamps = [registered_stamp, bundled_stamp];
        if let Some((cached, status)) = self.0.get(registered)
            && *cached == stamps
        {
            return *status;
        }
        let status = match (fs::read(registered), fs::read(bundled)) {
            (Ok(a), Ok(b)) if a == b => ComponentStatus::Current,
            (Ok(_), Ok(_)) => ComponentStatus::Outdated,
            _ => ComponentStatus::Unknown,
        };
        self.0.insert(registered.to_owned(), (stamps, status));
        status
    }

    fn overall(&mut self, bundled: &Path, registered: &[String]) -> ComponentStatus {
        self.0
            .retain(|path, _| registered.iter().any(|r| Path::new(r) == path));
        registered
            .iter()
            .map(|path| self.status(bundled, Path::new(path)))
            .max_by_key(|status| match status {
                ComponentStatus::Current => 0,
                ComponentStatus::Unknown => 1,
                ComponentStatus::Outdated => 2,
                ComponentStatus::Missing => 3,
                ComponentStatus::Unregistered => unreachable!("only registered paths are compared"),
            })
            .unwrap_or(ComponentStatus::Unregistered)
    }
}

impl SystemReader {
    pub(crate) fn new() -> Result<Self, PortError> {
        let layout = wavesprig_win::RegistryLayout::system();
        Ok(Self {
            endpoints: Endpoints::new().map_err(|e| port_error("access audio endpoints", e))?,
            protection: RegistryAudioProtection::new(&layout),
            effects: RegistryEffectStore::new(&layout),
            state: RegistryStateStore::new(&layout),
            components: RegistryComponentRegistry::new(&layout),
            signature: None,
            component: ComponentCache::default(),
        })
    }

    fn apo_signature(&mut self, dll: &Path) -> Option<SignatureStatus> {
        let key = FileStamp::of(dll).ok()?;
        if let Some((cached, status)) = &self.signature
            && *cached == key
        {
            return *status;
        }
        let status = dll_signature(dll).ok();
        self.signature = Some((key, status));
        status
    }

    pub(crate) fn read(&mut self, apo_dll: &Path, helper: &Path) -> Result<Inventory, PortError> {
        let list = self
            .endpoints
            .list()
            .map_err(|e| port_error("enumerate playback endpoints", e))?;
        let mut errors = Vec::new();
        let protected = self.protection.protected().unwrap_or_else(|e| {
            errors.push(e);
            true
        });
        let signature = self.apo_signature(apo_dll);
        let deployer = Deployer::new(
            &self.effects,
            &self.state,
            &self.components,
            &AudioServiceControl,
        );
        // 预检失败时由提权助手重新检查，不能据此开启保护。
        let protection_blocks = if protected {
            Vec::new()
        } else {
            deployer.protection_blocks().unwrap_or_else(|e| {
                errors.push(e.into());
                Vec::new()
            })
        };
        let env = Environment {
            audio_process_protected: protected,
            signature: signature.unwrap_or(SignatureStatus::Unsigned),
        };
        let state = deployer.state().unwrap_or_else(|e| {
            errors.push(match e {
                DeployError::State { message } => PortError::other(message),
                other => other.into(),
            });
            DeploymentState::default()
        });
        let pending = state
            .journal
            .as_ref()
            .map(journal_endpoints)
            .unwrap_or_default();
        let mut recorded: BTreeSet<_> = state.endpoints.keys().copied().collect();
        let mut shown = Vec::new();
        for info in list {
            if recorded.remove(&info.id)
                || matches!(info.state, EndpointState::Active | EndpointState::Unplugged)
            {
                let id = info.id;
                shown.push((id, Some(info), self.effects.snapshot(id)));
            }
        }
        shown.extend(
            recorded
                .into_iter()
                .map(|id| (id, None, self.effects.snapshot(id))),
        );
        let catalog = self.catalog(&state, shown.iter().filter_map(|(_, _, s)| s.as_ref().ok()));
        let mut endpoints = Vec::with_capacity(shown.len());
        for (id, info, snapshot) in shown {
            let evaluated = snapshot.and_then(|snapshot| {
                let catalog = catalog.as_ref().map_err(PortError::clone)?;
                let assessment = assess(&snapshot, state.endpoints.get(&id), &env, catalog);
                Ok((chain(&snapshot, catalog), deployment(assessment)))
            });
            let (chain, deployment) = evaluated
                .unwrap_or_else(|error| (EffectChain::default(), Deployment::Unknown { error }));
            let (name, device, state, is_default, format) = info
                .map(|i| {
                    (
                        i.friendly_name,
                        i.device_name,
                        Some(i.state),
                        i.is_default,
                        i.mix_format,
                    )
                })
                .unwrap_or_default();
            endpoints.push(Endpoint {
                id,
                name,
                device,
                state,
                is_default,
                format,
                health: health::classify(&Inputs {
                    state,
                    deployment: &deployment,
                    effects_disabled: chain.effects_disabled,
                    pending: pending.contains(&id),
                    protected,
                    hub: None,
                    bypassing: false,
                    recent_failure: None,
                }),
                hub: None,
                chain,
                deployment,
            });
        }
        endpoints.sort_by(|a, b| {
            let rank = |e: &Endpoint| {
                (
                    !e.is_default,
                    e.state != Some(EndpointState::Active),
                    e.state.is_none(),
                )
            };
            rank(a).cmp(&rank(b)).then_with(|| a.name.cmp(&b.name))
        });

        let registered = catalog
            .as_ref()
            .map_err(PortError::clone)
            .and_then(|catalog| registrations(&state, catalog, &self.components))
            .map(|registered| {
                let paths: BTreeSet<String> =
                    registered.into_values().map(|r| r.server_path).collect();
                paths.into_iter().collect()
            })
            .unwrap_or_else(|e| {
                errors.push(e);
                Vec::new()
            });
        let component = self.component.overall(apo_dll, &registered);
        Ok(Inventory {
            system: SystemStatus {
                audio_process_protected: protected,
                protection_blocks,
                apo_dll_present: apo_dll.is_file(),
                apo_signature: signature,
                helper: helper.to_owned(),
                helper_present: helper.is_file(),
                registered,
                component,
                install_refused: environment_reasons(&env),
                pending: state.journal.as_ref().map(|j| j.operation),
            },
            endpoints,
            errors,
        })
    }

    fn catalog<'s>(
        &self,
        state: &'s DeploymentState,
        snapshots: impl Iterator<Item = &'s FxSnapshot> + Clone,
    ) -> Result<Catalog, PortError> {
        let mut catalog = Catalog::read(
            state.components.values(),
            snapshots.clone(),
            &self.components,
        )?;
        catalog.look_up_hosted(&self.components)?;
        catalog.look_up(
            snapshots
                .flat_map(effect_texts)
                .filter_map(|(_, text)| parse_clsid(text)),
            &self.components,
        )?;
        Ok(catalog)
    }
}

/// 效果链各部分的 CLSID 文本：非空的组合列表优先于单值，旧式 LFX/GFX 在最后。
fn effect_texts(snapshot: &FxSnapshot) -> impl Iterator<Item = (Part, &str)> {
    let list = |part: Part, pids: [u32; 2]| {
        let [composite, single] = pids.map(PropertyKey::fx);
        let texts = match snapshot.get(&composite) {
            Some(FxValue::MultiString(list)) if !list.is_empty() => list.as_slice(),
            _ => match snapshot.get(&single) {
                Some(FxValue::String(text)) => std::slice::from_ref(text),
                _ => &[],
            },
        };
        texts.iter().map(move |text| (part, text.as_str()))
    };
    let legacy = [(Part::Lfx, pid::PRE_MIX), (Part::Gfx, pid::POST_MIX)]
        .into_iter()
        .filter_map(|(part, p)| {
            let text = snapshot.get(&PropertyKey::fx(p))?.as_str()?;
            Some((part, text))
        });
    list(Part::Stream, [pid::COMPOSITE_SFX, pid::SFX])
        .chain(list(Part::Mode, [pid::COMPOSITE_MFX, pid::MFX]))
        .chain(list(Part::Endpoint, [pid::COMPOSITE_EFX, pid::EFX]))
        .chain(legacy)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    Stream,
    Mode,
    Endpoint,
    Lfx,
    Gfx,
}

fn chain(snapshot: &FxSnapshot, catalog: &Catalog) -> EffectChain {
    let mut chain = EffectChain {
        store_present: snapshot.store_present,
        effects_disabled: snapshot.sysfx_disabled,
        ..EffectChain::default()
    };
    for (part, text) in effect_texts(snapshot) {
        let effect = effect(text.to_owned(), catalog);
        match part {
            Part::Stream => chain.stream.push(effect),
            Part::Mode => chain.mode.push(effect),
            Part::Endpoint => chain.endpoint.push(effect),
            Part::Lfx => chain.lfx = Some(effect),
            Part::Gfx => chain.gfx = Some(effect),
        }
    }
    chain
}

fn effect(clsid: String, catalog: &Catalog) -> Effect {
    let id = parse_clsid(&clsid);
    let name = id
        .and_then(|id| catalog.registration(id)?.properties.as_ref())
        .map(|p| p.friendly_name.clone())
        .filter(|name| !name.is_empty());
    let role = match id.map(|id| catalog.role(id)) {
        None | Some(Role::Foreign) => EffectRole::Foreign,
        Some(Role::Tap) => EffectRole::Tap,
        Some(Role::Host { hosted }) => EffectRole::Host {
            hosted: Box::new(effect(format_clsid(hosted), catalog)),
        },
    };
    Effect { clsid, name, role }
}

fn journal_endpoints(journal: &Journal) -> BTreeSet<EndpointId> {
    journal
        .steps
        .iter()
        .filter_map(|step| match step {
            Step::Effect { endpoint, .. } | Step::Reader { endpoint, .. } => Some(*endpoint),
            Step::Component { .. } => None,
        })
        .collect()
}

fn deployment(assessment: Assessment) -> Deployment {
    match assessment {
        Assessment::Ready { .. } => Deployment::Ready,
        Assessment::Unsupported { reasons } => Deployment::Unsupported { reasons },
        Assessment::Enabled => Deployment::Enabled,
        Assessment::Drifted {
            recorded: true,
            entry_present: false,
            ..
        } => Deployment::Overridden,
        Assessment::Drifted {
            recorded: true,
            diffs,
            ..
        } => Deployment::Modified {
            changes: diffs.len(),
        },
        Assessment::Drifted {
            recorded: false, ..
        } => Deployment::Unrecorded,
    }
}

pub(crate) fn observe_hub(endpoint: EndpointId) -> Option<HubView> {
    let reader = open_reader(endpoint).ok()??;
    Some(hub_view(&reader, qpc_now(), qpc_frequency(), |owner| {
        is_process_alive(owner.pid, Some(owner.created))
    }))
}

fn hub_view(
    reader: &HubReader,
    now: Qpc,
    frequency: QpcFrequency,
    mut alive: impl FnMut(ProcessIdentity) -> bool,
) -> HubView {
    let diagnostics = reader.diagnostics();
    let (mut streams, mut receiving_streams) = (0, 0);
    for s in reader.streams().filter(|s| !s.ended && alive(s.key.owner)) {
        streams += 1;
        receiving_streams += usize::from(receiving(s.last_block, now, frequency));
    }
    HubView {
        host_pid: reader.host().map(|h| h.pid),
        streams,
        receiving: receiving_streams,
        streams_opened: diagnostics.streams_opened,
        streams_rejected: diagnostics.streams_rejected,
        failures: diagnostics.failures,
        last_failure: diagnostics.last_failure,
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;
    use wavesprig_core::EndpointId;
    use wavesprig_deploy::{APO_CLSID, Operation};

    use super::*;
    use crate::testing::TempDir;

    #[test]
    fn drift_distinguishes_overrides_edits_and_orphan_entries() {
        let drifted = |recorded, entry_present| {
            deployment(Assessment::Drifted {
                recorded,
                entry_present,
                diffs: Vec::new(),
            })
        };
        assert_eq!(drifted(true, false), Deployment::Overridden);
        assert_eq!(drifted(true, true), Deployment::Modified { changes: 0 });
        assert_eq!(drifted(false, true), Deployment::Unrecorded);
        assert!(Deployment::Overridden.deployed() && !Deployment::Overridden.entry_present());
    }

    #[test]
    fn component_is_compared_by_content() {
        let temp = TempDir::new("component");
        let bundled = temp.path().join("bundled.dll");
        let registered = temp.path().join("installed.dll");
        let mut cache = ComponentCache::default();
        fs::write(&bundled, b"v1").unwrap();
        assert_eq!(
            cache.status(&bundled, &registered),
            ComponentStatus::Missing
        );
        fs::write(&registered, b"v1").unwrap();
        assert_eq!(
            cache.status(&bundled, &registered),
            ComponentStatus::Current
        );
        fs::write(&bundled, b"v2-longer").unwrap();
        assert_eq!(
            cache.status(&bundled, &registered),
            ComponentStatus::Outdated
        );
        fs::remove_file(&bundled).unwrap();
        assert_eq!(
            cache.status(&bundled, &registered),
            ComponentStatus::Unknown
        );
    }

    #[test]
    fn components_combine_into_the_most_pressing_status() {
        let temp = TempDir::new("components");
        let bundled = temp.path().join("bundled.dll");
        let [current, outdated, gone] =
            ["a.dll", "b.dll", "c.dll"].map(|n| temp.path().join(n).to_string_lossy().into_owned());
        fs::write(&bundled, b"v2").unwrap();
        fs::write(&current, b"v2").unwrap();
        fs::write(&outdated, b"v1").unwrap();
        let mut cache = ComponentCache::default();
        let mut paths = Vec::new();
        assert_eq!(
            cache.overall(&bundled, &paths),
            ComponentStatus::Unregistered
        );
        for (path, status) in [
            (current, ComponentStatus::Current),
            (outdated, ComponentStatus::Outdated),
            (gone, ComponentStatus::Missing),
        ] {
            paths.push(path);
            assert_eq!(cache.overall(&bundled, &paths), status);
        }
    }

    #[test]
    fn chain_resolves_names_and_roles() {
        use wavesprig_deploy::memory::{MemorySystem, World};
        use wavesprig_deploy::{
            ApoProperties, ApoRegistration, ComponentRegistration, proxy_clsid,
        };

        let hosted = uuid::uuid!("12345678-9abc-4def-8123-456789abcdef");
        let unnamed = uuid::uuid!("13ab3ebd-137e-4903-9d89-60be8277fd17");
        let properties = |name: &str| ApoProperties {
            friendly_name: name.into(),
            ..ComponentRegistration::wavesprig("").properties
        };
        let original = |name: &str| ApoRegistration {
            server_path: r"C:\Windows\System32\DriverStore\x.dll".into(),
            server_present: true,
            properties: Some(properties(name)),
            hosts: None,
        };
        let proxy = ComponentRegistration::proxy("", hosted, &properties("Vendor SFX"));
        let registry = MemorySystem::new(World {
            apos: [(hosted, original("Vendor SFX")), (unnamed, original(""))].into(),
            components: [(proxy.clsid, proxy.clone())].into(),
            ..World::default()
        });
        let text = format_clsid;
        let snapshot = FxSnapshot {
            store_present: true,
            sysfx_disabled: false,
            values: [
                (
                    PropertyKey::fx(pid::COMPOSITE_SFX),
                    FxValue::MultiString(vec![
                        text(proxy_clsid(hosted)),
                        text(APO_CLSID),
                        "not a clsid".into(),
                    ]),
                ),
                (PropertyKey::fx(pid::MFX), FxValue::String(text(unnamed))),
                (
                    PropertyKey::fx(pid::PRE_MIX),
                    FxValue::String(text(proxy_clsid(hosted))),
                ),
                (
                    PropertyKey::fx(pid::POST_MIX),
                    FxValue::String(text(hosted)),
                ),
            ]
            .into(),
        };
        let mut catalog = Catalog::read([], [&snapshot], &registry).unwrap();
        catalog.look_up_hosted(&registry).unwrap();
        catalog.look_up([unnamed, hosted], &registry).unwrap();
        let chain = chain(&snapshot, &catalog);
        let foreign = |clsid: Uuid, name: Option<&str>| Effect {
            clsid: text(clsid),
            name: name.map(str::to_owned),
            role: EffectRole::Foreign,
        };
        let host = Effect {
            clsid: text(proxy.clsid),
            name: Some("WaveSprig Tap hosting Vendor SFX".into()),
            role: EffectRole::Host {
                hosted: Box::new(foreign(hosted, Some("Vendor SFX"))),
            },
        };
        assert_eq!(
            chain.stream,
            [
                host.clone(),
                Effect {
                    clsid: text(APO_CLSID),
                    name: None,
                    role: EffectRole::Tap,
                },
                Effect {
                    clsid: "not a clsid".into(),
                    name: None,
                    role: EffectRole::Foreign,
                },
            ]
        );
        assert_eq!(chain.mode, [foreign(unnamed, None)]);
        assert_eq!(chain.lfx, Some(host.clone()));
        assert_eq!(chain.gfx, Some(foreign(hosted, Some("Vendor SFX"))));
        assert!(chain.modern());
        assert_eq!(chain.pre_mix(), &chain.stream[..]);
        assert_eq!(chain.post_mix(), [&foreign(unnamed, None)]);
        assert_eq!(chain.our_position(), Some(0));

        let legacy = FxSnapshot {
            values: snapshot
                .values
                .into_iter()
                .filter(|(key, _)| [pid::PRE_MIX, pid::POST_MIX].contains(&key.pid))
                .collect(),
            ..snapshot
        };
        let chain = super::chain(&legacy, &catalog);
        assert!(!chain.modern());
        assert_eq!(chain.pre_mix(), [host]);
        assert_eq!(chain.post_mix(), [&foreign(hosted, Some("Vendor SFX"))]);
        assert_eq!(chain.our_position(), Some(0));
    }

    #[test]
    fn hub_view_counts_streams_with_recent_blocks() {
        use std::sync::Arc;
        use wavesprig_core::StreamFormat;
        use wavesprig_transport::{BlockInfo, HeapMemory, HubWriter, Samples};

        const FREQ: u64 = 10_000_000;
        let frequency = QpcFrequency::new(FREQ).unwrap();
        let ms = |n: u64| Qpc::from_ticks(1_000 * FREQ + n * FREQ / 1000);
        let host = ProcessIdentity {
            pid: 100,
            created: 7,
        };
        let memory = Arc::new(HeapMemory::new());
        let writer = HubWriter::new(memory.clone(), host, frequency).unwrap();
        let reader = HubReader::new(memory).unwrap();
        let format = StreamFormat::new(48_000, 2, wavesprig_core::ChannelMask::STEREO).unwrap();
        let mut streams: Vec<_> = (0..5)
            .map(|_| writer.open_stream(format, ms(0), |_, _| true).unwrap())
            .collect();
        let samples = vec![0.25; 480 * 2];
        let mut push = |stream: usize, at: u64, silent: bool| {
            let source = if silent {
                Samples::Silent
            } else {
                Samples::Interleaved(samples.as_ptr())
            };
            let info = BlockInfo {
                frames: 480,
                qpc: ms(at),
                engine_time: None,
                discontinuity: false,
            };
            // SAFETY: `samples` 恰有 480 帧立体声，调用期间不被修改。
            unsafe { streams[stream].push(source, info) }.unwrap();
        };
        // 0：打开但没有块；1：有块后停止；2：持续有块；3：持续的静音块；4：已结束。
        for at in (0..=2_000).step_by(10) {
            if at <= 500 {
                push(1, at, false);
            }
            push(2, at, false);
            push(3, at, true);
            push(4, at, false);
        }
        drop(streams.remove(4));
        let view = |now: u64, alive: &dyn Fn(ProcessIdentity) -> bool| {
            let view = hub_view(&reader, ms(now), frequency, alive);
            (view.host_pid, view.streams, view.receiving)
        };
        let anyone = |_| true;

        assert_eq!(view(2_000, &anyone), (Some(100), 4, 2));
        assert_eq!(view(1_400, &anyone), (Some(100), 4, 3));
        assert_eq!(view(3_100, &anyone), (Some(100), 4, 0));
        assert_eq!(view(2_000, &|owner| owner != host), (Some(100), 0, 0));
    }

    #[test]
    fn journal_endpoints_skip_component_steps() {
        let a = EndpointId::from_u128(1);
        let b = EndpointId::from_u128(2);
        let journal = Journal {
            operation: Operation::Enable,
            steps: vec![
                Step::Component {
                    clsid: APO_CLSID,
                    old: None,
                    new: None,
                },
                Step::Reader {
                    endpoint: a,
                    old: None,
                    new: Some("S-1-5-21-1-2-3-1001".into()),
                },
                Step::Effect {
                    endpoint: b,
                    key: wavesprig_deploy::COMPOSITE_SFX,
                    old: None,
                    new: None,
                },
            ],
        };
        assert_eq!(journal_endpoints(&journal), BTreeSet::from([a, b]));
    }
}
