//! 扩展包安装层：仓库链接解析、多包索引、安全 ZIP 解压、SHA-256、来源记录与主题包下载安装。
//!
//! 解析与验收不触网；只有 [`install_theme_from_link`] 会在后台线程发起 HTTP 下载，
//! 因此安装核心可被本地 ZIP 与 `wiremock` 完整测试。

pub mod digest;
pub mod error;
pub mod index;
pub mod install;
pub mod release;
pub mod safe_zip;
pub mod source;
pub mod stage;
pub mod url;

pub use digest::{parse_sha256sums, sha256_bytes, sha256_file, sha256_tree, verify_sha256};
pub use error::PkgError;
pub use index::{PackageEntry, REPO_INDEX_FILE, RepoIndex};
pub use install::{
    InstalledPlugin, InstalledTheme, MAX_PLUGIN_DOWNLOAD_BYTES, MAX_THEME_DOWNLOAD_BYTES,
    PendingPluginInstall, PluginUpdateCheck, check_and_prepare_plugin_update,
    commit_prepared_plugin, download, install_plugin_from_link, install_plugin_from_path,
    install_theme_from_link, install_theme_from_path, install_themes_from_link,
    prepare_plugin_from_link, prepare_plugin_from_path, prepare_plugin_from_release_api,
};
pub use release::{ReleaseAssets, fetch_expected_sha256, fetch_release_assets};
pub use safe_zip::{ExtractLimits, ExtractOutcome, ExtractedFile, extract_zip, find_package_root};
pub use source::SourceRecord;
pub use stage::{PackageSummary, StagedPackage, commit, stage_zip};
pub use url::{PackageKind, ParsedSource, Provider, RepoRef, parse_source};
