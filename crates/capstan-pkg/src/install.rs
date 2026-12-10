//! 主题包与插件包安装。从仓库链接或包直链下载 ZIP，经统一的安全解压与验收后原子
//! 替换到用户数据目录；网络层只在这里使用阻塞 `reqwest`，调用方应放到后台线程。
//! 更新时旧目录先改名为带唯一后缀的 `.bak-*` 目录，提交成功后再删备份，失败则恢复，
//! 不会丢失已安装内容；远程包版本低于已安装版本时直接拒绝降级。
//!
//! 具体职责拆分到子模块，`download` 负责下载与校验，`theme` 与 `plugin` 负责两类包的
//! 暂存与提交，`check` 负责更新检查与降级拒绝，`common` 提供共享的临时命名工具。

mod check;
mod common;
mod download;
mod plugin;
mod theme;

pub use check::{PluginUpdateCheck, check_and_prepare_plugin_update};
pub use download::{MAX_PLUGIN_DOWNLOAD_BYTES, MAX_THEME_DOWNLOAD_BYTES, download};
pub use plugin::{
    InstalledPlugin, PendingPluginInstall, commit_prepared_plugin, install_plugin_from_link,
    install_plugin_from_path, prepare_plugin_from_link, prepare_plugin_from_path,
    prepare_plugin_from_release_api,
};
pub use theme::{
    InstalledTheme, install_theme_from_link, install_theme_from_path, install_themes_from_link,
};

#[cfg(test)]
use check::finalize_plugin_update_check;
#[cfg(test)]
use download::{download_checked, expected_sha256_for_release};
#[cfg(test)]
use plugin::{inspect_existing_plugin, install_single_plugin_from_tree};
#[cfg(test)]
use theme::{install_dir, install_themes_from_extracted_tree};

#[cfg(test)]
mod tests {
    use std::fs;

    use super::{
        MAX_THEME_DOWNLOAD_BYTES, PluginUpdateCheck, download, inspect_existing_plugin,
        install_plugin_from_path, install_theme_from_path,
    };
    use crate::error::PkgError;
    use crate::source::SourceRecord;
    use capstan_plugin_api::{PermissionSet, PermissionSpec};

    #[test]
    fn permission_delta_survives_an_incompatible_old_manifest() {
        let temp = tempfile::tempdir().expect("临时目录");
        let dir = temp.path().join("com.example.old");
        fs::create_dir_all(&dir).expect("目录");
        fs::write(
            dir.join("manifest.toml"),
            r#"
schema_version = 1
id = "com.example.old"
name = "Old"
version = "1.0.0"
min_capstan_version = "9.0.0"
entrypoint = "plugin.wasm"

[permissions]
storage = true
"#,
        )
        .expect("清单");
        let new_permissions = PermissionSet::from_spec(&PermissionSpec {
            storage: true,
            secrets: true,
            ..PermissionSpec::default()
        })
        .expect("新权限");
        let (version, delta) = inspect_existing_plugin(&dir, &new_permissions);
        assert_eq!(version.as_deref(), Some("1.0.0"));
        assert!(
            delta.is_some_and(|delta| delta.requires_confirmation()),
            "旧清单宿主版本不兼容也必须能算出新增权限"
        );
    }

    const THEME: &str = r##"
schema_version = 1
id = "test.local"
name = "Local"
version = "1.0.0"

[palettes.light]
signal = "#335eea"
"##;

    const PLUGIN: &str = r#"
schema_version = 1
id = "com.example.test"
name = "Test Plugin"
version = "1.0.0"
api_version = "0.1.0"
entrypoint = "plugin.wasm"

[permissions]
network = ["api.example.com"]
storage = true
"#;

