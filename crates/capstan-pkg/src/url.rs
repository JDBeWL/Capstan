//! 仓库链接解析。零 Git、零本地工具链，把用户粘贴的链接规范化成「平台 + 仓库 +
//! 引用 + 子目录」或「包文件直链」，后续下载只需 `reqwest`。覆盖 GitHub、GitLab、
//! Gitea、Codeberg 的仓库主页、Tag 与 Release，以及 Monorepo 子目录与简写形式。

use serde::{Deserialize, Serialize};

use crate::error::PkgError;

/// 包类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PackageKind {
    Theme,
    Plugin,
}

impl PackageKind {
    /// 从文件名或 URL 路径末段推断。
    #[must_use]
    pub fn from_path(path: &str) -> Option<Self> {
        let file = path.rsplit('/').next().unwrap_or(path);
        if file.ends_with(".capstan-theme") {
            Some(Self::Theme)
        } else if file.ends_with(".capstan-pkg") {
            Some(Self::Plugin)
        } else {
            None
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Theme => "theme",
            Self::Plugin => "plugin",
        }
    }

    /// 包根目录必须包含的清单文件名。
    #[must_use]
    pub const fn manifest_name(self) -> &'static str {
        match self {
            Self::Theme => "theme.toml",
            Self::Plugin => "manifest.toml",
        }
    }

    /// 解压后总体积上限。
    #[must_use]
    pub const fn max_bytes(self) -> u64 {
        match self {
            Self::Theme => 32 * 1024 * 1024,
            Self::Plugin => 64 * 1024 * 1024,
        }
    }

    /// 发布资产的扩展名。
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Theme => ".capstan-theme",
            Self::Plugin => ".capstan-pkg",
        }
    }
}

/// 托管平台。`Direct` 用于包文件直链，没有仓库语义。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    GitHub,
    GitLab,
    Gitea,
    Codeberg,
    Direct,
    Local,
}

impl Provider {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GitHub => "github",
            Self::GitLab => "gitlab",
            Self::Gitea => "gitea",
            Self::Codeberg => "codeberg",
            Self::Direct => "direct",
            Self::Local => "local",
        }
    }

    #[must_use]
    pub const fn default_host(self) -> Option<&'static str> {
        match self {
            Self::GitHub => Some("github.com"),
            Self::GitLab => Some("gitlab.com"),
            Self::Codeberg => Some("codeberg.org"),
            Self::Gitea | Self::Direct | Self::Local => None,
        }
    }
}

/// 解析结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParsedSource {
    Repo(RepoRef),
    Direct { url: String, kind: PackageKind },
}

impl ParsedSource {
    /// 仓库链接在解析阶段还不知道包类型，需要先读 `capstan-repo.toml` 或资产扩展名。
    #[must_use]
    pub fn kind(&self) -> Option<PackageKind> {
        match self {
            Self::Repo(_) => None,
            Self::Direct { kind, .. } => Some(*kind),
        }
    }

    #[must_use]
    pub fn repo(&self) -> Option<&RepoRef> {
        match self {
            Self::Repo(repo) => Some(repo),
            Self::Direct { .. } => None,
        }
    }
}

/// 规范化后的仓库引用。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoRef {
    pub provider: Provider,
    pub host: String,
    /// `owner/repo`，GitLab 允许 `group/sub/repo`。
    pub repo: String,
    /// 分支、Tag 或提交。`None` 表示平台默认分支。
    pub git_ref: Option<String>,
    /// Monorepo 内的包目录，正斜杠分隔。
    pub subpath: Option<String>,
    /// Release Tag。与 `git_ref` 二选一，优先按 Release 资产安装。
    pub release_tag: Option<String>,
}

impl RepoRef {
    #[must_use]
    pub fn repo_name(&self) -> &str {
        self.repo.rsplit('/').next().unwrap_or(&self.repo)
    }

    /// 仓库网页地址。
    #[must_use]
    pub fn web_url(&self) -> String {
        format!("https://{}/{}", self.host, self.repo)
    }

