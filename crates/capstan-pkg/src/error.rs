//! 安装流程的统一错误。网络层错误由宿主在下载阶段包装，这里只处理解析、解压与验收。

use std::path::PathBuf;

/// 包解析、解压、校验与落盘失败。
#[derive(Debug, thiserror::Error)]
pub enum PkgError {
    #[error("无法识别的链接：{0}")]
    UnsupportedUrl(String),
    #[error("链接格式不合法：{0}")]
    InvalidUrl(String),
    #[error("不支持的包类型：{0}")]
    UnknownKind(String),
    #[error("仓库索引 capstan-repo.toml 不合法：{0}")]
    Index(String),
    #[error("ZIP 读取失败：{0}")]
    Zip(String),
    #[error("ZIP 条目不安全：{0}")]
    UnsafeEntry(String),
    #[error("ZIP 超出限制：{0}")]
    ZipLimit(String),
    #[error("读写 {path} 失败：{source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("SHA-256 不匹配：期望 {expected}，实际 {actual}")]
    DigestMismatch { expected: String, actual: String },
    #[error("更新包 ID 不匹配：期望 {expected}，实际 {actual}")]
    PackageIdMismatch { expected: String, actual: String },
    #[error("版本号不合法：{0}")]
    Version(String),
    #[error("拒绝降级安装：已安装 {installed}，待安装 {incoming}")]
    Downgrade { installed: String, incoming: String },
    #[error("找不到包根目录（缺少 {0}）")]
    MissingRoot(String),
    #[error("找到多个包根目录，请在链接里指定子目录：{0:?}")]
    AmbiguousRoot(Vec<String>),
    #[error("主题包校验失败：{0}")]
    Theme(#[from] capstan_theme::ThemeError),
    #[error("插件清单不合法：{0}")]
    Plugin(#[from] capstan_plugin_api::PluginError),
    #[error("目标目录已存在：{0}")]
    AlreadyInstalled(PathBuf),
    #[error("source.json 解析失败：{0}")]
    Source(String),
    #[error("网络请求失败：{0}")]
    Network(String),
}
