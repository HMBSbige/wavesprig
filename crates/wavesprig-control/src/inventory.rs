use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use wavesprig_core::{EndpointId, EndpointState, ProcessIdentity, Qpc, QpcFrequency};
use wavesprig_deploy::ports::{AudioProtection, PortError};
use wavesprig_deploy::{
    Assessment, Catalog, DeployError, Deployer, DeploymentState, Environment, FxSnapshot, FxValue,
    Journal, PropertyKey, Role, SignatureStatus, Step, assess, environment_reasons, format_clsid,
    parse_clsid, pid,
};
use wavesprig_session::receiving;
use wavesprig_shm::{is_process_alive, open_reader, qpc_frequency, qpc_now};
use wavesprig_transport::HubReader;
use wavesprig_win::{
    AudioServiceControl, Endpoints, RegistryAudioProtection, RegistryComponentRegistry,
    RegistryEffectStore, RegistryStateStore, check_apo, port_error,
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
    signature: Result<Option<SignatureStatus>, PortError>,
    component: ComponentCache,
}

struct ComponentCache {
    apo: &'static [u8],
    entries: HashMap<PathBuf, (SystemTime, ComponentStatus)>,
}

impl ComponentCache {
    fn new(apo: &'static [u8]) -> Self {
        Self {
            apo,
            entries: HashMap::new(),
        }
    }

    fn status(&mut self, registered: &Path) -> ComponentStatus {
        let metadata = match fs::metadata(registered) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.entries.remove(registered);
                return ComponentStatus::Missing;
            }
            Err(_) => return ComponentStatus::Unknown,
        };
        if metadata.len() != self.apo.len() as u64 {
            self.entries.remove(registered);
            return ComponentStatus::Outdated;
        }
        let modified = metadata.modified().ok();
        if let Some((cached, status)) = self.entries.get(registered)
            && Some(*cached) == modified
        {
            return *status;
        }
        let status = match fs::read(registered) {
            Ok(data) if data == self.apo => ComponentStatus::Current,
            Ok(_) => ComponentStatus::Outdated,
            Err(_) => return ComponentStatus::Unknown,
        };
        if let Some(stamp) = modified {
            self.entries.insert(registered.to_owned(), (stamp, status));
        }
        status
    }

    fn overall(&mut self, registered: &[String]) -> ComponentStatus {
        self.entries
            .retain(|path, _| registered.iter().any(|r| Path::new(r) == path));
        registered
            .iter()
            .map(|path| self.status(Path::new(path)))
            .max()
            .unwrap_or_default()
    }
}

impl SystemReader {
    pub(crate) fn new(apo: &'static [u8]) -> Result<Self, PortError> {
        let layout = wavesprig_win::RegistryLayout::system();
        Ok(Self {
            endpoints: Endpoints::new().map_err(|e| port_error("access audio endpoints", &e))?,
            protection: RegistryAudioProtection::new(&layout),
            effects: RegistryEffectStore::new(&layout),
            state: RegistryStateStore::new(&layout),
            components: RegistryComponentRegistry::new(&layout),
            signature: check_apo(apo),
            component: ComponentCache::new(apo),
        })
    }

