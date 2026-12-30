#![forbid(unsafe_code)]

//! 界面只读控制器快照，通过命令请求操作。

mod app;
mod locale;
mod view;

pub use app::window;
pub use view::theme::theme_tokens;
