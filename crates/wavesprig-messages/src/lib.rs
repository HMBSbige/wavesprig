#![forbid(unsafe_code)]

//! 应用、安装程序和 OBS 共用的领域文案。

use std::borrow::Borrow;

use i18n_embed_fl::fl;
use rust_embed::RustEmbed;
use wavesprig_core::{App, EndpointState, OutputLayout};
use wavesprig_deploy::helper::{Action, Exit, Note, Output};
use wavesprig_deploy::ports::{PortError, PortErrorKind, ServiceReport, ServiceState, ServiceStep};
use wavesprig_deploy::{
    DeployError, Merge, Operation, Outcome, ProtectionBlock, Reason, RetainReason, Rollback,
    SignatureStatus, Status, format_clsid,
};
use wavesprig_i18n::{FluentLanguageLoader, Language};
use wavesprig_session::{
    AttributionStatus, ConfirmError, ConfirmedBy, FailureCode, IdentifyError, Phase, SessionError,
    SourceError, StopReason,
};

#[derive(RustEmbed)]
#[folder = "i18n"]
struct Localizations;

pub struct Messages {
    loader: FluentLanguageLoader,
}

pub struct Explanation {
    pub summary: String,
    pub notes: Vec<String>,
}

fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

impl Messages {
    pub fn new(language: Language) -> Self {
        Self {
            loader: wavesprig_i18n::loader(&Localizations, env!("CARGO_PKG_NAME"), language),
        }
    }

    pub fn list<T: Borrow<str>>(&self, items: impl IntoIterator<Item = T>) -> String {
        items
            .into_iter()
            .collect::<Vec<_>>()
            .join(&fl!(self.loader, "list-separator"))
    }

    fn with_rollback(&self, mut message: String, rollback: Option<&Rollback>) -> String {
        if let Some(rollback) = rollback {
            message.push_str(&fl!(self.loader, "sentence-separator"));
            message.push_str(&self.rollback(rollback));
        }
        message
    }

    pub fn port_error(&self, error: &PortError) -> String {
        match error.code {
            Some(code) => fl!(
                self.loader,
                "error-with-code",
                detail = error.message.as_str(),
                code = format!("0x{code:08X}")
            ),
            None => error.message.clone(),
        }
    }

    pub fn reason(&self, reason: &Reason) -> String {
        match reason {
            Reason::NoEffectStore => fl!(self.loader, "reason-no-effect-store"),
            Reason::SystemEffectsDisabled => fl!(self.loader, "reason-effects-disabled"),
            Reason::UnrecognizedValue { key, kind } => fl!(
                self.loader,
                "reason-unrecognized-value",
                key = key.to_string(),
                kind = (*kind)
            ),
            Reason::SignatureInvalid => fl!(self.loader, "reason-signature-invalid"),
            Reason::SignatureRejected { .. } => fl!(self.loader, "reason-signature-rejected"),
            Reason::HostedEffectMissing { clsid } => fl!(
                self.loader,
                "reason-hosted-effect-missing",
                clsid = format_clsid(*clsid)
            ),
        }
    }

    /// 连接多条原因；英文各成一句，末句的句号由所在的句子给出。
    pub fn reasons(&self, reasons: &[Reason]) -> String {
        self.join_reasons(reasons.iter().map(|r| self.reason(r)))
    }

    fn join_reasons(&self, reasons: impl IntoIterator<Item = String>) -> String {
        reasons
            .into_iter()
            .collect::<Vec<_>>()
            .join(&fl!(self.loader, "reason-separator"))
    }

    pub fn protection_block(&self, block: &ProtectionBlock) -> String {
        match block {
            ProtectionBlock::Deployed { endpoints } => {
                fl!(self.loader, "protection-deployed", count = endpoints.len())
            }
            ProtectionBlock::Pending => fl!(self.loader, "protection-pending"),
            ProtectionBlock::NotRestarted => fl!(self.loader, "protection-not-restarted"),
            ProtectionBlock::RestartUnknown { error } => fl!(
                self.loader,
                "protection-restart-unknown",
                error = self.port_error(error)
            ),
        }
    }

