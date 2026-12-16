//! 音频引擎在 SFX 或 LFX 位置加载本 DLL。基础类零延迟直通，代理类先分流再调用原效果，
//! 找不到或无法创建原效果时退回直通。仅分流不超过 16 声道的交错 float32 输入。
//!
//! 引擎会因累计失败关闭端点全部音效。分流失败只写 Hub 诊断，不影响引擎调用的结果。
//! 控制路径另写 TraceLogging（WaveSprig.Apo，{9656817c-25ce-599b-0f2a-ff256fb062fa}），
//! 以便共享段不可用时仍能诊断；实时回调不写 ETW。

mod child;
mod com;
mod effect;
mod etw;
mod fault;
mod format;
mod guard;
mod hub;
mod init;
mod lookup;
mod pin;
mod session;
#[cfg(test)]
mod tests;

pub use com::{DllCanUnloadNow, DllGetClassObject};