    /// 分支与 Tag 的源码归档 ZIP。GitHub 的 `archive/<ref>.zip` 同时接受分支与 Tag。
    #[must_use]
    pub fn archive_url(&self, git_ref: &str) -> String {
        match self.provider {
            Provider::GitHub => {
                format!("https://github.com/{}/archive/{git_ref}.zip", self.repo)
            }
            Provider::GitLab => format!(
                "https://gitlab.com/{}/-/archive/{git_ref}/{}-{git_ref}.zip",
                self.repo,
                self.repo_name()
            ),
            Provider::Gitea | Provider::Codeberg => {
                format!("https://{}/{}/archive/{git_ref}.zip", self.host, self.repo)
            }
            Provider::Direct | Provider::Local => String::new(),
        }
    }

    /// Release 查询接口。GitLab 的项目路径需要百分号编码。
    #[must_use]
    pub fn release_api_url(&self) -> Option<String> {
        match self.provider {
            Provider::GitHub => Some(match &self.release_tag {
                Some(tag) => format!(
                    "https://api.github.com/repos/{}/releases/tags/{}",
                    self.repo, tag
                ),
                None => format!("https://api.github.com/repos/{}/releases/latest", self.repo),
            }),
            Provider::GitLab => {
                let project = self.repo.replace('/', "%2F");
                Some(match &self.release_tag {
                    Some(tag) => {
                        format!("https://gitlab.com/api/v4/projects/{project}/releases/{tag}")
                    }
                    None => format!("https://gitlab.com/api/v4/projects/{project}/releases"),
                })
            }
            Provider::Gitea | Provider::Codeberg => Some(match &self.release_tag {
                Some(tag) => format!(
                    "https://{}/api/v1/repos/{}/releases/tags/{}",
                    self.host, self.repo, tag
                ),
                None => format!(
                    "https://{}/api/v1/repos/{}/releases?limit=1",
                    self.host, self.repo
                ),
            }),
            Provider::Direct | Provider::Local => None,
        }
    }

    /// 仓库内文件的原始地址，用于读 `capstan-repo.toml`。
    #[must_use]
    pub fn raw_url(&self, git_ref: &str, path: &str) -> String {
        match self.provider {
            Provider::GitHub => format!(
                "https://raw.githubusercontent.com/{}/{git_ref}/{path}",
                self.repo
            ),
            Provider::GitLab => {
                format!("https://gitlab.com/{}/-/raw/{git_ref}/{path}", self.repo)
            }
            Provider::Gitea | Provider::Codeberg => format!(
                "https://{}/{}/raw/branch/{git_ref}/{path}",
                self.host, self.repo
            ),
            Provider::Direct | Provider::Local => String::new(),
        }
    }

    /// 多包仓库索引地址。
    #[must_use]
    pub fn repo_index_url(&self, git_ref: &str) -> String {
        self.raw_url(git_ref, "capstan-repo.toml")
    }
}

/// 解析用户输入。网络无关，纯字符串规范化。
pub fn parse_source(input: &str) -> Result<ParsedSource, PkgError> {
    let raw = input.trim();
    if raw.is_empty() {
        return Err(PkgError::InvalidUrl("链接为空".to_owned()));
    }
    for (prefix, provider) in [
        ("github:", Provider::GitHub),
        ("gitlab:", Provider::GitLab),
        ("codeberg:", Provider::Codeberg),
        ("gitea:", Provider::Gitea),
    ] {
        if let Some(rest) = raw.strip_prefix(prefix) {
            return parse_shortcut(provider, rest);
        }
    }
    if raw.starts_with("http://") || raw.starts_with("https://") {
        return parse_http(raw);
    }
    Err(PkgError::UnsupportedUrl(raw.to_owned()))
}