    #[test]
    fn installs_and_upgrades_a_plugin_directory_with_permission_metadata() {
        let temp = tempfile::tempdir().expect("临时目录");
        let source = temp.path().join("my-plugin");
        fs::create_dir_all(&source).expect("建源目录");
        fs::write(source.join("manifest.toml"), PLUGIN).expect("写清单");
        fs::write(source.join("plugin.wasm"), b"\0asm").expect("写入口");
        let plugins = temp.path().join("plugins");

        let installed =
            install_plugin_from_path(source.to_str().expect("路径"), &plugins, "0.1.0", "0.9.0")
                .expect("插件应能安装");
        assert_eq!(installed.id, "com.example.test");
        assert_eq!(installed.name, "Test Plugin");
        assert!(installed.permissions.allows_host("api.example.com"));
        assert!(installed.path.join("source.json").is_file());
        let record = SourceRecord::load(&installed.path)
            .expect("读取来源")
            .expect("应有 source.json");
        assert_eq!(record.kind, crate::url::PackageKind::Plugin);
        assert!(
            record
                .permissions
                .iter()
                .any(|p| p == "network(*.api.example.com)" || p.contains("network"))
        );

        fs::write(
            source.join("manifest.toml"),
            PLUGIN.replace("version = \"1.0.0\"", "version = \"1.1.0\""),
        )
        .expect("改版本");
        let updated =
            install_plugin_from_path(source.to_str().expect("路径"), &plugins, "0.1.0", "0.9.0")
                .expect("重复安装应视为升级");
        assert_eq!(updated.version, "1.1.0");
        assert!(!plugins.join(".com.example.test.bak").exists());
    }

    #[test]
    fn rejects_a_bad_scheme_without_panicking() {
        let temp = tempfile::tempdir().expect("临时目录");
        let error = download(
            "not-a-url",
            &temp.path().join("x.zip"),
            MAX_THEME_DOWNLOAD_BYTES,
        )
        .expect_err("非法 URL 必须报错");
        assert!(matches!(error, PkgError::Network(_)), "{error}");
    }

    #[test]
    fn installs_and_updates_a_local_directory() {
        let temp = tempfile::tempdir().expect("临时目录");
        let source = temp.path().join("my-theme");
        fs::create_dir_all(&source).expect("建源目录");
        fs::write(source.join("theme.toml"), THEME).expect("写清单");
        fs::create_dir_all(source.join("assets")).expect("建资产目录");
        fs::write(source.join("assets/bg.png"), b"png").expect("写资产");
        let themes = temp.path().join("themes");

        let installed = install_theme_from_path(source.to_str().expect("路径"), &themes)
            .expect("本地目录应能安装");
        assert_eq!(installed.id, "test.local");
        assert!(installed.path.join("theme.toml").is_file());
        assert!(
            installed.path.join("assets/bg.png").is_file(),
            "嵌套资产目录必须原样复制"
        );
        let record = SourceRecord::load(&installed.path)
            .expect("读取来源")
            .expect("应有 source.json");
        assert_eq!(record.provider, crate::url::Provider::Local);

        fs::write(
            source.join("theme.toml"),
            THEME.replace("version = \"1.0.0\"", "version = \"1.1.0\""),
        )
        .expect("改版本");
        let updated = install_theme_from_path(source.to_str().expect("路径"), &themes)
            .expect("重复安装应视为升级");
        assert_eq!(updated.version, "1.1.0");
        assert!(updated.path.join("theme.toml").is_file());
        assert!(
            !themes.join(".test.local.bak").exists(),
            "升级成功后备份目录不能残留"
        );
    }