    pub fn signature(&self, signature: SignatureStatus) -> String {
        match signature {
            SignatureStatus::Unsigned => fl!(self.loader, "signature-unsigned"),
            SignatureStatus::Invalid => fl!(self.loader, "signature-invalid"),
            SignatureStatus::ThirdParty => fl!(self.loader, "signature-third-party"),
            SignatureStatus::Microsoft => fl!(self.loader, "signature-microsoft"),
        }
    }

    pub fn operation(&self, operation: Operation) -> String {
        match operation {
            Operation::Enable => fl!(self.loader, "operation-enable"),
            Operation::Disable => fl!(self.loader, "operation-disable"),
            Operation::Uninstall => fl!(self.loader, "operation-uninstall"),
            Operation::Update => fl!(self.loader, "operation-update"),
        }
    }

    fn service_state(&self, state: ServiceState) -> String {
        match state {
            ServiceState::Running => fl!(self.loader, "service-running"),
            ServiceState::Stopped => fl!(self.loader, "service-stopped"),
            ServiceState::Pending => fl!(self.loader, "service-pending"),
            ServiceState::Unknown => fl!(self.loader, "service-unknown"),
        }
    }

    fn deploy_error(&self, error: &DeployError) -> String {
        match error {
            DeployError::Refused { reasons } => {
                fl!(
                    self.loader,
                    "deploy-refused",
                    reasons = self.reasons(reasons)
                )
            }
            DeployError::ProtectionRefused { reasons } => fl!(
                self.loader,
                "protection-refused",
                reasons = self.join_reasons(reasons.iter().map(|b| self.protection_block(b)))
            ),
            DeployError::Conflict { rollback, .. } => {
                self.with_rollback(fl!(self.loader, "deploy-conflict"), Some(rollback))
            }
            DeployError::Store { error, rollback } => self.with_rollback(
                fl!(self.loader, "deploy-store", error = self.port_error(error)),
                rollback.as_ref(),
            ),
            DeployError::State { message } => {
                fl!(self.loader, "deploy-state", error = message.as_str())
            }
            DeployError::RecoveryIncomplete { error, .. } => fl!(
                self.loader,
                "deploy-recovery-incomplete",
                error = self.port_error(error)
            ),
        }
    }

    fn rollback(&self, rollback: &Rollback) -> String {
        match &rollback.error {
            Some(error) => fl!(
                self.loader,
                "rollback-incomplete",
                error = self.port_error(error)
            ),
            None if rollback.conflicts.is_empty() => fl!(self.loader, "rollback-complete"),
            None => fl!(
                self.loader,
                "rollback-kept",
                count = rollback.conflicts.len()
            ),
        }
    }

    fn retain_reason(&self, reason: &RetainReason) -> String {
        match reason {
            RetainReason::Loaded => fl!(self.loader, "retain-loaded"),
            RetainReason::LoadUnknown { error } => {
                fl!(
                    self.loader,
                    "retain-load-unknown",
                    error = self.port_error(error)
                )
            }
            RetainReason::NotRestarted => fl!(self.loader, "retain-not-restarted"),
            RetainReason::RestartUnknown { error } => fl!(
                self.loader,
                "retain-restart-unknown",
                error = self.port_error(error)
            ),
        }
    }

    pub fn exit(&self, exit: Exit) -> String {
        match exit {
            Exit::Success => fl!(self.loader, "exit-success"),
            Exit::Failed => fl!(self.loader, "exit-failed"),
            Exit::Usage => fl!(self.loader, "exit-usage"),
            Exit::NotElevated => fl!(self.loader, "exit-not-elevated"),
            Exit::Refused => fl!(self.loader, "exit-refused"),
            Exit::Conflict => fl!(self.loader, "exit-conflict"),
            Exit::Store => fl!(self.loader, "exit-store"),
            Exit::Busy => fl!(self.loader, "exit-busy"),
            Exit::InvalidArgument => fl!(self.loader, "exit-invalid-argument"),
            Exit::InvalidDll => fl!(self.loader, "exit-invalid-dll"),
            Exit::ServiceFailed => fl!(self.loader, "exit-service-failed"),
            Exit::RestartRequired => fl!(self.loader, "exit-restart-required"),
        }
    }

