//! 插件页动作的模块装配；调用方仍通过 `plugin_page::*` 使用。

mod navigation;
mod playback;

pub(crate) use navigation::*;
pub(crate) use playback::*;
