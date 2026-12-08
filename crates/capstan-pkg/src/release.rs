//! 托管平台 Release 资产解析，覆盖 GitHub、GitLab、Gitea 与 Codeberg。独立功能插件
//! 仓库通过 Release 分发预编译的 `.capstan-pkg` 与可选 `SHA256SUMS`；主题包同样优先
//! 取 Release `.capstan-theme`，若无 Release 则由调用方回退到分支源码归档。

use std::io::Read;
use std::time::Duration;

use capstan_net_guard::DeadlineReader;
use serde_json::Value;

use crate::digest::parse_sha256sums;
use crate::error::PkgError;
use crate::url::{PackageKind, Provider};

/// Release API 响应体与校验文件体积上限。
const MAX_METADATA_BYTES: u64 = 1024 * 1024;
/// 元数据请求的总截止时间，防止慢速滴流长期占用安装线程。
const METADATA_DEADLINE: Duration = Duration::from_secs(30);

/// 从单个 Release 解析出的包资产与可选校验文件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseAssets {
    pub tag: Option<String>,
    pub asset_name: String,
    pub download_url: String,
    pub checksum_url: Option<String>,
}

/// 查询平台 Release API，提取匹配 `kind` 扩展名的包资产与可选 `SHA256SUMS` / `.sha256` 链接。
pub fn fetch_release_assets(
    api_url: &str,
    provider: Provider,
    kind: PackageKind,
) -> Result<ReleaseAssets, PkgError> {
    let text = fetch_text(api_url, MAX_METADATA_BYTES)?;
    parse_release_json(&text, provider, kind)
}

/// 下载并解析 `SHA256SUMS` 或单文件 `.sha256`，返回目标资产的期望小写十六进制摘要。
pub fn fetch_expected_sha256(
    checksum_url: &str,
    asset_name: &str,
) -> Result<Option<String>, PkgError> {
    let text = fetch_text(checksum_url, MAX_METADATA_BYTES)?;
    // 清单存在却找不到目标资产时必须 fail-closed：否则发布方（或被篡改的响应）
    // 只要删掉一行，安装就会静默降级为「无校验」。
    extract_expected_sha256(&text, asset_name)
        .map(Some)
        .ok_or_else(|| PkgError::Network(format!("校验清单中没有 {asset_name} 的 SHA-256 条目")))
}

#[must_use]
pub fn extract_expected_sha256(text: &str, asset_name: &str) -> Option<String> {
    let sums = parse_sha256sums(text);
    if let Some(found) = sums.get(asset_name) {
        return Some(found.clone());
    }
    // 也兼容清单里带 `./name` 前缀或仅有一条裸 64 位哈希的 `.sha256` 文件。
    for (name, digest) in &sums {
        let bare = name.rsplit('/').next().unwrap_or(name);
        if bare == asset_name {
            return Some(digest.clone());
        }
    }
    let trimmed = text.trim();
    if trimmed.len() == 64 && trimmed.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Some(trimmed.to_ascii_lowercase());
    }
    None
}

pub fn parse_release_json(
    source: &str,
    provider: Provider,
    kind: PackageKind,
) -> Result<ReleaseAssets, PkgError> {
    let parsed: Value = serde_json::from_str(source)
        .map_err(|error| PkgError::Network(format!("解析 Release JSON 失败：{error}")))?;
    let release = match parsed {
        Value::Array(mut items) => items
            .drain(..)
            .next()
            .ok_or_else(|| missing_release_error(kind))?,
        Value::Object(_) => parsed,
        _ => return Err(missing_release_error(kind)),
    };

    let tag = release
        .get("tag_name")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);

    let candidates = extract_asset_pairs(&release, provider);
    let extension = kind.extension();
    let (asset_name, download_url) = candidates
        .iter()
        .find(|(name, _)| name.ends_with(extension))
        .cloned()
        .ok_or_else(|| missing_release_error(kind))?;

    let exact_sha = format!("{asset_name}.sha256");
    let checksum_url = candidates
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(&exact_sha))
        .or_else(|| {
            candidates.iter().find(|(name, _)| {
                let lower = name.to_ascii_lowercase();
                lower == "sha256sums" || lower == "sha256sums.txt" || lower.ends_with(".sha256sums")
            })
        })
        .map(|(_, url)| url.clone());

    Ok(ReleaseAssets {
        tag,
        asset_name,
        download_url,
        checksum_url,
    })
}