    pub fn output(&self, output: &Output) -> Explanation {
        let mut notes = Vec::new();
        if let Some(recovered) = output.report.as_ref().and_then(|r| r.recovered.as_ref()) {
            notes.push(fl!(
                self.loader,
                "note-recovered",
                kept = recovered.conflicts.len(),
                operation = self.operation(recovered.operation)
            ));
        }
        if let Some(install) = &output.install {
            notes.push(fl!(
                self.loader,
                "note-install",
                reused = yes_no(install.reused),
                path = install.path.as_str(),
                signature = self.signature(install.signature)
            ));
        }
        if let Some(service) = &output.service
            && !service.final_states.is_empty()
        {
            let states = self.list(service.final_states.iter().map(|(name, state)| {
                fl!(
                    self.loader,
                    "note-service-state",
                    service = name.as_str(),
                    state = self.service_state(*state)
                )
            }));
            notes.push(fl!(self.loader, "note-services", states = states));
        }
        notes.extend(output.notes.iter().map(|note| self.note(note)));
        Explanation {
            summary: self.summary(output),
            notes,
        }
    }

    fn summary(&self, output: &Output) -> String {
        let error = || {
            output
                .error
                .as_ref()
                .map_or_else(|| self.exit(output.exit), |e| self.port_error(e))
        };
        match output.exit {
            Exit::Success | Exit::RestartRequired => self.success(output),
            Exit::NotElevated => fl!(self.loader, "output-not-elevated"),
            Exit::Busy => fl!(self.loader, "output-busy"),
            Exit::InvalidDll => fl!(self.loader, "output-invalid-dll", error = error()),
            Exit::ServiceFailed => {
                let error = output
                    .service
                    .as_ref()
                    .filter(|s| !s.failures.is_empty())
                    .map_or_else(error, |s| self.service_failures(s));
                fl!(self.loader, "output-service-failed", error = error)
            }
            Exit::Usage => fl!(self.loader, "output-usage", error = error()),
            Exit::Refused | Exit::Conflict | Exit::Store => {
                match output.report.as_ref().map(|r| &r.result) {
                    Some(Status::Failed { error }) => self.deploy_error(error),
                    _ => fl!(self.loader, "output-failed", error = error()),
                }
            }
            Exit::Failed if output.command == Action::Uninstall && output.report.is_some() => {
                fl!(self.loader, "output-uninstall-leftover")
            }
            Exit::InvalidArgument | Exit::Failed => {
                fl!(self.loader, "output-failed", error = error())
            }
        }
    }

    fn success(&self, output: &Output) -> String {
        if output.command == Action::RestartAudio {
            return fl!(self.loader, "output-audio-restarted");
        }
        let outcome = output.report.as_ref().and_then(|r| match &r.result {
            Status::Succeeded { outcome, changed } => Some((outcome, *changed)),
            Status::Failed { .. } => None,
        });
        match outcome {
            Some((Outcome::Enabled, false)) => fl!(self.loader, "output-already-enabled"),
            Some((Outcome::Enabled, true)) => fl!(self.loader, "output-enabled"),
            Some((Outcome::Disabled { .. }, false)) => {
                fl!(self.loader, "output-nothing-to-disable")
            }
            Some((Outcome::Disabled { merge }, true)) => {
                let merge = match merge {
                    Merge::RestoreOriginal => "restored",
                    Merge::RevertEntries => "reverted",
                };
                fl!(self.loader, "output-disabled", merge = merge)
            }
            Some((Outcome::Recovered, _)) => {
                if output
                    .report
                    .as_ref()
                    .is_some_and(|r| r.recovered.is_some())
                {
                    fl!(self.loader, "output-recovered")
                } else {
                    fl!(self.loader, "output-nothing-to-recover")
                }
            }
            Some((
                Outcome::Uninstalled {
                    retained: Some(retained),
                    ..
                },
                _,
            )) => {
                let reasons = self.list(retained.reasons.iter().map(|r| self.retain_reason(r)));
                fl!(self.loader, "output-uninstall-retained", reasons = reasons)
            }
            Some((Outcome::Updated { registered: false }, _)) => {
                fl!(self.loader, "output-update-unregistered")
            }
            Some((Outcome::Updated { registered: true }, false)) => {
                fl!(self.loader, "output-update-current")
            }
            Some((Outcome::Updated { registered: true }, true)) => {
                fl!(self.loader, "output-updated")
            }
            Some((Outcome::AudioProtection { protected }, true)) => {
                fl!(
                    self.loader,
                    "output-protection",
                    protected = yes_no(*protected)
                )
            }
            Some((Outcome::AudioProtection { protected }, false)) => fl!(
                self.loader,
                "output-protection-unchanged",
                protected = yes_no(*protected)
            ),
            Some((Outcome::Uninstalled { endpoints, .. }, _)) => {
                fl!(self.loader, "output-uninstalled", count = endpoints.len())
            }
            None => fl!(self.loader, "output-done"),
        }
    }

