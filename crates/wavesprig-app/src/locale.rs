use rust_embed::RustEmbed;
use wavesprig_control::{
    Action, App, CaptureMode, CaptureView, ComponentStatus, ConfirmFailure, Deployment, Effect,
    EffectRole, Endpoint, EndpointState, Exit, FailureCode, Health, LinkState, MonitorError,
    ObsError, ObsResult, ObsSource, PortError, PortErrorKind, PreviewSupport, RecordingError,
    StreamFormat, TaskOutcome, TaskStep, UpdateError,
};
use wavesprig_i18n::FluentLanguageLoader;
pub use wavesprig_i18n::Language;
use wavesprig_messages::Messages;

#[derive(RustEmbed)]
#[folder = "i18n"]
struct Localizations;

macro_rules! t {
    ($locale:expr, $($rest:tt)+) => {
        i18n_embed_fl::fl!($locale.loader, $($rest)+)
    };
}
pub(crate) use t;

pub struct Locale {
    choice: Option<Language>,
    system: Language,
    pub(crate) loader: FluentLanguageLoader,
    pub(crate) messages: Messages,
}

impl Locale {
    pub fn new(choice: Option<Language>, system: Language) -> Self {
        let language = choice.unwrap_or(system);
        Self {
            choice,
            system,
            loader: wavesprig_i18n::loader(&Localizations, env!("CARGO_PKG_NAME"), language),
            messages: Messages::new(language),
        }
    }

    /// 用户选择的语言；`None` 表示跟随系统。
    pub fn choice(&self) -> Option<Language> {
        self.choice
    }

    pub(crate) fn set_choice(&mut self, choice: Option<Language>) {
        *self = Self::new(choice, self.system);
    }

    // 设备卸载期间仍可能列出端点，但两个名称都为空。
    pub fn endpoint_name(&self, endpoint: &Endpoint) -> String {
        match (
            endpoint.state,
            endpoint.name.as_str(),
            endpoint.device.as_str(),
        ) {
            (None, ..) => t!(self, "unlisted-endpoint"),
            (Some(_), "", "") => t!(self, "unnamed-endpoint"),
            (Some(_), "", device) => device.to_owned(),
            (Some(_), name, _) => name.to_owned(),
        }
    }

    pub(crate) fn effect_name(&self, effect: &Effect) -> String {
        match &effect.role {
            EffectRole::Foreign => effect.display_name().to_owned(),
            EffectRole::Tap => "WaveSprig".into(),
            EffectRole::Host { hosted } => t!(self, "effect-hosting", name = hosted.display_name()),
        }
    }

    pub(crate) fn stream_format(&self, format: StreamFormat) -> String {
        t!(
            self,
            "stream-format",
            rate = (f64::from(format.sample_rate()) / 1000.0).to_string(),
            channels = format.channels()
        )
    }

    pub(crate) fn action(&self, action: Action) -> String {
        match action {
            Action::Enable => t!(self, "action-enable"),
            Action::Repair => t!(self, "action-repair"),
            Action::Disable => t!(self, "action-disable"),
            Action::Recover => t!(self, "action-recover"),
            Action::RestartAudio => t!(self, "action-restart-audio"),
            Action::Uninstall => t!(self, "action-uninstall"),
            Action::FinishUninstall => t!(self, "action-finish-uninstall"),
            Action::UpdateComponent => t!(self, "action-update-component"),
            Action::ProtectAudio => t!(self, "action-protect-audio"),
            Action::UnprotectAudio => t!(self, "action-unprotect-audio"),
        }
    }

    pub(crate) fn confirmation(&self, action: Action) -> (String, String, String) {
        match action {
            Action::RestartAudio => (
                t!(self, "confirm-restart-audio"),
                t!(self, "impact-restart-audio"),
                t!(self, "confirm-button-restart-audio"),
            ),
            Action::Uninstall => (
                t!(self, "confirm-uninstall"),
                t!(self, "impact-uninstall"),
                t!(self, "confirm-button-uninstall"),
            ),
            Action::FinishUninstall => (
                t!(self, "confirm-finish-uninstall"),
                t!(self, "impact-finish-uninstall"),
                t!(self, "confirm-button-finish-uninstall"),
            ),
            Action::UnprotectAudio => (
                t!(self, "confirm-unprotect-audio"),
                t!(self, "impact-unprotect-audio"),
                t!(self, "confirm-button-unprotect-audio"),
            ),
            other => {
                let label = self.action(other);
                (label.clone(), String::new(), label)
            }
        }
    }