fn parse_shortcut(provider: Provider, rest: &str) -> Result<ParsedSource, PkgError> {
    // `owner/repo/sub/dir@v1.2.0`
    let (path, git_ref) = match rest.rsplit_once('@') {
        // 版本号同样要过规范化校验，否则 `?`/`#`/`..` 会被原样拼进归档与原始文件地址。
        Some((path, git_ref)) if !git_ref.is_empty() => (path, Some(normalize_ref(git_ref)?)),
        Some((_, _)) => {
            return Err(PkgError::InvalidUrl(format!("简写 {rest:?} 的版本号为空")));
        }
        None => (rest, None),
    };
    let segments: Vec<&str> = path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    if segments.len() < 2 {
        return Err(PkgError::InvalidUrl(format!(
            "简写 {rest:?} 至少需要 owner/repo 两段"
        )));
    }
    let repo = normalize_repo(&segments[..2])?;
    let subpath = normalize_subpath(&segments[2..])?;
    let host = provider
        .default_host()
        .ok_or_else(|| PkgError::InvalidUrl("gitea: 简写缺少主机名".to_owned()))?;
    Ok(ParsedSource::Repo(RepoRef {
        provider,
        host: host.to_owned(),
        repo,
        git_ref,
        subpath,
        release_tag: None,
    }))
}

fn parse_http(raw: &str) -> Result<ParsedSource, PkgError> {
    // 用标准 URL 解析而不是手切字符串。手切会把 `https://gitea.evil.com@attacker.com`
    // 里的 userinfo 当成主机，既误判平台，又让后续拼出的地址实际指向 attacker.com。
    let url =
        ::url::Url::parse(raw).map_err(|error| PkgError::InvalidUrl(format!("{raw}: {error}")))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(PkgError::InvalidUrl(raw.to_owned()));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(PkgError::InvalidUrl(
            "链接不允许包含 userinfo（user@host 形式）".to_owned(),
        ));
    }
    // `Url::parse` 会把 `..` 归一化掉，原始链接里的路径穿越必须在归一化前拦下，
    // 否则 `.../tree/main/../escape` 会被悄悄折叠成一个看似合法的路径。
    let raw_path = raw
        .split_once("://")
        .and_then(|(_, rest)| rest.find('/').map(|index| &rest[index..]))
        .unwrap_or("");
    let raw_path = raw_path.split(['?', '#']).next().unwrap_or("");
    if raw_path
        .split('/')
        .any(|segment| segment == "." || segment == "..")
    {
        return Err(PkgError::InvalidUrl(format!("{raw} 含路径穿越分段")));
    }
    let hostname = url
        .host_str()
        .ok_or_else(|| PkgError::InvalidUrl(raw.to_owned()))?
        .to_ascii_lowercase();
    // Gitea 等自建实例常监听非默认端口，拼 API 与归档地址时必须保留，否则会退回 443。
    let host = match url.port() {
        Some(port) => format!("{hostname}:{port}"),
        None => hostname.clone(),
    };
    let path = url.path();

    if let Some(kind) = PackageKind::from_path(path) {
        return Ok(ParsedSource::Direct {
            url: raw.to_owned(),
            kind,
        });
    }

    let provider = provider_for_host(&hostname)
        .ok_or_else(|| PkgError::UnsupportedUrl(format!("{hostname} 不是受支持的仓库平台")))?;
    let segments: Vec<&str> = path
        .trim_matches('/')
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();

    match provider {
        Provider::GitHub => parse_github(&host, &segments),
        Provider::GitLab => parse_gitlab(&host, &segments),
        Provider::Gitea | Provider::Codeberg => parse_gitea(provider, &host, &segments),
        Provider::Direct | Provider::Local => unreachable!("Direct/Local 不走仓库解析"),
    }
}

fn provider_for_host(host: &str) -> Option<Provider> {
    if host == "github.com" || host == "www.github.com" {
        Some(Provider::GitHub)
    } else if host == "gitlab.com" || host == "www.gitlab.com" {
        Some(Provider::GitLab)
    } else if host == "codeberg.org" || host == "www.codeberg.org" {
        Some(Provider::Codeberg)
    } else if host.starts_with("gitea.") || host.contains(".gitea.") {
        Some(Provider::Gitea)
    } else {
        None
    }
}

