//! 模拟音频引擎的 COM 聚合、格式协商与实时回调，驱动真实 APO DLL。

pub mod apo;
pub mod com;
pub mod format;
pub mod hosting;
pub mod library;
pub mod report;
pub mod sfx;
pub mod signal;

pub const CLSID: windows::core::GUID =
    windows::core::GUID::from_u128(wavesprig_core::apo::APO_CLSID.as_u128());
