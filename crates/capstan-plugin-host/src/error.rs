//! 宿主侧错误的统一出口。安装错误保留 `PkgError`，运行期错误则带插件 ID 与操作名。

use std::path::PathBuf;

use capstan_pkg::PkgError;
use capstan_plugin_api::{Permission, PluginError};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum HostError {
    #[error("插件清单或运行期契约错误：{0}")]
    Plugin(#[from] PluginError),
    #[error("安装包处理失败：{0}")]
    Package(#[from] PkgError),
    #[error("读写 {path} 失败：{source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("插件 {plugin} 未获得权限 {permission}")]
    PermissionDenied {
        plugin: String,
        permission: Permission,
    },
    #[error("插件 {0} 未安装或已被禁用")]
    NotFound(String),
    #[error("插件 {plugin} 加载失败：{reason}")]
    LoadFailed { plugin: String, reason: String },
    #[error("插件 {plugin} 不允许访问 {url}")]
    NetworkDenied { plugin: String, url: String },
    #[error("HTTP 请求失败：{0}")]
    Network(String),
    #[error("请求体或响应体超过上限：{0}")]
    BodyTooLarge(String),
    #[error("插件配置不合法：{0}")]
    Config(String),
    #[error("插件 {plugin} 连续异常，熔断中")]
    CircuitOpen { plugin: String },
    #[error("插件调用超时：{plugin} / {operation}")]
    Timeout { plugin: String, operation: String },
    #[error("安全模式已启用（{0}），第三方插件暂不可启用")]
    SafeModeActive(String),
    #[error("插件运行时错误：{0}")]
    Runtime(String),
}

impl HostError {
    pub(crate) fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }
}
