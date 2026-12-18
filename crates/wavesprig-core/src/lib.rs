#![forbid(unsafe_code)]

//! WaveSprig 各层共用的值类型。

pub mod apo;
mod app;
mod channel;
mod endpoint;
mod format;
mod qpc;
mod stream;

pub use app::{App, AppName, AppNameError};
pub use channel::{ChannelMask, OutputLayout};
pub use endpoint::{EndpointId, EndpointState, ParseEndpointIdError};
pub use format::{FormatError, StreamFormat};
pub use qpc::{Qpc, QpcFrequency};
pub use stream::{ParseStreamKeyError, ProcessIdentity, StreamKey};

pub const MAX_CHANNELS: usize = 16;
