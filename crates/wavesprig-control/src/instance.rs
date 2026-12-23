//! 单实例：同一登录会话只运行一个管理界面。

use std::process::Command;
use std::time::Duration;

use wavesprig_deploy::ports::PortError;
use wavesprig_win::{NamedMutex, activate_window, io_error};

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

    /// 更新后启动新版。先释放互斥量，否则新进程会因已有实例而退出。调用前须释放 [`crate::Controller`]。
    pub fn relaunch(self) -> Result<(), PortError> {
        drop(self);
        // 本进程的映像已改名，但这里仍返回启动时的路径，即新版的位置。
        let exe = std::env::current_exe().map_err(|e| io_error("locate the executable", &e))?;
        Command::new(&exe)
            .spawn()
            .map(drop)
            .map_err(|e| io_error(format_args!("start {}", exe.display()), &e))
    }
}