    fn build_plugin_zip_bytes(manifest: &str) -> Vec<u8> {
        use std::io::{Cursor, Write};
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut cursor);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            writer
                .start_file("manifest.toml", options)
                .expect("manifest");
            writer.write_all(manifest.as_bytes()).expect("write");
            writer.start_file("plugin.wasm", options).expect("wasm");
            writer.write_all(b"\0asm").expect("write");
            writer.finish().expect("finish");
        }
        cursor.into_inner()
    }

    #[tokio::test]
    async fn release_api_downloads_verifies_sha256sums_and_computes_upgrade_permission_delta() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let v1_bytes = build_plugin_zip_bytes(PLUGIN);
        let v1_sha = crate::digest::sha256_bytes(&v1_bytes);
        let v1_sums = format!("{v1_sha}  demo.capstan-pkg\n");

        let release_v1 = serde_json::json!({
            "tag_name": "v1.0.0",
            "assets": [
                {
                    "name": "demo.capstan-pkg",
                    "browser_download_url": format!("{}/downloads/v1/demo.capstan-pkg", server.uri()),
                },
                {
                    "name": "SHA256SUMS",
                    "browser_download_url": format!("{}/downloads/v1/SHA256SUMS", server.uri()),
                }
            ]
        });

        Mock::given(method("GET"))
            .and(path("/api/v1/release"))
            .respond_with(ResponseTemplate::new(200).set_body_json(release_v1))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/downloads/v1/demo.capstan-pkg"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(v1_bytes))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/downloads/v1/SHA256SUMS"))
            .respond_with(ResponseTemplate::new(200).set_body_string(v1_sums))
            .mount(&server)
            .await;

        let temp = tempfile::tempdir().expect("临时目录");
        let plugins = temp.path().join("plugins");
        let api_v1 = format!("{}/api/v1/release", server.uri());
        let plugins_for_v1 = plugins.clone();
        let pending_v1 = tokio::task::spawn_blocking(move || {
            super::prepare_plugin_from_release_api(
                "https://github.com/example/demo",
                &api_v1,
                crate::url::Provider::GitHub,
                None,
                &plugins_for_v1,
                "0.1.0",
                "0.9.0",
            )
        })
        .await
        .expect("join")
        .expect("v1 应通过 SHA256SUMS 校验并暂存");
        assert!(pending_v1.sha256_verified);
        assert!(!pending_v1.is_upgrade());
        super::commit_prepared_plugin(pending_v1, &plugins).expect("提交 v1");

        // v2 新增 secrets 与新域名，必须触发 permission_delta.requires_confirmation()
        let plugin_v2 = r#"
schema_version = 1
id = "com.example.test"
name = "Test Plugin"
version = "1.1.0"
api_version = "0.1.0"
entrypoint = "plugin.wasm"