    pub(crate) fn deployment(&self, deployment: &Deployment) -> String {
        match deployment {
            Deployment::Ready => t!(self, "deployment-ready"),
            Deployment::Unsupported { .. } => t!(self, "deployment-unsupported"),
            Deployment::Enabled | Deployment::Modified { .. } => t!(self, "deployment-enabled"),
            Deployment::Overridden => t!(self, "deployment-overridden"),
            Deployment::Unrecorded => t!(self, "deployment-unrecorded"),
            Deployment::Unknown { .. } => t!(self, "deployment-unknown"),
        }
    }

    pub(crate) fn assessment(&self, deployment: &Deployment) -> String {
        match deployment {
            Deployment::Ready => t!(self, "assessment-ready"),
            Deployment::Unsupported { .. } => t!(self, "assessment-unsupported"),
            Deployment::Enabled => t!(self, "assessment-enabled"),
            Deployment::Overridden => t!(self, "assessment-overridden"),
            Deployment::Modified { changes } => {
                t!(self, "assessment-modified", changes = changes.to_owned())
            }
            Deployment::Unrecorded => t!(self, "assessment-unrecorded"),
            Deployment::Unknown { error } => t!(
                self,
                "assessment-unknown",
                error = self.messages.port_error(error)
            ),
        }
    }

    pub(crate) fn health_title(&self, health: &Health) -> String {
        match health {
            Health::Unavailable { .. } => t!(self, "health-unavailable"),
            Health::Pending => t!(self, "health-pending"),
            Health::Overridden => t!(self, "health-overridden"),
            Health::EffectsDisabled => t!(self, "health-effects-disabled"),
            Health::NotEnabled { .. } => t!(self, "health-not-enabled"),
            Health::Unrecorded => t!(self, "health-unrecorded"),
            Health::ProtectionRestored => t!(self, "health-protection-restored"),
            Health::Waiting => t!(self, "health-waiting"),
            Health::Receiving { .. } => t!(self, "health-receiving"),
            Health::Bypassed { .. } => t!(self, "health-bypassed"),
            Health::ApoFailure { .. } => t!(self, "health-apo-failure"),
            Health::Unknown { .. } => t!(self, "health-unknown"),
        }
    }

    pub(crate) fn health_reason(&self, health: &Health) -> String {
        match health {
            Health::Unavailable { state, .. } => match state {
                Some(EndpointState::Unplugged) => t!(self, "reason-unplugged"),
                Some(EndpointState::Disabled) => t!(self, "reason-disabled"),
                Some(EndpointState::NotPresent | EndpointState::Active) => {
                    t!(self, "reason-not-present")
                }
                None => t!(self, "reason-unlisted"),
            },
            Health::Pending => t!(self, "reason-pending"),
            Health::Overridden => t!(self, "reason-overridden"),
            Health::EffectsDisabled => t!(self, "reason-effects-disabled"),
            Health::NotEnabled { deployment } => match deployment {
                Deployment::Unsupported { reasons } => t!(
                    self,
                    "reason-unsupported",
                    reasons = self.messages.reasons(reasons)
                ),
                _ => t!(self, "reason-ready"),
            },
            Health::Unrecorded => t!(self, "reason-unrecorded"),
            Health::ProtectionRestored => t!(self, "reason-protection-restored"),
            Health::Waiting => t!(self, "reason-waiting"),
            Health::Receiving { streams } => {
                t!(self, "reason-receiving", streams = streams.to_owned())
            }
            Health::Bypassed { hub_present: true } => t!(self, "reason-bypassed"),
            Health::Bypassed { hub_present: false } => t!(self, "reason-not-loaded"),
            Health::ApoFailure { code, hresult } => t!(
                self,
                "reason-sentence",
                text = self.messages.apo_failure(*code, *hresult)
            ),
            Health::Unknown { error } => t!(
                self,
                "reason-sentence",
                text = self.messages.port_error(error)
            ),
        }
    }

    pub(crate) fn health_advice(&self, health: &Health) -> String {
        match health {
            Health::Unavailable { deployed: true, .. } => t!(self, "advice-unavailable-deployed"),
            Health::Unavailable { .. } => t!(self, "advice-unavailable"),
            Health::Pending => t!(
                self,
                "advice-pending",
                action = self.action(Action::Recover)
            ),
            Health::Overridden => t!(
                self,
                "advice-overridden",
                action = t!(self, "button-reenable")
            ),
            Health::EffectsDisabled => t!(self, "advice-effects-disabled"),
            Health::NotEnabled {
                deployment: Deployment::Unsupported { .. },
            } => t!(self, "advice-unsupported"),
            Health::NotEnabled { .. } => t!(self, "advice-not-enabled"),
            Health::Unrecorded => t!(self, "advice-unrecorded"),
            Health::ProtectionRestored => t!(self, "advice-protection-restored"),
            Health::Waiting => t!(
                self,
                "advice-waiting",
                receiving = t!(self, "health-receiving")
            ),
            Health::Receiving { .. } => t!(
                self,
                "advice-receiving",
                monitor = t!(self, "tab-monitor"),
                recording = t!(self, "tab-recording")
            ),
            Health::Bypassed { hub_present: false } => t!(self, "advice-not-loaded"),
            Health::Bypassed { hub_present: true } => t!(self, "advice-bypassed"),
            Health::ApoFailure {
                code: FailureCode::UnsupportedFormat,
                ..
            } => t!(self, "advice-unsupported-format"),
            Health::ApoFailure { .. } => t!(self, "advice-apo-failure"),
            Health::Unknown { .. } => t!(self, "advice-unknown"),
        }
    }

