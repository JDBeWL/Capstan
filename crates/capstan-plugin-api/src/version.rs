//! 版本兼容检查。插件在清单里声明编译时的 API 版本与最低宿主版本，
//! 安装、启动、升级三处都走同一套规则，避免出现「能装不能跑」。

use semver::Version;

use crate::error::PluginError;

/// 宿主实现的最高扩展 API 版本（对应 `capstan:decoder@0.3.0`，同时向后兼容
/// `capstan:plugin@0.2.0` 与 `0.1.0` 插件）。
pub const API_VERSION: &str = "0.3.0";

/// 常规插件 WIT 包（`wit/capstan-plugin.wit`）的二进制接口版本；
/// 保持 `0.2.0` 不变，保证既有来源插件零重编即可运行。
pub const PLUGIN_WIT_VERSION: &str = "0.2.0";

/// 独立解码器 WIT 包（`wit/capstan-decoder-v3.wit`）的接口版本。
pub const DECODER_WIT_VERSION: &str = "0.3.0";

/// 插件 API 必须与宿主同主版本，且次版本不高于宿主：
/// 插件可能用到宿主没有的新接口，反向则永远安全。
pub fn check_api_compat(host_api: &str, plugin_api: Option<&Version>) -> Result<(), PluginError> {
    let host = parse_version(host_api, "宿主 API 版本")?;
    let Some(plugin) = plugin_api else {
        return Ok(());
    };
    let compatible = plugin.major == host.major && plugin.minor <= host.minor;
    if compatible {
        Ok(())
    } else {
        Err(PluginError::Incompatible(format!(
            "插件按 API {plugin} 编译，宿主只提供 {host}；请升级 Capstan 或改用兼容版本的插件"
        )))
    }
}

/// 最低宿主版本检查。`None` 表示插件不限制。
pub fn check_host_version(min: Option<&Version>, host: &str) -> Result<(), PluginError> {
    let host = parse_version(host, "宿主版本")?;
    let Some(min) = min else {
        return Ok(());
    };
    if host >= *min {
        Ok(())
    } else {
        Err(PluginError::HostTooOld(format!(
            "插件要求 Capstan ≥ {min}，当前为 {host}"
        )))
    }
}

fn parse_version(raw: &str, what: &str) -> Result<Version, PluginError> {
    Version::parse(raw)
        .map_err(|error| PluginError::Manifest(format!("{what} {raw:?} 不是合法 SemVer：{error}")))
}

#[cfg(test)]
mod tests {
    use semver::Version;

    use super::{check_api_compat, check_host_version};

    fn version(raw: &str) -> Version {
        Version::parse(raw).expect("测试用版本")
    }

    #[test]
    fn api_compat_requires_same_major_and_no_newer_minor() {
        assert!(check_api_compat("0.1.0", Some(&version("0.1.0"))).is_ok());
        assert!(check_api_compat("0.1.5", Some(&version("0.1.0"))).is_ok());
        assert!(check_api_compat("0.2.0", Some(&version("0.1.9"))).is_ok());
        assert!(check_api_compat("0.1.0", Some(&version("0.2.0"))).is_err());
        assert!(check_api_compat("1.1.0", Some(&version("2.0.0"))).is_err());
        assert!(check_api_compat("1.1.0", None).is_ok(), "未声明视为兼容");
    }

    #[test]
    fn host_version_is_a_lower_bound() {
        assert!(check_host_version(Some(&version("0.9.0")), "0.9.0").is_ok());
        assert!(check_host_version(Some(&version("0.9.0")), "1.0.0").is_ok());
        assert!(check_host_version(Some(&version("0.9.0")), "0.8.9").is_err());
        assert!(check_host_version(None, "0.1.0").is_ok());
    }

    #[test]
    fn invalid_versions_are_reported_as_manifest_errors() {
        assert!(check_api_compat("0.1", None).is_err());
        assert!(check_host_version(None, "nightly").is_err());
    }
}
