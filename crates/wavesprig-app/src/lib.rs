//! 界面只读控制器快照，通过命令请求操作。

mod app;
pub mod icon;
mod locale;
pub mod view;

pub use app::App;
pub use locale::{Language, Locale};
