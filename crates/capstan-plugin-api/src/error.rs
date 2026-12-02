//! 插件契约层的统一错误。宿主把这里的错误原样展示在安装确认卡与插件状态卡上。

use crate::id::IdError;
use crate::permission::Permission;

/// 契约、清单、权限与调用期的错误。
#[derive(Debug, thiserror::Error)]
pub enum PluginError {
    #[error("插件 ID 不合法：{0}")]
    Id(#[from] IdError),
    #[error("插件清单不合法：{0}")]
    Manifest(String),
    #[error("权限声明不合法：{0}")]
    PermissionSpec(String),
    #[error("插件未获得权限 {permission}")]
    PermissionDenied { permission: Permission },
    #[error("网络访问被拒绝：{host} 不在插件的域名白名单内")]
    NetworkDenied { host: String },
    #[error("插件调用超时：{operation} 超过 {timeout_ms} ms")]
    Timeout { operation: String, timeout_ms: u64 },
    #[error("插件崩溃：{0}")]
    Trapped(String),
    #[error("插件 API 不兼容：{0}")]
    Incompatible(String),
    #[error("插件版本不满足宿主要求：{0}")]
    HostTooOld(String),
    #[error("插件能力未实现：{0}")]
    Unsupported(String),
}