fn parse_github(host: &str, segments: &[&str]) -> Result<ParsedSource, PkgError> {
    if segments.len() < 2 {
        return Err(PkgError::InvalidUrl(
            "GitHub 链接缺少 owner/repo".to_owned(),
        ));
    }
    let repo = normalize_repo(&segments[..2])?;
    let rest = &segments[2..];
    let mut git_ref = None;
    let mut subpath = None;
    let mut release_tag = None;
    match rest {
        [] => {}
        ["tree", git_ref_value, tail @ ..] => {
            git_ref = Some(normalize_ref(git_ref_value)?);
            subpath = normalize_subpath(tail)?;
        }
        ["releases", "tag", tag, ..] => {
            release_tag = Some(normalize_ref(tag)?);
        }
        ["blob", ..] => {
            return Err(PkgError::UnsupportedUrl(
                "这是文件页面，请改用仓库主页、tree 子目录或 Release 链接".to_owned(),
            ));
        }
        ["archive", ..] | ["releases", "download", ..] => {
            return Err(PkgError::UnsupportedUrl(
                "这是归档或资产下载地址，请改用仓库主页或 Release 链接".to_owned(),
            ));
        }
        _ => {
            return Err(PkgError::UnsupportedUrl(format!(
                "无法识别的 GitHub 路径：{}",
                rest.join("/")
            )));
        }
    }
    Ok(ParsedSource::Repo(RepoRef {
        provider: Provider::GitHub,
        host: host.to_owned(),
        repo,
        git_ref,
        subpath,
        release_tag,
    }))
}

fn parse_gitlab(host: &str, segments: &[&str]) -> Result<ParsedSource, PkgError> {
    let joined = segments.join("/");
    let (repo_path, rest) = match joined.split_once("/-/") {
        Some((repo, rest)) => (repo.to_owned(), rest.to_owned()),
        None => (joined, String::new()),
    };
    let repo_segments: Vec<&str> = repo_path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    if repo_segments.len() < 2 {
        return Err(PkgError::InvalidUrl(
            "GitLab 链接缺少 group/repo".to_owned(),
        ));
    }
    // 统一走 normalize_repo，逐段校验并剥离仓库名末尾的 `.git`，这在 clone 链接中很常见。
    let repo = normalize_repo(&repo_segments)?;

    let rest_segments: Vec<&str> = rest
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    let mut git_ref = None;
    let mut subpath = None;
    let mut release_tag = None;
    match rest_segments.as_slice() {
        [] => {}
        ["tree", git_ref_value, tail @ ..] => {
            git_ref = Some(normalize_ref(git_ref_value)?);
            subpath = normalize_subpath(tail)?;
        }
        ["releases", tag] => release_tag = Some(normalize_ref(tag)?),
        ["releases", "tag", tag, ..] | ["tags", tag, ..] => {
            release_tag = Some(normalize_ref(tag)?);
        }
        ["blob" | "archive", ..] => {
            return Err(PkgError::UnsupportedUrl(
                "这是文件或归档页面，请改用仓库主页、tree 子目录或 Release 链接".to_owned(),
            ));
        }
        _ => {
            return Err(PkgError::UnsupportedUrl(format!(
                "无法识别的 GitLab 路径：{rest}"
            )));
        }
    }
    Ok(ParsedSource::Repo(RepoRef {
        provider: Provider::GitLab,
        host: host.to_owned(),
        repo,
        git_ref,
        subpath,
        release_tag,
    }))
}

fn parse_gitea(
    provider: Provider,
    host: &str,
    segments: &[&str],
) -> Result<ParsedSource, PkgError> {
    if segments.len() < 2 {
        return Err(PkgError::InvalidUrl(
            "Codeberg/Gitea 链接缺少 owner/repo".to_owned(),
        ));
    }
    let repo = normalize_repo(&segments[..2])?;
    let rest = &segments[2..];
    let mut git_ref = None;
    let mut subpath = None;
    let mut release_tag = None;
    match rest {
        [] => {}
        ["src", kind, git_ref_value, tail @ ..] => {
            if !matches!(*kind, "branch" | "tag" | "commit") {
                return Err(PkgError::UnsupportedUrl(format!(
                    "未知的源码路径类型 {kind:?}"
                )));
            }
            git_ref = Some(normalize_ref(git_ref_value)?);
            subpath = normalize_subpath(tail)?;
        }
        ["tree", git_ref_value, tail @ ..] => {
            git_ref = Some(normalize_ref(git_ref_value)?);
            subpath = normalize_subpath(tail)?;
        }
        ["releases", "tag", tag, ..] => release_tag = Some(normalize_ref(tag)?),
        ["archive", ..] => {
            return Err(PkgError::UnsupportedUrl(
                "这是归档下载地址，请改用仓库主页或 Release 链接".to_owned(),
            ));
        }
        _ => {
            return Err(PkgError::UnsupportedUrl(format!(
                "无法识别的 {} 路径：{}",
                provider.as_str(),
                rest.join("/")
            )));
        }
    }
    Ok(ParsedSource::Repo(RepoRef {
        provider,
        host: host.to_owned(),
        repo,
        git_ref,
        subpath,
        release_tag,
    }))
}

