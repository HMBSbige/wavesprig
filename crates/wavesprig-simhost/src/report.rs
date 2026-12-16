use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
pub struct Report {
    pub host_pid: u32,
    pub hosted: bool,
    pub streams: Vec<StreamReport>,
    pub can_unload: bool,
}

impl Report {
    pub fn passed(&self) -> bool {
        self.can_unload
            && self
                .streams
                .iter()
                .all(|s| s.error.is_none() && s.frames > 0)
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct StreamReport {
    pub frames: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}