[permissions]
network = ["api.example.com", "cdn.example.com"]
storage = true
secrets = true
"#;
        let v2_bytes = build_plugin_zip_bytes(plugin_v2);
        let release_v2 = serde_json::json!({
            "tag_name": "v1.1.0",
            "assets": [
                {
                    "name": "demo.capstan-pkg",
                    "browser_download_url": format!("{}/downloads/v2/demo.capstan-pkg", server.uri()),
                }
            ]
        });
        Mock::given(method("GET"))
            .and(path("/api/v2/release"))
            .respond_with(ResponseTemplate::new(200).set_body_json(release_v2))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/downloads/v2/demo.capstan-pkg"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(v2_bytes))
            .mount(&server)
            .await;

        let api_v2 = format!("{}/api/v2/release", server.uri());
        let plugins_for_v2 = plugins.clone();
        let pending_v2 = tokio::task::spawn_blocking(move || {
            super::prepare_plugin_from_release_api(
                "https://github.com/example/demo",
                &api_v2,
                crate::url::Provider::GitHub,
                None,
                &plugins_for_v2,
                "0.1.0",
                "0.9.0",
            )
        })
        .await
        .expect("join")
        .expect("v2 暂存");
        assert_eq!(pending_v2.existing_version.as_deref(), Some("1.0.0"));
        assert!(pending_v2.requires_permission_reconfirm());
        // 模拟用户取消确认，Drop 必须清理暂存目录。
        let staged_dir = pending_v2.staged.staging_dir.clone();
        drop(pending_v2);
        assert!(!staged_dir.exists(), "取消确认卡后必须自动清理暂存目录");
    }

    #[tokio::test]
    async fn release_api_rejects_sha256_mismatch_and_missing_pkg_asset() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let bytes = build_plugin_zip_bytes(PLUGIN);
        let bad_sums = format!("{}  demo.capstan-pkg\n", "0".repeat(64));
        let release_bad = serde_json::json!({
            "tag_name": "v1.0.0",
            "assets": [
                {
                    "name": "demo.capstan-pkg",
                    "browser_download_url": format!("{}/bad/demo.capstan-pkg", server.uri()),
                },
                {
                    "name": "SHA256SUMS",
                    "browser_download_url": format!("{}/bad/SHA256SUMS", server.uri()),
                }
            ]
        });
        let release_empty = serde_json::json!({
            "tag_name": "v1.0.0",
            "assets": []
        });
        Mock::given(method("GET"))
            .and(path("/api/bad"))
            .respond_with(ResponseTemplate::new(200).set_body_json(release_bad))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/bad/demo.capstan-pkg"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/bad/SHA256SUMS"))
            .respond_with(ResponseTemplate::new(200).set_body_string(bad_sums))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/empty"))
            .respond_with(ResponseTemplate::new(200).set_body_json(release_empty))
            .mount(&server)
            .await;

        let temp = tempfile::tempdir().expect("临时目录");
        let plugins = temp.path().join("plugins");

        let api_bad = format!("{}/api/bad", server.uri());
        let p1 = plugins.clone();
        let mismatch = tokio::task::spawn_blocking(move || {
            super::prepare_plugin_from_release_api(
                "https://github.com/example/demo",
                &api_bad,
                crate::url::Provider::GitHub,
                None,
                &p1,
                "0.1.0",
                "0.9.0",
            )
        })
        .await
        .expect("join")
        .expect_err("摘要不匹配必须拒绝");
        assert!(matches!(mismatch, PkgError::DigestMismatch { .. }));

        let api_empty = format!("{}/api/empty", server.uri());
        let missing = tokio::task::spawn_blocking(move || {
            super::prepare_plugin_from_release_api(
                "https://github.com/example/demo",
                &api_empty,
                crate::url::Provider::GitHub,
                None,
                &plugins,
                "0.1.0",
                "0.9.0",
            )
        })
        .await
        .expect("join")
        .expect_err("缺预编译资产必须拒绝");
        assert!(
            missing.to_string().contains(".capstan-pkg"),
            "报错应明确提示缺少预编译 .capstan-pkg：{missing}"
        );
    }

    #[test]
    fn plugin_update_check_rejects_downgrade_but_allows_same_version_repackaging() {
        let temp = tempfile::tempdir().expect("临时目录");
        let source = temp.path().join("plugin");
        fs::create_dir_all(&source).expect("源目录");
        fs::write(source.join("manifest.toml"), PLUGIN).expect("清单");
        fs::write(source.join("plugin.wasm"), b"\0asm").expect("入口");
        let plugins = temp.path().join("plugins");

        let pending =
            super::prepare_plugin_from_path(&source.to_string_lossy(), &plugins, "0.1.0", "0.9.0")
                .expect("暂存插件");
        let staging_dir = pending.staged.staging_dir.clone();
        let newer_installed = SourceRecord {
            schema_version: 1,
            package_id: "com.example.test".to_owned(),
            kind: crate::url::PackageKind::Plugin,
            repo_url: "https://github.com/example/demo".to_owned(),
            provider: crate::url::Provider::GitHub,
            ref_spec: None,
            subpath: None,
            version: "2.0.0".to_owned(),
            sha256: "0".repeat(64),
            installed_at_unix: 0,
            permissions: Vec::new(),
        };
        let error = super::finalize_plugin_update_check(
            &newer_installed,
            Some("com.example.test"),
            pending,
        )
        .expect_err("已安装 2.0.0 时不得降级到 1.0.0");
        assert!(matches!(error, PkgError::Downgrade { .. }), "{error}");
        assert!(!staging_dir.exists(), "拒绝降级后必须清理暂存目录");

        // 同版本重新发布（摘要不同）应允许更新。
        let pending =
            super::prepare_plugin_from_path(&source.to_string_lossy(), &plugins, "0.1.0", "0.9.0")
                .expect("暂存插件");
        let same_version = SourceRecord {
            version: "1.0.0".to_owned(),
            ..newer_installed
        };
        let check =
            super::finalize_plugin_update_check(&same_version, Some("com.example.test"), pending)
                .expect("同版本重新发布应允许更新");
        assert!(matches!(check, PluginUpdateCheck::Available(_)));
    }

    #[test]
    fn theme_update_rejects_downgrade_and_keeps_installed_version() {
        let temp = tempfile::tempdir().expect("临时目录");
        let source = temp.path().join("theme");
        fs::create_dir_all(&source).expect("源目录");
        fs::write(source.join("theme.toml"), THEME).expect("清单");
        let themes = temp.path().join("themes");

        let installed = super::install_dir(
            &source,
            &themes,
            crate::url::Provider::GitHub,
            "https://github.com/owner/themes",
            None,
            None,
        )
        .expect("首次安装");
        assert_eq!(installed.version, "1.0.0");

        fs::write(
            source.join("theme.toml"),
            THEME.replace("version = \"1.0.0\"", "version = \"0.9.0\""),
        )
        .expect("降级清单");
        let error = super::install_dir(
            &source,
            &themes,
            crate::url::Provider::GitHub,
            "https://github.com/owner/themes",
            None,
            None,
        )
        .expect_err("远端降级必须拒绝");
        assert!(matches!(error, PkgError::Downgrade { .. }), "{error}");
        let record = SourceRecord::load(&themes.join("test.local"))
            .expect("读取来源")
            .expect("应保留 source.json");
        assert_eq!(record.version, "1.0.0", "拒绝后已安装版本保持不变");
        assert!(
            fs::read_dir(&themes)
                .expect("主题目录")
                .flatten()
                .all(|entry| !entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".test.local.bak")),
            "拒绝降级后不能残留备份目录"
        );

        // 本地导入是用户显式覆盖，允许安装低版本。
        super::install_dir(
            &source,
            &themes,
            crate::url::Provider::Local,
            "local",
            None,
            None,
        )
        .expect("本地覆盖不受降级检查限制");
    }

    #[tokio::test]
    async fn checksum_mismatch_aborts_and_removes_the_download() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/theme.capstan-theme"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(build_plugin_zip_bytes(PLUGIN)))
            .mount(&server)
            .await;

        let temp = tempfile::tempdir().expect("临时目录");
        let dest = temp.path().join("theme.capstan-theme");
        let url = format!("{}/theme.capstan-theme", server.uri());
        let dest_for_task = dest.clone();
        let error = tokio::task::spawn_blocking(move || {
            super::download_checked(
                &url,
                Some(&"0".repeat(64)),
                &dest_for_task,
                MAX_THEME_DOWNLOAD_BYTES,
            )
        })
        .await
        .expect("join")
        .expect_err("摘要不匹配必须中止");
        assert!(matches!(error, PkgError::DigestMismatch { .. }), "{error}");
        assert!(!dest.exists(), "摘要不匹配时必须删除下载文件");
    }

    #[tokio::test]
    async fn checksum_file_failure_is_fatal_instead_of_silently_skipping_verification() {
        use wiremock::MockServer;

        let server = MockServer::start().await;
        let assets = crate::release::ReleaseAssets {
            tag: Some("v1.0.0".to_owned()),
            asset_name: "theme.capstan-theme".to_owned(),
            download_url: format!("{}/theme.capstan-theme", server.uri()),
            checksum_url: Some(format!("{}/missing/SHA256SUMS", server.uri())),
        };
        let error =
            tokio::task::spawn_blocking(move || super::expected_sha256_for_release(&assets))
                .await
                .expect("join")
                .expect_err("校验文件取不到时必须报错而不是静默跳过");
        assert!(matches!(error, PkgError::Network(_)), "{error}");
    }

    #[test]
    fn a_repo_without_an_index_falls_back_to_single_plugin_install() {
        // 独立插件仓库的归档里没有 `capstan-repo.toml`，必须按文档退回单插件安装。
        let temp = tempfile::tempdir().expect("临时目录");
        let tree = temp.path().join("repo");
        let root = tree.join("demo-plugin-main");
        fs::create_dir_all(&root).expect("包根");
        fs::write(
            root.join("manifest.toml"),
            PLUGIN.replace("com.example.test", "com.example.repo"),
        )
        .expect("清单");
        fs::write(root.join("plugin.wasm"), b"\0asm").expect("入口");
        let plugins = temp.path().join("plugins");
        let repo = crate::url::RepoRef {
            provider: crate::url::Provider::GitHub,
            host: "github.com".to_owned(),
            repo: "owner/demo".to_owned(),
            git_ref: Some("main".to_owned()),
            subpath: None,
            release_tag: None,
        };

        let installed = super::install_single_plugin_from_tree(
            &tree,
            &plugins,
            &repo,
            "https://github.com/owner/demo",
            Some("main".to_owned()),
            "0.1.0",
            "0.9.0",
        )
        .expect("无索引时应按单插件安装");
        assert_eq!(installed.id, "com.example.repo");
        let record = SourceRecord::load(&installed.path)
            .expect("读取来源")
            .expect("应有 source.json");
        assert_eq!(record.repo_url, "https://github.com/owner/demo");
        assert_eq!(record.ref_spec.as_deref(), Some("main"));
    }

    #[test]
    fn local_plugin_repo_directory_uses_dist_archive_and_ignores_target_dir() {
        let manifest = r#"
schema_version = 1
id = "com.example.demo"
name = "Demo"
version = "1.0.0"
api_version = "0.1.0"
entrypoint = "plugin.wasm"
"#;
        let temp = tempfile::tempdir().expect("临时目录");
        let repo = temp.path().join("capstan-plugin-demo");
        let dist = repo.join("dist");
        let target = repo.join("target");
        fs::create_dir_all(&dist).expect("dist");
        fs::create_dir_all(&target).expect("target");
        fs::write(repo.join("Cargo.toml"), "[package]\nname=\"demo\"\n").expect("Cargo.toml");
        fs::write(repo.join("manifest.toml"), manifest).expect("manifest");
        // 放一个占空间的伪构建产物，验证不会误触发包体积上限。
        fs::write(target.join("huge.bin"), vec![0u8; 1024 * 1024]).expect("target");
        let pkg_path = dist.join("demo-v1.0.0.capstan-pkg");
        {
            let file = fs::File::create(&pkg_path).expect("zip");
            let mut zip = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default();
            zip.start_file("manifest.toml", opts).expect("start");
            std::io::Write::write_all(&mut zip, manifest.as_bytes()).expect("write");
            zip.start_file("plugin.wasm", opts).expect("start wasm");
            std::io::Write::write_all(&mut zip, b"\0asm\x01\0\0\0").expect("write wasm");
            zip.finish().expect("finish");
        }

        let plugins = temp.path().join("plugins");
        let pending =
            super::prepare_plugin_from_path(&repo.to_string_lossy(), &plugins, "0.1.0", "0.9.0")
                .expect("选择带 dist/*.capstan-pkg 的插件仓库目录应直接解析成功");
        assert_eq!(pending.id, "com.example.demo");
        assert_eq!(pending.version, "1.0.0");
    }

    #[test]
    fn plugin_update_check_rejects_mismatched_package_id_and_cleans_staging() {
        let temp = tempfile::tempdir().expect("临时目录");
        let source = temp.path().join("other-plugin");
        fs::create_dir_all(&source).expect("源目录");
        fs::write(
            source.join("manifest.toml"),
            PLUGIN
                .replace("com.example.test", "com.example.hijacked")
                .replace("version = \"1.0.0\"", "version = \"2.0.0\""),
        )
        .expect("清单");
        fs::write(source.join("plugin.wasm"), b"\0asm").expect("入口");

        let plugins = temp.path().join("plugins");
        let pending =
            super::prepare_plugin_from_path(&source.to_string_lossy(), &plugins, "0.1.0", "0.9.0")
                .expect("应能暂存远端包");
        let staging_dir = pending.staged.staging_dir.clone();
        assert!(staging_dir.exists());

        let record = SourceRecord {
            schema_version: 1,
            package_id: "com.example.original".to_owned(),
            kind: crate::url::PackageKind::Plugin,
            repo_url: "https://github.com/example/original".to_owned(),
            provider: crate::url::Provider::GitHub,
            ref_spec: None,
            subpath: None,
            version: "1.0.0".to_owned(),
            sha256: "0".repeat(64),
            installed_at_unix: 0,
            permissions: Vec::new(),
        };

        let error =
            super::finalize_plugin_update_check(&record, Some("com.example.original"), pending)
                .expect_err("远端更新包 ID 与当前插件不一致时必须拒绝");
        assert!(matches!(
            error,
            PkgError::PackageIdMismatch {
                ref expected,
                ref actual
            } if expected == "com.example.original" && actual == "com.example.hijacked"
        ));
        assert!(
            !staging_dir.exists(),
            "拒绝更新后必须通过 Drop 自动清理暂存目录"
        );
    }

    #[test]
    fn install_themes_from_indexed_repo_respects_subpath() {
        let temp = tempfile::tempdir().expect("临时目录");
        let extracted = temp.path().join("extracted");
        let repo_root = extracted.join("themes-repo-main");
        let alpha = repo_root.join("themes").join("alpha");
        let beta = repo_root.join("themes").join("beta");
        let unlisted = repo_root.join("themes").join("unlisted");
        fs::create_dir_all(&alpha).expect("alpha");
        fs::create_dir_all(&beta).expect("beta");
        fs::create_dir_all(&unlisted).expect("unlisted");

        fs::write(
            repo_root.join("capstan-repo.toml"),
            r#"
schema_version = 1

[[packages]]
id = "test.alpha"
kind = "theme"
path = "themes/alpha"

[[packages]]
id = "test.beta"
kind = "theme"
path = "themes/beta"
"#,
        )
        .expect("写索引");
        fs::write(
            alpha.join("theme.toml"),
            THEME.replace("test.local", "test.alpha"),
        )
        .expect("alpha");
        fs::write(
            beta.join("theme.toml"),
            THEME.replace("test.local", "test.beta"),
        )
        .expect("beta");
        fs::write(
            unlisted.join("theme.toml"),
            THEME.replace("test.local", "test.unlisted"),
        )
        .expect("unlisted");

        let make_repo = |subpath: Option<&str>| crate::url::RepoRef {
            provider: crate::url::Provider::GitHub,
            host: "github.com".to_owned(),
            repo: "owner/themes-repo".to_owned(),
            git_ref: Some("main".to_owned()),
            subpath: subpath.map(str::to_owned),
            release_tag: None,
        };

        // 指定子目录时，即使存在 capstan-repo.toml 也只安装该子目录主题。
        let only_alpha_dir = temp.path().join("themes-alpha");
        let installed_alpha = super::install_themes_from_extracted_tree(
            &extracted,
            &make_repo(Some("themes/alpha")),
            "https://github.com/owner/themes-repo/tree/main/themes/alpha",
            &only_alpha_dir,
        )
        .expect("应仅安装指定子目录主题");
        let ids: Vec<&str> = installed_alpha.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["test.alpha"]);

        // 子目录未列入索引但本身是合法主题目录时，回退单包安装。
        let unlisted_dir = temp.path().join("themes-unlisted");
        let installed_unlisted = super::install_themes_from_extracted_tree(
            &extracted,
            &make_repo(Some("themes/unlisted")),
            "https://github.com/owner/themes-repo/tree/main/themes/unlisted",
            &unlisted_dir,
        )
        .expect("未列入索引的合法子目录应回退单包安装");
        let ids: Vec<&str> = installed_unlisted.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["test.unlisted"]);

        // 子目录不存在时直接报错，不得静默安装全仓主题。
        let missing_dir = temp.path().join("themes-missing");
        assert!(
            super::install_themes_from_extracted_tree(
                &extracted,
                &make_repo(Some("themes/missing")),
                "https://github.com/owner/themes-repo/tree/main/themes/missing",
                &missing_dir,
            )
            .is_err()
        );

        // 未指定子目录时保持安装索引内全部主题。
        let all_dir = temp.path().join("themes-all");
        let installed_all = super::install_themes_from_extracted_tree(
            &extracted,
            &make_repo(None),
            "https://github.com/owner/themes-repo",
            &all_dir,
        )
        .expect("无子目录时应安装索引全部主题");
        let mut all_ids: Vec<&str> = installed_all.iter().map(|t| t.id.as_str()).collect();
        all_ids.sort_unstable();
        assert_eq!(all_ids, ["test.alpha", "test.beta"]);
    }
}
