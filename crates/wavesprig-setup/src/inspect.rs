//! 只读命令 `status` 与 `plan`：不需要提权，不写入任何位置。

use serde::Serialize;
use wavesprig_core::{EndpointId, EndpointState};
use wavesprig_deploy::helper::{DllView, EndpointView, Exit, Output, PlanView, StatusView};
use wavesprig_deploy::ports::{AudioProtection, PortError, StateStore};
use wavesprig_deploy::{DeployError, Deployer, Environment, SignatureStatus};
use wavesprig_win::{
    AudioServiceControl, Endpoints, RegistryAudioProtection, RegistryComponentRegistry,
    RegistryEffectStore, RegistryLayout, RegistryStateStore, dll_signature, io_error, is_elevated,
    port_error,
};

use crate::text::Texts;
use crate::{Failure, bundled_dll, dll};

struct ReadContext {
    effects: RegistryEffectStore,
    state: RegistryStateStore,
    components: RegistryComponentRegistry,
    env: Environment,
    dll: DllView,
}

impl ReadContext {
    fn new(layout: &RegistryLayout) -> Result<Self, Failure> {
        let path = bundled_dll()?;
        let present = path.is_file();
        let (signature, problem) = if present {
            let problem = std::fs::read(&path)
                .map_err(|e| io_error(format_args!("read {}", path.display()), &e))
                .and_then(|data| dll::check(&data).map_err(PortError::from))
                .err();
            match dll_signature(&path) {
                Ok(signature) => (Some(signature), problem),
                Err(e) => (None, Some(port_error("check the DLL signature", e))),
            }
        } else {
            (None, None)
        };
        Ok(Self {
            effects: RegistryEffectStore::new(layout),
            state: RegistryStateStore::new(layout),
            components: RegistryComponentRegistry::new(layout),
            env: Environment {
                audio_process_protected: RegistryAudioProtection::new(layout)
                    .protected()
                    .map_err(|e| Failure(Exit::Store, e))?,
                signature: signature.unwrap_or(SignatureStatus::Unsigned),
            },
            dll: DllView {
                path: path.to_string_lossy().into_owned(),
                present,
                signature,
                problem,
            },
        })
    }

    fn deployer(&self) -> Deployer<'_> {
        Deployer::new(
            &self.effects,
            &self.state,
            &self.components,
            &AudioServiceControl,
        )
    }
}

fn store(error: DeployError) -> Failure {
    Failure(Exit::Store, error.into())
}

pub(super) fn status(layout: &RegistryLayout, as_json: bool) -> Result<String, Failure> {
    let context = ReadContext::new(layout)?;
    let deployer = context.deployer();
    let mut state = deployer.state().map_err(store)?;
    let list = Endpoints::new()
        .and_then(|e| e.list())
        .map_err(|e| Failure(Exit::Failed, port_error("list playback endpoints", e)))?;
    let mut endpoints = Vec::new();
    for info in list {
        let recorded = state.endpoints.remove(&info.id).is_some();
        if info.state == EndpointState::Active || recorded {
            endpoints.push(EndpointView {
                id: info.id,
                name: info.friendly_name,
                device: info.device_name,
                state: Some(info.state),
                is_default: info.is_default,
                recorded,
                assessment: deployer.assess(info.id, &context.env).map_err(store)?,
            });
        }
    }
    for id in state.endpoints.into_keys() {
        endpoints.push(EndpointView {
            id,
            name: String::new(),
            device: String::new(),
            state: None,
            is_default: false,
            recorded: true,
            assessment: deployer.assess(id, &context.env).map_err(store)?,
        });
    }
    let status = StatusView {
        elevated: is_elevated().unwrap_or(false),
        audio_process_protected: context.env.audio_process_protected,
        components: deployer
            .registrations()
            .map_err(store)?
            .into_values()
            .collect(),
        pending: state.journal.map(|j| j.operation),
        last_operation: context
            .state
            .last_operation()
            .map_err(|e| Failure(Exit::Store, e))?
            .and_then(|json| Output::from_json(&json).ok()),
        dll: context.dll,
        endpoints,
    };
    Ok(if as_json {
        json(&status)
    } else {
        Texts::system().status(&status)
    })
}

pub(super) fn plan(
    layout: &RegistryLayout,
    endpoint: EndpointId,
    as_json: bool,
) -> Result<String, Failure> {
    let context = ReadContext::new(layout)?;
    let assessment = context
        .deployer()
        .assess(endpoint, &context.env)
        .map_err(store)?;
    let name = Endpoints::new()
        .and_then(|e| e.info(endpoint))
        .ok()
        .flatten()
        .map(|i| i.friendly_name);
    let plan = PlanView {
        endpoint,
        name,
        environment: context.env,
        dll: context.dll,
        assessment,
    };
    Ok(if as_json {
        json(&plan)
    } else {
        Texts::system().plan(&plan)
    })
}

fn json(value: &impl Serialize) -> String {
    serde_json::to_string_pretty(value).expect("output serializes")
}
