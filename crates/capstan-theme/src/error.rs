//! 主题包加载错误。错误文案会直接显示在安装确认卡与主题管理卡上。

use std::path::PathBuf;

use crate::id::ThemeIdError;

/// 主题包解析、校验与读取失败。
#[derive(Debug, thiserror::Error)]
pub enum ThemeError {
    #[error("读取 {path} 失败：{source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("theme.toml 解析失败：{0}")]
    Manifest(String),
    #[error("不支持的主题清单格式版本 {0}，当前只认 1")]
    UnsupportedSchema(u32),
    #[error("主题 ID 不合法：{0}")]
    Id(#[from] ThemeIdError),
    #[error("主题包内路径不合法：{0}")]
    InvalidPath(String),
    #[error("{path} 超出主题包体积上限：{bytes} 字节 > {limit} 字节")]
    TooLarge {
        path: String,
        bytes: u64,
        limit: u64,
    },
    #[error("主题包缺少资产：{0}")]
    MissingAsset(String),
    #[error("资产 {0} 不是普通文件，或指向主题包外")]
    UnsafeAsset(String),
    #[error("主题包 '{0}' 中没有 theme.toml")]
    MissingManifest(String),
    #[error("未知变体：{0}")]
    UnknownVariant(String),
    #[error("主题包要求 Capstan ≥ {required}，当前为 {host}")]
    HostTooOld { required: String, host: String },
    #[error("主题对比度不足：{0}")]
    LowContrast(String),
}
