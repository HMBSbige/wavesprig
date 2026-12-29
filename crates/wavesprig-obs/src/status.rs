use wavesprig_session::{CaptureState, SessionStatus};

pub(crate) enum Status {
    Idle,
    Starting,
    Running(Box<SessionStatus>),
    Stopped(Box<SessionStatus>),
    Failed(String),
}

impl Status {
    pub(crate) fn settled(&self) -> bool {
        match self {
            Self::Idle | Self::Failed(_) | Self::Stopped(_) => true,
            Self::Starting => false,
            Self::Running(s) => !s.pending,
        }
    }

    pub(crate) fn session(&self) -> Option<&SessionStatus> {
        match self {
            Self::Running(status) | Self::Stopped(status) => Some(status),
            _ => None,
        }
    }

    pub(crate) fn retryable(&self) -> bool {
        matches!(self, Self::Failed(_) | Self::Stopped(_))
    }
}

impl From<SessionStatus> for Status {
    fn from(status: SessionStatus) -> Self {
        if matches!(status.capture.state, CaptureState::Stopped(_)) {
            Self::Stopped(Box::new(status))
        } else {
            Self::Running(Box::new(status))
        }
    }
}
