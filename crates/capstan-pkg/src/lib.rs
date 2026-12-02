//! 扩展包安装的纯逻辑层：仓库链接解析、多包索引、安全 ZIP 解压、SHA-256 与来源记录。
//!
//! 本 crate 不做网络请求。宿主拿到 [`ParsedSource`] 后用 `reqwest` 下载到临时目录，
//! 再调用 [`stage_zip`] 验收；这样安装流程可被 `wiremock` 与本地 ZIP 完整测试，
//! 也不会在解析阶段触发任何外部副作用。

pub mod digest;
pub mod error;
pub mod index;
pub mod safe_zip;
pub mod source;
pub mod stage;
pub mod url;

pub use digest::{parse_sha256sums, sha256_bytes, sha256_file, verify_sha256};
pub use error::PkgError;
pub use index::{PackageEntry, REPO_INDEX_FILE, RepoIndex};
pub use safe_zip::{ExtractLimits, ExtractOutcome, ExtractedFile, extract_zip, find_package_root};
pub use source::SourceRecord;
pub use stage::{PackageSummary, StagedPackage, commit, stage_zip};
pub use url::{PackageKind, ParsedSource, Provider, RepoRef, parse_source};
