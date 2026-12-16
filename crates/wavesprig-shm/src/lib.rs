//! Windows 共享段、内存锁定与宿主进程身份；广播协议由 wavesprig-transport 定义。

mod hub;
mod lock;
mod process;
mod security;
#[cfg(test)]
mod tests;

pub use hub::{HubName, SharedHub, SharedHubView, ShmError, open_reader, open_writer};
pub use lock::{MemoryLock, PAGE_SIZE, PageLock};
pub use process::{is_process_alive, qpc_frequency, qpc_now};