    pub(crate) fn read(&mut self) -> Result<Inventory, PortError> {
        let list = self
            .endpoints
            .list()
            .map_err(|e| port_error("enumerate playback endpoints", &e))?;
        let mut errors = Vec::new();
        let protection = self
            .protection
            .protected()
            .inspect_err(|e| errors.push(e.clone()));
        let protected = protection.as_ref().copied().unwrap_or(true);
        let deployer = Deployer::new(
            &self.effects,
            &self.state,
            &self.components,
            &AudioServiceControl,
        );
        let signature = self.signature.clone().unwrap_or_else(|e| {
            errors.push(e);
            None
        });
        let env = Environment::preview(protected, signature);
        let state = deployer.state().unwrap_or_else(|e| {
            errors.push(match e {
                DeployError::State { message } => PortError::other(message),
                other => other.into(),
            });
            DeploymentState::default()
        });
        let pending = state.journal.as_ref().map_or_default(journal_endpoints);
        let mut recorded: BTreeSet<_> = state.endpoints.keys().copied().collect();
        let mut shown = Vec::new();
        for info in list {
            if recorded.remove(&info.id)
                || matches!(info.state, EndpointState::Active | EndpointState::Unplugged)
            {
                shown.push((info.id, Some(info)));
            }
        }
        shown.extend(recorded.into_iter().map(|id| (id, None)));
        let mut scan = deployer.inspect(&state, shown.iter().map(|&(id, _)| id), &env);
        errors.extend(scan.errors);
        let protection_blocks = scan.protection_blocks;
        let paths: BTreeSet<_> = scan
            .registrations
            .into_iter()
            .map(|r| r.server_path)
            .collect();
        let registered: Vec<_> = paths.into_iter().collect();
        if let Ok(catalog) = &mut scan.catalog {
            let extra = shown
                .iter()
                .filter_map(|(id, _)| scan.snapshots.get(id)?.as_ref().ok())
                .flat_map(effect_texts)
                .filter_map(|(_, text)| parse_clsid(text));
            if let Err(error) = catalog
                .look_up(extra, &self.components)
                .and_then(|()| catalog.look_up_hosted(&self.components))
            {
                errors.push(error);
            }
        }
        let mut endpoints = Vec::with_capacity(shown.len());
        for (id, info) in shown {
            let snapshot = scan
                .snapshots
                .get(&id)
                .ok_or_else(|| PortError::other(format!("missing effects snapshot for {id}")))?;
            let evaluated = snapshot.as_ref().and_then(|snapshot| {
                let catalog = scan.catalog.as_ref()?;
                let assessment = assess(snapshot, state.endpoints.get(&id), &env, catalog);
                Ok((chain(snapshot, catalog), deployment(assessment)))
            });
            let (chain, deployment) = evaluated.unwrap_or_else(|error| {
                (
                    EffectChain::default(),
                    Deployment::Unknown {
                        error: error.clone(),
                    },
                )
            });
            let (name, device, state, is_default, format) = info.map_or_default(|i| {
                (
                    i.friendly_name,
                    i.device_name,
                    Some(i.state),
                    i.is_default,
                    i.mix_format,
                )
            });
            endpoints.push(Endpoint {
                id,
                name,
                device,
                state,
                is_default,
                format,
                health: match &protection {
                    Err(error) => health::Health::Unknown {
                        error: error.clone(),
                    },
                    Ok(_) => health::classify(&Inputs {
                        state,
                        deployment: &deployment,
                        effects_disabled: chain.effects_disabled,
                        pending: pending.contains(&id),
                        protected,
                        hub: None,
                        bypassing: false,
                        recent_failure: None,
                    }),
                },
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

        let component = if registered.is_empty() && !errors.is_empty() {
            ComponentStatus::Unknown
        } else {
            self.component.overall(&registered)
        };
        Ok(Inventory {
            system: SystemStatus {
                audio_process_protected: protection.ok(),
                protection_blocks,
                apo_signature: signature,
                registered,
                component,
                install_refused: environment_reasons(&env),
                pending: state.journal.as_ref().map(|j| j.operation),
            },
            endpoints,
            errors,
        })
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
        let temp = tempfile::tempdir().unwrap();
        let registered = temp.path().join("installed.dll");
        let mut cache = ComponentCache::new(b"v1");
        assert_eq!(cache.status(&registered), ComponentStatus::Missing);
        fs::write(&registered, b"v1").unwrap();
        assert_eq!(cache.status(&registered), ComponentStatus::Current);
        fs::write(&registered, b"v2-longer").unwrap();
        assert_eq!(cache.status(&registered), ComponentStatus::Outdated);
        fs::remove_file(&registered).unwrap();
        assert_eq!(cache.status(&registered), ComponentStatus::Missing);
    }

    #[test]
    fn components_combine_into_the_most_pressing_status() {
        let temp = tempfile::tempdir().unwrap();
        let [current, outdated, gone] =
            ["a.dll", "b.dll", "c.dll"].map(|n| temp.path().join(n).to_string_lossy().into_owned());
        fs::write(&current, b"v2").unwrap();
        fs::write(&outdated, b"v1").unwrap();
        let mut cache = ComponentCache::new(b"v2");
        let mut paths = Vec::new();
        assert_eq!(cache.overall(&paths), ComponentStatus::Unregistered);
        for (path, status) in [
            (current, ComponentStatus::Current),
            (outdated, ComponentStatus::Outdated),
            (gone, ComponentStatus::Missing),
        ] {
            paths.push(path);
            assert_eq!(cache.overall(&paths), status);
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