fn extract_asset_pairs(release: &Value, provider: Provider) -> Vec<(String, String)> {
    match provider {
        Provider::GitLab => release
            .get("assets")
            .and_then(|assets| assets.get("links"))
            .and_then(Value::as_array)
            .map(|links| {
                links
                    .iter()
                    .filter_map(|link| {
                        let name = link.get("name").and_then(Value::as_str)?;
                        let url = link
                            .get("direct_asset_url")
                            .or_else(|| link.get("url"))
                            .and_then(Value::as_str)?;
                        Some((name.to_owned(), url.to_owned()))
                    })
                    .collect()
            })
            .unwrap_or_default(),
        Provider::GitHub | Provider::Gitea | Provider::Codeberg => release
            .get("assets")
            .and_then(Value::as_array)
            .map(|assets| {
                assets
                    .iter()
                    .filter_map(|asset| {
                        let name = asset.get("name").and_then(Value::as_str)?;
                        let url = asset
                            .get("browser_download_url")
                            .or_else(|| asset.get("download_url"))
                            .and_then(Value::as_str)?;
                        Some((name.to_owned(), url.to_owned()))
                    })
                    .collect()
            })
            .unwrap_or_default(),
        Provider::Direct | Provider::Local => Vec::new(),
    }
}

fn missing_release_error(kind: PackageKind) -> PkgError {
    match kind {
        PackageKind::Plugin => PkgError::MissingRoot(
            "该仓库未发布预编译 .capstan-pkg Release 资产；请联系作者发布 Release，或本地构建后通过「选择本地包」导入（Capstan 不会在本地执行仓库构建脚本）".to_owned(),
        ),
        PackageKind::Theme => PkgError::MissingRoot("仓库 Release 中未找到 .capstan-theme 资产".to_owned()),
    }
}

fn fetch_text(url: &str, max_bytes: u64) -> Result<String, PkgError> {
    let url = crate::parse_download_url(url, cfg!(test))?;
    let client = crate::http_client()?;
    let mut response = client
        .get(url.as_str())
        .header(reqwest::header::ACCEPT, "application/json, text/plain, */*")
        .send()
        .map_err(|error| PkgError::Network(error.to_string()))?;
    if !response.status().is_success() {
        return Err(PkgError::Network(format!(
            "{url} 返回 HTTP {}",
            response.status()
        )));
    }
    let mut bytes = Vec::new();
    let mut reader =
        DeadlineReader::with_timeout(response.by_ref().take(max_bytes + 1), METADATA_DEADLINE);
    reader
        .read_to_end(&mut bytes)
        .map_err(|error| PkgError::Network(error.to_string()))?;
    if bytes.len() as u64 > max_bytes {
        return Err(PkgError::ZipLimit(format!(
            "元数据响应超过 {max_bytes} 字节上限"
        )));
    }
    String::from_utf8(bytes).map_err(|error| PkgError::Network(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::{extract_expected_sha256, parse_release_json};
    use crate::url::{PackageKind, Provider};

    #[test]
    fn parses_github_and_gitlab_release_assets_and_checksums() {
        let gh = r#"{
            "tag_name": "v1.2.0",
            "assets": [
                {"name": "navidrome.capstan-pkg", "browser_download_url": "https://example.test/navidrome.capstan-pkg"},
                {"name": "SHA256SUMS", "browser_download_url": "https://example.test/SHA256SUMS"}
            ]
        }"#;
        let parsed = parse_release_json(gh, Provider::GitHub, PackageKind::Plugin).expect("GitHub");
        assert_eq!(parsed.tag.as_deref(), Some("v1.2.0"));
        assert_eq!(parsed.asset_name, "navidrome.capstan-pkg");
        assert_eq!(
            parsed.checksum_url.as_deref(),
            Some("https://example.test/SHA256SUMS")
        );

        let gl = r#"[{
            "tag_name": "v2.0.0",
            "assets": {
                "links": [
                    {"name": "demo.capstan-pkg", "direct_asset_url": "https://gitlab.test/demo.capstan-pkg"},
                    {"name": "demo.capstan-pkg.sha256", "direct_asset_url": "https://gitlab.test/demo.capstan-pkg.sha256"}
                ]
            }
        }]"#;
        let parsed = parse_release_json(gl, Provider::GitLab, PackageKind::Plugin).expect("GitLab");
        assert_eq!(parsed.download_url, "https://gitlab.test/demo.capstan-pkg");
        assert_eq!(
            parsed.checksum_url.as_deref(),
            Some("https://gitlab.test/demo.capstan-pkg.sha256")
        );
    }

    #[test]
    fn extracts_bare_and_table_sha256() {
        let digest = "a".repeat(64);
        assert_eq!(
            extract_expected_sha256(&format!("{digest}\n"), "demo.capstan-pkg").as_deref(),
            Some(digest.as_str())
        );
        assert_eq!(
            extract_expected_sha256(
                &format!("{digest}  ./demo.capstan-pkg\n"),
                "demo.capstan-pkg"
            )
            .as_deref(),
            Some(digest.as_str())
        );
    }
}
