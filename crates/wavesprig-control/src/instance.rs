//! 单实例：同一登录会话只运行一个管理界面。

use std::time::Duration;

use wavesprig_win::{NamedMutex, activate_window};

pub const WINDOW_TITLE: &str = "WaveSprig";
const MUTEX: &str = r"Local\WaveSprig.App";

/// 持有期间其他实例会退出。须在获取它的线程上释放。
pub struct Instance {
    _mutex: Option<NamedMutex>,
}

impl Instance {
    pub fn acquire() -> Option<Self> {
        match NamedMutex::acquire(MUTEX, Duration::ZERO) {
            Ok(Some(mutex)) => Some(Self {
                _mutex: Some(mutex),
            }),
            Ok(None) => {
                activate_window(WINDOW_TITLE);
                None
            }
            Err(_) => Some(Self { _mutex: None }),
        }
    }
}