    fn service_failures(&self, report: &ServiceReport) -> String {
        self.list(report.failures.iter().map(|f| {
            let step = match f.step {
                ServiceStep::Stop => "stop",
                ServiceStep::Start => "start",
                ServiceStep::Restore => "restore",
            };
            fl!(
                self.loader,
                "service-failure",
                step = step,
                service = f.service.as_str(),
                timeout = yes_no(f.error.kind == PortErrorKind::Timeout),
                error = self.port_error(&f.error)
            )
        }))
    }

    fn note(&self, note: &Note) -> String {
        match note {
            Note::StaleVersionKept { path, error } => fl!(
                self.loader,
                "note-stale-version",
                path = path.as_str(),
                error = self.port_error(error)
            ),
            Note::CleanupDeferred => fl!(self.loader, "note-cleanup-deferred"),
            Note::CleanupFailed { error } => {
                fl!(
                    self.loader,
                    "note-cleanup-failed",
                    error = self.port_error(error)
                )
            }
            Note::RestartBaselineUnknown { error } => fl!(
                self.loader,
                "note-restart-baseline-unknown",
                error = self.port_error(error)
            ),
            Note::NotSaved { error } => {
                fl!(
                    self.loader,
                    "note-not-saved",
                    error = self.port_error(error)
                )
            }
        }
    }

    /// APO 写入 Hub 的诊断码；`hresult` 非零时附上。
    pub fn apo_failure(&self, code: FailureCode, hresult: i32) -> String {
        let failure = match code {
            FailureCode::MemoryLock => fl!(self.loader, "failure-memory-lock"),
            FailureCode::SlotsExhausted => fl!(self.loader, "failure-slots-exhausted"),
            FailureCode::UnsupportedFormat => fl!(self.loader, "failure-unsupported-format"),
            FailureCode::BlockTooLarge => fl!(self.loader, "failure-block-too-large"),
            FailureCode::InvalidBuffer => fl!(self.loader, "failure-invalid-buffer"),
            FailureCode::Internal => fl!(self.loader, "failure-internal"),
            FailureCode::HostedEffectUnavailable => {
                fl!(self.loader, "failure-hosted-effect-unavailable")
            }
            FailureCode::MemoryCommit => fl!(self.loader, "failure-memory-commit"),
            FailureCode::Unknown(raw) => fl!(self.loader, "failure-unknown", code = raw),
        };
        match hresult {
            0 => failure,
            hr => fl!(
                self.loader,
                "failure-with-hresult",
                failure = failure,
                hresult = format!("0x{hr:08X}")
            ),
        }
    }

    pub fn endpoint_state(&self, state: EndpointState) -> String {
        match state {
            EndpointState::Active => fl!(self.loader, "endpoint-active"),
            EndpointState::Disabled => fl!(self.loader, "endpoint-disabled"),
            EndpointState::NotPresent => fl!(self.loader, "endpoint-not-present"),
            EndpointState::Unplugged => fl!(self.loader, "endpoint-unplugged"),
        }
    }

    pub fn output_layout(&self, layout: OutputLayout) -> String {
        match layout {
            OutputLayout::Stereo => fl!(self.loader, "layout-stereo"),
            OutputLayout::Surround51 => fl!(self.loader, "layout-surround51"),
            OutputLayout::Surround71 => fl!(self.loader, "layout-surround71"),
        }
    }

    pub fn phase(&self, phase: &Phase) -> String {
        match phase {
            Phase::Starting => fl!(self.loader, "phase-starting"),
            Phase::NoEndpoint => fl!(self.loader, "phase-no-endpoint"),
            Phase::NotEnabled => fl!(self.loader, "phase-not-enabled"),
            Phase::Waiting => fl!(self.loader, "phase-waiting"),
            Phase::OutOfScope => fl!(self.loader, "phase-out-of-scope"),
            Phase::Receiving => fl!(self.loader, "phase-receiving"),
            Phase::Error(error) => {
                fl!(
                    self.loader,
                    "phase-error",
                    error = self.session_error(error)
                )
            }
            Phase::Stopped => fl!(self.loader, "phase-stopped"),
        }
    }

