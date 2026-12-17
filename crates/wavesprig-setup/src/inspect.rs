use wavesprig_core::{EndpointId, EndpointState};
use wavesprig_deploy::helper::{DllView, EndpointView, Exit, Output, PlanView, StatusView};
use wavesprig_deploy::ports::StateStore;
use wavesprig_deploy::{DeployError, Environment};
use wavesprig_win::{Endpoints, check_apo, is_elevated, port_error};

use crate::text::Texts;
use crate::{Failure, Setup, json};

fn store(error: DeployError) -> Failure {
    Failure(Exit::Store, error.into())
}

impl Setup<'_> {
    fn preview(&self) -> Result<(Environment, DllView), Failure> {
        let (signature, problem) = match check_apo(self.apo) {
            Ok(signature) => (signature, None),
            Err(error) => (None, Some(error)),
        };
        let env = Environment::preview(self.protected()?, signature);
        Ok((env, DllView { signature, problem }))
    }

    pub(super) fn status(&self, as_json: bool) -> Result<String, Failure> {
        let (env, dll) = self.preview()?;
        let state = self.deployer.state().map_err(store)?;
        let list = Endpoints::new()
            .and_then(|e| e.list())
            .map_err(|e| Failure(Exit::Failed, port_error("list playback endpoints", e)))?;
        let active = list
            .iter()
            .filter(|info| info.state == EndpointState::Active)
            .map(|info| info.id)
            .collect();
        let (mut assessments, components) = self
            .deployer
            .assess_all(&state, &active, &env)
            .map_err(store)?;
        let mut endpoints = Vec::with_capacity(assessments.len());
        for info in list {
            if let Some(assessment) = assessments.remove(&info.id) {
                endpoints.push(EndpointView {
                    id: info.id,
                    name: info.friendly_name,
                    device: info.device_name,
                    state: Some(info.state),
                    is_default: info.is_default,
                    recorded: state.endpoints.contains_key(&info.id),
                    assessment,
                });
            }
        }
        for (id, assessment) in assessments {
            endpoints.push(EndpointView {
                id,
                name: String::new(),
                device: String::new(),
                state: None,
                is_default: false,
                recorded: true,
                assessment,
            });
        }
        let status = StatusView {
            elevated: is_elevated().unwrap_or(false),
            audio_process_protected: env.audio_process_protected,
            components,
            pending: state.journal.map(|j| j.operation),
            last_operation: self
                .state
                .last_operation()
                .map_err(|e| Failure(Exit::Store, e))?
                .and_then(|json| Output::from_json(&json).ok()),
            dll,
            endpoints,
        };
        Ok(if as_json {
            json(&status)
        } else {
            Texts::system().status(&status)
        })
    }

    pub(super) fn plan(&self, endpoint: EndpointId, as_json: bool) -> Result<String, Failure> {
        let (env, dll) = self.preview()?;
        let assessment = self.deployer.assess(endpoint, &env).map_err(store)?;
        let name = Endpoints::new()
            .and_then(|e| e.info(endpoint))
            .ok()
            .flatten()
            .map(|i| i.friendly_name);
        let plan = PlanView {
            endpoint,
            name,
            environment: env,
            dll,
            assessment,
        };
        Ok(if as_json {
            json(&plan)
        } else {
            Texts::system().plan(&plan)
        })
    }
}
