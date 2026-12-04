//! 已安装插件的磁盘视图。加载时重新解析清单与权限，防止安装后被手改提权；
//! 入口文件必须留在包内且是 `.wasm`。

use std::fs;
use std::path::{Path, PathBuf};

use capstan_plugin_api::manifest::is_safe_relative_path;
use capstan_plugin_api::{PermissionSet, PluginId, PluginManifest};

use crate::error::HostError;

pub const MAX_MANIFEST_BYTES: u64 = 256 * 1024;
pub const MAX_ICON_BYTES: u64 = 512 * 1024;

#[derive(Clone, Debug)]
pub struct LoadedPlugin {
    pub root: PathBuf,
    pub manifest: PluginManifest,
    pub permissions: PermissionSet,
    pub entrypoint: PathBuf,
    pub icon_path: Option<PathBuf>,
}

impl LoadedPlugin {
    pub fn load(root: &Path, host_api: &str, host_capstan: &str) -> Result<Self, HostError> {
        let manifest_path = root.join("manifest.toml");
        let metadata =
            fs::metadata(&manifest_path).map_err(|source| HostError::io(&manifest_path, source))?;
        if metadata.len() > MAX_MANIFEST_BYTES {
            return Err(HostError::Plugin(
                capstan_plugin_api::PluginError::Manifest(format!(
                    "manifest.toml 超过 {MAX_MANIFEST_BYTES} 字节"
                )),
            ));
        }
        let source = fs::read_to_string(&manifest_path)
            .map_err(|source| HostError::io(&manifest_path, source))?;
        let manifest = PluginManifest::parse(&source)?;
        let permissions = manifest.validate(host_api, host_capstan)?;

        if !is_safe_relative_path(&manifest.entrypoint) {
            return Err(HostError::Plugin(
                capstan_plugin_api::PluginError::Manifest("入口文件必须是包内相对路径".to_owned()),
            ));
        }
        let canonical_root = root
            .canonicalize()
            .map_err(|source| HostError::io(root, source))?;
        let entrypoint = canonical_root.join(&manifest.entrypoint);
        let canonical_entry = entrypoint.canonicalize().map_err(|_| {
            HostError::Plugin(capstan_plugin_api::PluginError::Manifest(format!(
                "入口文件不存在：{}",
                manifest.entrypoint
            )))
        })?;
        if !canonical_entry.starts_with(&canonical_root) || !canonical_entry.is_file() {
            return Err(HostError::Plugin(
                capstan_plugin_api::PluginError::Manifest(
                    "入口文件指向包外或不是普通文件".to_owned(),
                ),
            ));
        }
        let icon_path = match &manifest.icon {
            Some(rel) => {
                let candidate = canonical_root.join(rel);
                candidate.canonicalize().ok().filter(|path| {
                    path.starts_with(&canonical_root)
                        && path.is_file()
                        && fs::metadata(path).is_ok_and(|meta| meta.len() <= MAX_ICON_BYTES)
                })
            }
            None => None,
        };
        Ok(Self {
            root: canonical_root,
            manifest,
            permissions,
            entrypoint: canonical_entry,
            icon_path,
        })
    }

    #[must_use]
    pub fn id(&self) -> &PluginId {
        &self.manifest.id
    }

    #[must_use]
    pub fn is_music_source(&self) -> bool {
        self.manifest.is_music_source(&self.permissions)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::LoadedPlugin;

    const MANIFEST: &str = r#"
schema_version = 1
id = "com.example.test"
name = "Test"
version = "1.0.0"
api_version = "0.1.0"
entrypoint = "plugin.wasm"

[permissions]
network = ["api.example.com"]
"#;

    #[test]
    fn rejects_an_entrypoint_that_escapes_the_package() {
        let temp = tempfile::tempdir().expect("临时目录");
        fs::write(temp.path().join("manifest.toml"), MANIFEST).expect("清单");
        fs::write(temp.path().join("plugin.wasm"), b"\0asm").expect("入口");
        let loaded = LoadedPlugin::load(temp.path(), "0.1.0", "0.9.0").expect("加载");
        assert!(loaded.permissions.allows_host("api.example.com"));
        assert_eq!(
            loaded.entrypoint,
            temp.path().join("plugin.wasm").canonicalize().unwrap()
        );

        fs::write(
            temp.path().join("manifest.toml"),
            MANIFEST.replace("plugin.wasm", "../outside.wasm"),
        )
        .expect("改清单");
        assert!(LoadedPlugin::load(temp.path(), "0.1.0", "0.9.0").is_err());
    }
}