    pub(crate) fn step(&self, step: TaskStep) -> String {
        match step {
            TaskStep::Preparing => t!(self, "step-preparing"),
            TaskStep::WaitingForApproval => t!(self, "step-waiting-for-approval"),
            TaskStep::RestartingAudio => t!(self, "step-restarting-audio"),
            TaskStep::FinishingUninstall => t!(self, "step-finishing-uninstall"),
        }
    }

    pub(crate) fn outcome(&self, outcome: &TaskOutcome) -> (String, Vec<String>) {
        let port = |error: &PortError| self.messages.port_error(error);
        match outcome {
            TaskOutcome::Report(output) => {
                let explanation = self.messages.output(output);
                (explanation.summary, explanation.notes)
            }
            TaskOutcome::Exited { exit, read_error } => {
                let summary = match exit {
                    Exit::Success => t!(self, "outcome-exited-success"),
                    exit => t!(self, "outcome-exited", exit = self.messages.exit(*exit)),
                };
                let notes = read_error
                    .iter()
                    .map(|e| t!(self, "outcome-read-error", error = port(e)))
                    .collect();
                (summary, notes)
            }
            TaskOutcome::Crashed { code } => (
                t!(self, "outcome-crashed", code = format!("0x{code:08X}")),
                Vec::new(),
            ),
            TaskOutcome::LaunchFailed { error } => (
                t!(self, "outcome-launch-failed", error = port(error)),
                Vec::new(),
            ),
            TaskOutcome::NoUserSid { error } => (
                t!(self, "outcome-no-user-sid", error = port(error)),
                Vec::new(),
            ),
            TaskOutcome::NoEndpoint => (t!(self, "outcome-no-endpoint"), Vec::new()),
        }
    }

    pub(crate) fn component(&self, status: ComponentStatus) -> String {
        match status {
            ComponentStatus::Unregistered => t!(self, "component-unregistered"),
            ComponentStatus::Current => t!(self, "component-current"),
            ComponentStatus::Outdated => t!(self, "component-outdated"),
            ComponentStatus::Missing => t!(self, "component-missing"),
            ComponentStatus::Unknown => t!(self, "component-unknown"),
        }
    }

    pub(crate) fn obs_source(&self, source: ObsSource) -> String {
        match source {
            ObsSource::Installer => t!(self, "obs-source-installer"),
            ObsSource::Steam => t!(self, "obs-source-steam"),
        }
    }

    pub(crate) fn obs_result(&self, result: &ObsResult) -> String {
        let path = |p: &std::path::Path| p.display().to_string();
        match result {
            ObsResult::Installed { path: p } => t!(self, "obs-installed", path = path(p)),
            ObsResult::Updated { path: p } => t!(self, "obs-updated", path = path(p)),
            ObsResult::AlreadyCurrent => t!(self, "obs-already-current"),
            ObsResult::Removed => t!(self, "obs-removed"),
            ObsResult::NotInstalled => t!(self, "obs-not-installed"),
            ObsResult::Failed(ObsError::InUse { path: p }) => {
                t!(self, "obs-in-use", path = path(p))
            }
            ObsResult::Failed(ObsError::Write { path: p, error })
                if error.kind == PortErrorKind::AccessDenied =>
            {
                t!(
                    self,
                    "obs-access-denied",
                    path = path(p),
                    error = self.messages.port_error(error)
                )
            }
            ObsResult::Failed(ObsError::Write { path: p, error }) => t!(
                self,
                "obs-write-failed",
                path = path(p),
                error = self.messages.port_error(error)
            ),
        }
    }

    pub(crate) fn update_error(&self, error: &UpdateError) -> String {
        match error {
            UpdateError::NotWritable { dir } => {
                t!(self, "update-not-writable", dir = dir.display().to_string())
            }
            UpdateError::Download(_) => t!(self, "update-download-failed"),
            UpdateError::Failed(error) => t!(
                self,
                "update-failed",
                error = self.messages.port_error(error)
            ),
            UpdateError::NotRestored { backup, error } => t!(
                self,
                "update-not-restored",
                backup = backup.display().to_string(),
                error = self.messages.port_error(error)
            ),
        }
    }