fn normalize_repo(segments: &[&str]) -> Result<String, PkgError> {
    let mut out = Vec::with_capacity(segments.len());
    for segment in segments {
        if !valid_repo_segment(segment) {
            return Err(PkgError::InvalidUrl(format!(
                "仓库路径含非法分段 {segment:?}"
            )));
        }
        // `.git` 本身是合法字符组合，剥掉后缀后可能变成空串，必须在这里拦下。
        let trimmed = segment.strip_suffix(".git").unwrap_or(segment);
        if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
            return Err(PkgError::InvalidUrl(format!(
                "仓库分段 {segment:?} 去掉 `.git` 后为空"
            )));
        }
        out.push(trimmed);
    }
    Ok(out.join("/"))
}

fn valid_repo_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment.len() <= 100
        && segment != "."
        && segment != ".."
        && segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn normalize_ref(raw: &str) -> Result<String, PkgError> {
    let raw = raw.trim();
    if raw.is_empty() || raw.len() > 200 {
        return Err(PkgError::InvalidUrl(format!("版本引用 {raw:?} 不合法")));
    }
    // `%` 会与百分号编码混用，可能绕过后续的路径分段校验，与 `?`/`#` 一并拒绝。
    if raw
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '?' | '#' | '\\' | '%'))
    {
        return Err(PkgError::InvalidUrl(format!("版本引用 {raw:?} 含非法字符")));
    }
    // 分支名本身可以带 `/`，但不能出现空段、`.` 或 `..`，否则 `archive/<ref>.zip`
    // 之类拼出的地址会发生路径穿越。
    if raw
        .split('/')
        .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return Err(PkgError::InvalidUrl(format!(
            "版本引用 {raw:?} 含路径穿越分段"
        )));
    }
    Ok(raw.to_owned())
}

