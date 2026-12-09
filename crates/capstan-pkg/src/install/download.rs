//! 安装器的下载层，负责体积上限、总截止时间与可选的 SHA-256 校验。

use std::fs;
use std::io::Read;
use std::path::Path;
use std::time::Duration;

use capstan_net_guard::DeadlineReader;

use crate::digest::verify_sha256;
use crate::error::PkgError;
use crate::release::{ReleaseAssets, fetch_expected_sha256};

/// 主题包下载体积上限。
pub const MAX_THEME_DOWNLOAD_BYTES: u64 = 32 * 1024 * 1024;

/// 单次包下载的总截止时间。客户端 `.timeout()` 只限制单次 `read()`，
/// 服务端慢速滴流仍可无限占用安装线程，这里再控总时长。
const PACKAGE_DOWNLOAD_DEADLINE: Duration = Duration::from_secs(300);
/// 插件包下载体积上限。
pub const MAX_PLUGIN_DOWNLOAD_BYTES: u64 = 64 * 1024 * 1024;

/// 下载到本地文件，超过上限立即中止，避免大文件或无限流占满磁盘。
pub fn download(url: &str, dest: &Path, max_bytes: u64) -> Result<(), PkgError> {
    // 仓库 Release JSON 里的下载地址不可信，首跳也要过与重定向相同的校验。
    let url = crate::parse_download_url(url, cfg!(test))?;
    let client = crate::http_client()?;
    let mut response = client
        .get(url.as_str())
        .send()
        .map_err(|error| PkgError::Network(error.to_string()))?;
    if !response.status().is_success() {
        return Err(PkgError::Network(format!(
            "{url} 返回 HTTP {}",
            response.status()
        )));
    }
    let mut file = fs::File::create(dest).map_err(|source| PkgError::Io {
        path: dest.to_path_buf(),
        source,
    })?;
    let mut reader = DeadlineReader::with_timeout(
        response.by_ref().take(max_bytes + 1),
        PACKAGE_DOWNLOAD_DEADLINE,
    );
    let copied = std::io::copy(&mut reader, &mut file).map_err(|source| PkgError::Io {
        path: dest.to_path_buf(),
        source,
    })?;
    if copied > max_bytes {
        let _ = fs::remove_file(dest);
        return Err(PkgError::ZipLimit(format!("下载超过 {max_bytes} 字节上限")));
    }
    Ok(())
}

/// 解析 Release 资产的期望摘要。声明了校验文件却取不到时必须直接报错，
/// 否则会静默退回「无校验安装」，让被篡改的资产照常落地。
pub(super) fn expected_sha256_for_release(
    assets: &ReleaseAssets,
) -> Result<Option<String>, PkgError> {
    match &assets.checksum_url {
        Some(checksum_url) => fetch_expected_sha256(checksum_url, &assets.asset_name),
        None => Ok(None),
    }
}

/// 下载并在有期望摘要时校验；不匹配时删除下载文件并返回错误。
pub(super) fn download_checked(
    url: &str,
    expected_sha256: Option<&str>,
    dest: &Path,
    max_bytes: u64,
) -> Result<(), PkgError> {
    download(url, dest, max_bytes)?;
    if let Some(expected) = expected_sha256
        && let Err(error) = verify_sha256(dest, expected)
    {
        let _ = fs::remove_file(dest);
        return Err(error);
    }
    Ok(())
}