    pub(crate) fn recording_error(&self, error: &RecordingError) -> String {
        match error {
            RecordingError::NoMonitor => t!(self, "recording-no-monitor"),
            RecordingError::DiskFull { path } => t!(
                self,
                "recording-disk-full",
                path = path.display().to_string()
            ),
            RecordingError::Failed(error) => self.messages.port_error(error),
        }
    }

    pub(crate) fn monitor_error(&self, error: &MonitorError) -> String {
        match error {
            MonitorError::Start(error) => t!(
                self,
                "monitor-start-failed",
                error = self.messages.port_error(error)
            ),
            MonitorError::Session(error) => t!(
                self,
                "monitor-failed",
                error = self.messages.session_error(error)
            ),
        }
    }

    pub(crate) fn link(&self, link: &LinkState) -> (String, bool) {
        match link {
            LinkState::Stopped => (t!(self, "link-stopped"), false),
            LinkState::Starting => (t!(self, "link-starting"), false),
            LinkState::WaitingForHub { reason } => (
                t!(
                    self,
                    "link-waiting",
                    reason = self.messages.source_error(reason)
                ),
                false,
            ),
            LinkState::Idle => (t!(self, "link-idle"), true),
            LinkState::OutOfScope => (t!(self, "link-out-of-scope"), true),
            LinkState::Receiving => (t!(self, "link-receiving"), true),
            LinkState::Failed { reason } => (
                t!(
                    self,
                    "link-failed",
                    reason = self.messages.source_error(reason)
                ),
                false,
            ),
        }
    }

    pub(crate) fn capture_mode(&self, mode: CaptureMode) -> String {
        match mode {
            CaptureMode::All => t!(self, "mode-all"),
            CaptureMode::Include => t!(self, "mode-include"),
            CaptureMode::Exclude => t!(self, "mode-exclude"),
            CaptureMode::PerStream => t!(self, "mode-per-stream"),
        }
    }

    pub(crate) fn apps<'a>(&self, apps: impl ExactSizeIterator<Item = &'a App>) -> String {
        const SHOWN: usize = 3;
        let more = apps.len().saturating_sub(SHOWN);
        let names = apps
            .take(SHOWN)
            .map(|a| self.messages.app_name(a))
            .collect::<Vec<_>>()
            .join(&t!(self, "app-separator"));
        if more == 0 {
            names
        } else {
            t!(self, "capture-summary-more", apps = names, count = more)
        }
    }

    pub(crate) fn capture_summary(&self, capture: &CaptureView) -> String {
        let rule = &capture.rule;
        let mode = self.capture_mode(rule.mode);
        let scope = match rule.mode {
            CaptureMode::All => mode,
            CaptureMode::PerStream => t!(
                self,
                "capture-summary-streams",
                count = capture.streams.len()
            ),
            CaptureMode::Include | CaptureMode::Exclude if rule.apps.is_empty() => {
                t!(self, "capture-summary-empty", mode = mode)
            }
            CaptureMode::Include | CaptureMode::Exclude => {
                t!(
                    self,
                    "capture-summary-apps",
                    mode = mode,
                    apps = self.apps(rule.apps.iter())
                )
            }
        };
        let scope = if rule.accept_guesses
            && matches!(rule.mode, CaptureMode::Include | CaptureMode::Exclude)
        {
            t!(self, "capture-summary-guesses", scope = scope)
        } else {
            scope
        };
        t!(self, "capture-summary", scope = scope)
    }

    pub(crate) fn preview_unavailable(&self, support: &PreviewSupport) -> Option<String> {
        match support {
            PreviewSupport::Supported => None,
            PreviewSupport::Unchecked => Some(t!(self, "preview-unchecked")),
            PreviewSupport::Unsupported => Some(t!(self, "preview-unsupported")),
            PreviewSupport::Failed(error) => Some(t!(
                self,
                "preview-check-failed",
                error = self.messages.port_error(error)
            )),
        }
    }

    pub(crate) fn confirm_failure(&self, failure: &ConfirmFailure) -> String {
        match failure {
            ConfirmFailure::Ended => t!(self, "confirm-ended"),
            ConfirmFailure::NotSaved(error) => {
                t!(self, "confirm-not-saved", error = error.as_str())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translations_match_english() {
        wavesprig_i18n::testing::assert_consistent(&Localizations, env!("CARGO_PKG_NAME"));
    }
}