    pub fn session_error(&self, error: &SessionError) -> String {
        match error {
            SessionError::Stopped(reason) => match reason {
                StopReason::Requested => fl!(self.loader, "session-stopped"),
                StopReason::Sink(detail) => {
                    fl!(
                        self.loader,
                        "session-output-failed",
                        detail = detail.as_str()
                    )
                }
                StopReason::SinkPanicked(detail) => {
                    fl!(
                        self.loader,
                        "session-output-panicked",
                        detail = detail.as_str()
                    )
                }
                StopReason::CapturePanicked(detail) => {
                    fl!(
                        self.loader,
                        "session-capture-panicked",
                        detail = detail.as_str()
                    )
                }
                StopReason::ControlPanicked(detail) => {
                    fl!(
                        self.loader,
                        "session-control-panicked",
                        detail = detail.as_str()
                    )
                }
                StopReason::Timer(detail) => {
                    fl!(
                        self.loader,
                        "session-timer-failed",
                        detail = detail.as_str()
                    )
                }
            },
            SessionError::Stalled => fl!(self.loader, "session-stalled"),
            SessionError::Hub(error) => self.source_error(error),
        }
    }

    pub fn attribution_status(&self, status: AttributionStatus<'_>) -> String {
        match status {
            AttributionStatus::Confirmed { .. } => fl!(self.loader, "attribution-confirmed"),
            AttributionStatus::Guessed(_) => fl!(self.loader, "attribution-guessed"),
            AttributionStatus::Unknown => fl!(self.loader, "attribution-unknown"),
        }
    }

    pub fn attribution_basis(&self, status: AttributionStatus<'_>) -> String {
        match status {
            AttributionStatus::Confirmed {
                by: ConfirmedBy::User,
                ..
            } => fl!(self.loader, "attribution-basis-user"),
            AttributionStatus::Confirmed {
                by: ConfirmedBy::Exclusion,
                ..
            } => fl!(self.loader, "attribution-basis-exclusion"),
            AttributionStatus::Confirmed {
                by: ConfirmedBy::Start,
                ..
            } => fl!(self.loader, "attribution-basis-start"),
            AttributionStatus::Guessed(_) => fl!(self.loader, "attribution-basis-levels"),
            AttributionStatus::Unknown => fl!(self.loader, "attribution-basis-none"),
        }
    }

    pub fn app_name(&self, app: &App) -> String {
        match app {
            App::SystemSounds => fl!(self.loader, "app-system-sounds"),
            App::Process(name) => name.to_string(),
        }
    }

    pub fn confirm_error(&self, error: &ConfirmError) -> String {
        match error {
            ConfirmError::NoStream(_) => fl!(self.loader, "confirm-unavailable"),
            ConfirmError::Share(e) => fl!(self.loader, "confirm-not-shared", error = e.as_str()),
        }
    }

    pub fn identify_error(&self, error: &IdentifyError) -> String {
        match error {
            IdentifyError::Sessions(detail) => {
                fl!(
                    self.loader,
                    "identify-sessions-failed",
                    detail = detail.as_str()
                )
            }
            IdentifyError::Confirmations(detail) => {
                fl!(
                    self.loader,
                    "identify-confirmations-failed",
                    detail = detail.as_str()
                )
            }
            IdentifyError::Stopped(detail) => {
                fl!(self.loader, "identify-stopped", detail = detail.as_str())
            }
        }
    }

    pub fn undecided_streams(&self, count: usize) -> String {
        fl!(self.loader, "scope-undecided", count = count)
    }

    pub fn source_error(&self, error: &SourceError) -> String {
        match error {
            SourceError::Missing => fl!(self.loader, "source-missing"),
            SourceError::NotReady => fl!(self.loader, "source-not-ready"),
            SourceError::HostExited => fl!(self.loader, "source-host-exited"),
            SourceError::Failed(detail) => {
                fl!(self.loader, "source-failed", detail = detail.as_str())
            }
        }
    }
}

#[cfg(test)]
mod tests;
