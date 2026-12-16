use wavesprig_core::{App, Qpc};

/// 同一会话实例的标识固定；重建枚举器后也不能复用。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionId(u64);

impl SessionId {
    pub const fn new(value: u64) -> Self {
        Self(value)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SessionState {
    Inactive,
    Active,
    Expired,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Session {
    pub id: SessionId,
    /// 多进程或查不到进程时为 `None`。同一会话的归属必须固定，否则排除依据失效。
    pub app: Option<App>,
    pub state: SessionState,
}

/// 枚举失败时不得提交残缺的快照，否则可能排除真实来源。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub started: Qpc,
    pub finished: Qpc,
    pub sessions: Vec<Session>,
}

/// 活动通知可能丢失、重复、延误或乱序；初次枚举后首次出现就已活动的会话也补报一次。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionActivated {
    pub id: SessionId,
    /// 收到通知（回调开始时）或读到状态的时刻。
    pub at: Qpc,
}