fn normalize_subpath(segments: &[&str]) -> Result<Option<String>, PkgError> {
    if segments.is_empty() {
        return Ok(None);
    }
    let joined = segments.join("/");
    if capstan_theme::is_safe_relative_path(&joined) {
        Ok(Some(joined))
    } else {
        Err(PkgError::InvalidUrl(format!(
            "子目录 {joined:?} 含路径穿越或非法字符"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::{PackageKind, ParsedSource, Provider, parse_source};

    fn repo(input: &str) -> super::RepoRef {
        match parse_source(input).expect("应能解析") {
            ParsedSource::Repo(repo) => repo,
            ParsedSource::Direct { .. } => panic!("不应解析成直链"),
        }
    }

    #[test]
    fn parses_github_root_and_release_tag() {
        let root = repo("https://github.com/owner/repo");
        assert_eq!(root.provider, Provider::GitHub);
        assert_eq!(root.repo, "owner/repo");
        assert!(root.git_ref.is_none());
        assert!(root.subpath.is_none());
        assert_eq!(
            root.release_api_url().as_deref(),
            Some("https://api.github.com/repos/owner/repo/releases/latest")
        );

        let tag = repo("https://github.com/owner/repo/releases/tag/v1.2.0");
        assert_eq!(tag.release_tag.as_deref(), Some("v1.2.0"));
        assert_eq!(
            tag.release_api_url().as_deref(),
            Some("https://api.github.com/repos/owner/repo/releases/tags/v1.2.0")
        );
    }

    #[test]
    fn parses_monorepo_subdirectories() {
        let gh = repo("https://github.com/owner/repo/tree/main/packages/themes/shittim");
        assert_eq!(gh.git_ref.as_deref(), Some("main"));
        assert_eq!(gh.subpath.as_deref(), Some("packages/themes/shittim"));
        assert_eq!(
            gh.archive_url("main"),
            "https://github.com/owner/repo/archive/main.zip"
        );

        let gl = repo("https://gitlab.com/group/sub/repo/-/tree/main/packages/themes/endfield");
        assert_eq!(gl.provider, Provider::GitLab);
        assert_eq!(gl.repo, "group/sub/repo");
        assert_eq!(gl.subpath.as_deref(), Some("packages/themes/endfield"));
        assert_eq!(
            gl.archive_url("main"),
            "https://gitlab.com/group/sub/repo/-/archive/main/repo-main.zip"
        );
    }

    #[test]
    fn parses_codeberg_and_gitea_sources() {
        let codeberg = repo("https://codeberg.org/owner/repo/src/branch/main/themes/x");
        assert_eq!(codeberg.provider, Provider::Codeberg);
        assert_eq!(codeberg.git_ref.as_deref(), Some("main"));
        assert_eq!(codeberg.subpath.as_deref(), Some("themes/x"));
        assert_eq!(
            codeberg.repo_index_url("main"),
            "https://codeberg.org/owner/repo/raw/branch/main/capstan-repo.toml"
        );

        let gitea = repo("https://gitea.example.com/owner/repo");
        assert_eq!(gitea.provider, Provider::Gitea);
        assert_eq!(
            gitea.release_api_url().as_deref(),
            Some("https://gitea.example.com/api/v1/repos/owner/repo/releases?limit=1")
        );
    }

    #[test]
    fn expands_shortcuts() {
        let pinned = repo("github:owner/repo@v1.2.0");
        assert_eq!(pinned.git_ref.as_deref(), Some("v1.2.0"));

        let sub = repo("github:owner/repo/packages/themes/shittim");
        assert_eq!(sub.subpath.as_deref(), Some("packages/themes/shittim"));
    }

    #[test]
    fn recognizes_direct_package_links_with_query() {
        let parsed = parse_source(
            "https://example.com/downloads/endfield.capstan-theme?token=abc&expires=1",
        )
        .expect("直链");
        match parsed {
            ParsedSource::Direct { url, kind } => {
                assert_eq!(kind, PackageKind::Theme);
                assert!(url.ends_with("token=abc&expires=1"), "签名参数不能丢");
            }
            ParsedSource::Repo(_) => panic!("不应解析成仓库"),
        }
    }

    #[test]
    fn rejects_percent_encoded_refs_and_keeps_gitea_port() {
        for input in [
            "github:owner/repo@feat%2Fescape",
            "https://github.com/owner/repo/tree/feat%2Fescape",
            "https://codeberg.org/owner/repo/src/branch/feat%2Fescape",
        ] {
            assert!(parse_source(input).is_err(), "应拒绝含 % 的引用 {input:?}");
        }

        let gitea = repo("https://gitea.example.com:3000/owner/repo");
        assert_eq!(gitea.provider, Provider::Gitea);
        assert_eq!(gitea.host, "gitea.example.com:3000");
        assert_eq!(
            gitea.release_api_url().as_deref(),
            Some("https://gitea.example.com:3000/api/v1/repos/owner/repo/releases?limit=1")
        );
        assert_eq!(
            gitea.archive_url("main"),
            "https://gitea.example.com:3000/owner/repo/archive/main.zip"
        );
    }

    #[test]
    fn rejects_unknown_or_unsafe_links() {
        for input in [
            "",
            "owner/repo",
            "https://example.com/owner/repo",
            "https://github.com/owner/repo/blob/main/theme.toml",
            "https://github.com/owner/repo/archive/main.zip",
            "https://github.com/../repo",
            "https://github.com/owner/repo/tree/main/../escape",
        ] {
            assert!(parse_source(input).is_err(), "应拒绝 {input:?}");
        }
    }
}
