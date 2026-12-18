#![forbid(unsafe_code)]

//! 从 Hub 逐流读取原始采样，或按调用方提供的 QPC 时钟对齐、混音并输出。

mod engine;
mod hub;
mod raw;
mod source;
mod stream;
mod wav;

pub use engine::{
    AudioBlock, Engine, EngineConfig, EngineStatus, MixConfig, SharedGain, StreamStatus,
};
pub use hub::{HubState, RECEIVING_WINDOW, Selection, receiving};
pub use raw::{RawCapture, RawEvent};
pub use source::{
    BlockHeader, FailureCode, HubDiagnostics, HubSource, Read, Source, SourceError, Start,
    StreamInfo, StreamSource,
};
pub use stream::{StreamCounters, StreamState};
pub use wav::{WAV_HEADER_LEN, WavWriter};
pub use wavesprig_dsp::MixGains;

#[cfg(test)]
mod tests;
