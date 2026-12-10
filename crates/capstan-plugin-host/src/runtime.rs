//! 插件运行时管理器，把注册表、安全模式、熔断看门狗、事件总线与可注入的 WASM 后端
//! 串成闭环。本模块不依赖 `wasmtime`；WASM 后端实现 [`PluginRuntimeBackend`]，由
//! `capstan-app` 在装配层注入，`capstan-ui` 只面对 [`PluginHostManager`]。

mod backend;
mod manager;
mod manager_media;
mod media;
mod model;
mod sanitize;

pub use backend::{CallError, CallErrorKind, PluginCall, PluginRuntimeBackend};
pub use manager::PluginHostManager;
pub use media::{
    CustomByteStreamReader, OpenedCustomStream, OpenedStream, PluginAudioDecoder,
    PluginAudioStreamInfo, PluginDecodedChunk,
};
pub use model::{
    PluginLyricDocument, PluginLyricLine, PluginLyricWord, PluginPageEntry, PluginRuntimeState,
    PluginSearchGroup, PluginSourceEntry, PluginStatusOverview, PluginSummary, SecretChangeHook,
    StreamFailureHook,
};

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    use capstan_plugin_api::{
        Block, HttpStream, MediaItem, MediaItemId, MediaKind, NavPage, PageRequest, PluginId,
        StreamSpec,
    };

    use super::{
        CallError, CallErrorKind, PluginCall, PluginHostManager, PluginRuntimeBackend,
        PluginRuntimeState,
    };
    use crate::config::PluginConfig;
    use crate::error::HostError;
    use crate::http::HttpLimits;
    use crate::plugin::LoadedPlugin;
    use crate::safe_mode::SafeMode;

    const MANIFEST: &str = r#"
schema_version = 1
id = "com.example.demo"
name = "Demo"
version = "1.0.0"
entrypoint = "plugin.wasm"

[permissions]
media_cdn = true
events = true

[permissions.audio]
source = true

[permissions.ui]
nav = true
settings = true

[permissions.lyrics]
provider = true
"#;

    struct FailingBackend;

    struct UiBackend;

    impl PluginRuntimeBackend for UiBackend {
        fn validate_and_probe(
            &self,
            _plugin: &LoadedPlugin,
            _data_root: &Path,
            _logs_root: &Path,
            _config: &PluginConfig,
            _limits: &HttpLimits,
        ) -> Result<(), CallError> {
            Ok(())
        }

        fn ui_pages(&self, _call: &PluginCall<'_>) -> Result<Vec<NavPage>, CallError> {
            Ok(vec![NavPage {
                id: "home".to_owned(),
                title: "演示".to_owned(),
                icon: Some("music".to_owned()),
            }])
        }

        fn ui_status(
            &self,
            _call: &PluginCall<'_>,
        ) -> Result<capstan_plugin_api::SourceStatus, CallError> {
            Ok(capstan_plugin_api::SourceStatus {
                connected: true,
                supports_auth: true,
                summary: "已登录 DemoUser".to_owned(),
                account_name: Some("DemoUser".to_owned()),
                avatar_url: None,
            })
        }

        fn list_roots(&self, _call: &PluginCall<'_>) -> Result<Vec<MediaItem>, CallError> {
            Ok(vec![MediaItem {
                id: MediaItemId::parse("pl:1").expect("ID"),
                kind: MediaKind::Playlist,
                title: "我喜欢的音乐".to_owned(),
                subtitle: Some("歌单 │ 12 首".to_owned()),
                artist: None,
                album: None,
                duration_ms: None,
                cover_url: None,
                track_no: None,
                disc_no: None,
                year: None,
                format_hint: None,
                bitrate_kbps: None,
                is_live: false,
                extra: std::collections::BTreeMap::new(),
            }])
        }

        fn ui_render(
            &self,
            _call: &PluginCall<'_>,
            request: &PageRequest,
        ) -> Result<Vec<Block>, CallError> {
            Ok(vec![Block::Paragraph {
                text: format!("page={}", request.page_id),
            }])
        }

        fn search(
            &self,
            _call: &PluginCall<'_>,
            query: &str,
            _limit: u32,
        ) -> Result<Vec<MediaItem>, CallError> {
            Ok(vec![MediaItem {
                id: MediaItemId::parse("track-1").expect("ID"),
                kind: MediaKind::Track,
                title: query.to_owned(),
                subtitle: None,
                artist: None,
                album: None,
                duration_ms: None,
                cover_url: None,
                track_no: None,
                disc_no: None,
                year: None,
                format_hint: None,
                bitrate_kbps: None,
                is_live: false,
                extra: std::collections::BTreeMap::new(),
            }])
        }

        fn resolve_stream(
            &self,
            _call: &PluginCall<'_>,
            item_id: &str,
            _prefer_lossless: bool,
        ) -> Result<StreamSpec, CallError> {
            Ok(StreamSpec::Http(HttpStream {
                url: format!("https://example.test/{item_id}.flac"),
                headers: Vec::new(),
                format_hint: Some("flac".to_owned()),
                bitrate_kbps: Some(1411),
                duration_ms: Some(180_000),
                seekable: true,
                is_live: false,
                expires_at_unix: None,
            }))
        }
    }

    impl PluginRuntimeBackend for FailingBackend {
        fn validate_and_probe(
            &self,
            _plugin: &LoadedPlugin,
            _data_root: &Path,
            _logs_root: &Path,
            _config: &PluginConfig,
            _limits: &HttpLimits,
        ) -> Result<(), CallError> {
            Err(CallError::new(CallErrorKind::Trap, "simulated wasm trap"))
        }
    }

    fn seed_plugin(app_dir: &Path) {
        let dir = app_dir.join("plugins").join("com.example.demo");
        fs::create_dir_all(&dir).expect("目录");
        fs::write(dir.join("manifest.toml"), MANIFEST).expect("清单");
        fs::write(dir.join("plugin.wasm"), b"\0asm").expect("入口");
    }

    #[test]
    fn stores_config_under_plugins_data_and_trips_watchdog_on_repeated_failures() {
        let temp = tempfile::tempdir().expect("临时目录");
        seed_plugin(temp.path());
        let manager = PluginHostManager::open(
            temp.path(),
            "0.1.0",
            "0.9.0",
            SafeMode::default(),
            Some(Arc::new(FailingBackend)),
        )
        .expect("管理器");
        let id = PluginId::parse("com.example.demo").expect("ID");
        assert!(
            manager
                .config_path_for(id.as_str())
                .starts_with(temp.path().join("plugins-data"))
        );

        assert!(matches!(
            manager.set_enabled(&id, true),
            Err(HostError::Runtime(_))
        ));
        assert!(matches!(
            manager.set_enabled(&id, true),
            Err(HostError::Runtime(_))
        ));
        assert!(matches!(
            manager.set_enabled(&id, true),
            Err(HostError::CircuitOpen { .. })
        ));
        let rows = manager.list_summaries();
        assert!(matches!(
            rows[0].runtime_state,
            PluginRuntimeState::Tripped { failures: 3, .. }
        ));
        assert!(
            rows[0].enabled,
            "熔断只应打开冷却窗口，不应把插件持久化停用"
        );
    }

    #[test]
    fn enabling_a_plugin_that_failed_to_load_reports_the_load_error() {
        // 目录在、清单与宿主不兼容时，管理器不能把它简化成 NotFound，否则界面只会说「插件不存在」。
        let temp = tempfile::tempdir().expect("临时目录");
        let dir = temp.path().join("plugins").join("com.example.future");
        fs::create_dir_all(&dir).expect("目录");
        fs::write(
            dir.join("manifest.toml"),
            r#"
schema_version = 1
id = "com.example.future"
name = "Future"
version = "1.0.0"
min_capstan_version = "9.0.0"
entrypoint = "plugin.wasm"
"#,
        )
        .expect("清单");
        fs::write(dir.join("plugin.wasm"), b"\0asm").expect("入口");

        let manager =
            PluginHostManager::open(temp.path(), "0.1.0", "0.9.0", SafeMode::default(), None)
                .expect("管理器");
        let id = PluginId::parse("com.example.future").expect("ID");
        match manager.set_enabled(&id, true) {
            Err(HostError::LoadFailed { plugin, reason }) => {
                assert_eq!(plugin, "com.example.future");
                assert!(reason.contains("9.0.0"), "应保留真实原因：{reason}");
            }
            other => panic!("应返回加载失败而非 NotFound：{other:?}"),
        }
    }

    #[test]
    fn business_errors_do_not_trip_the_circuit_breaker() {
        struct NetworkErrorBackend;

        impl PluginRuntimeBackend for NetworkErrorBackend {
            fn validate_and_probe(
                &self,
                _plugin: &LoadedPlugin,
                _data_root: &Path,
                _logs_root: &Path,
                _config: &PluginConfig,
                _limits: &HttpLimits,
            ) -> Result<(), CallError> {
                Ok(())
            }

            fn search(
                &self,
                _call: &PluginCall<'_>,
                _query: &str,
                _limit: u32,
            ) -> Result<Vec<MediaItem>, CallError> {
                Err(CallError::plugin("HTTP 401 Unauthorized"))
            }
        }

        let temp = tempfile::tempdir().expect("临时目录");
        seed_plugin(temp.path());
        let manager = PluginHostManager::open(
            temp.path(),
            "0.1.0",
            "0.9.0",
            SafeMode::default(),
            Some(Arc::new(NetworkErrorBackend)),
        )
        .expect("管理器");

        for _ in 0..5 {
            assert!(manager.search_all("probe", 5).is_empty());
        }
        let rows = manager.list_summaries();
        assert!(
            !matches!(rows[0].runtime_state, PluginRuntimeState::Tripped { .. }),
            "断网/HTTP 401 不应触发熔断：{:?}",
            rows[0].runtime_state
        );
        assert!(rows[0].enabled);
        let overview = manager.status_overview();
        assert_eq!(overview.tripped, 0);
        assert_eq!(overview.enabled, 1);
    }

    #[test]
    fn caches_nav_pages_and_routes_render_search_and_stream_calls() {
        let temp = tempfile::tempdir().expect("临时目录");
        seed_plugin(temp.path());
        let manager = PluginHostManager::open(
            temp.path(),
            "0.1.0",
            "0.9.0",
            SafeMode::default(),
            Some(Arc::new(UiBackend)),
        )
        .expect("管理器");
        manager.refresh_ui_pages().expect("刷新页面");
        let pages = manager.ui_pages();
        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0].page.id, "home");
        assert_eq!(pages[0].plugin_name, "Demo");

        let sources = manager.music_sources();
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].name, "Demo");
        assert_eq!(sources[0].status.summary, "已登录 DemoUser");

        let roots = manager.list_roots("com.example.demo").expect("根目录");
        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0].title, "我喜欢的音乐");

        let single = manager
            .search_plugin("com.example.demo", "夜航", 12)
            .expect("单源搜索");
        assert_eq!(single.len(), 1);
        assert_eq!(single[0].title, "夜航");

        let blocks = manager
            .render_page("com.example.demo", "home", None, None)
            .expect("渲染");
        assert!(matches!(&blocks[0], Block::Paragraph { text } if text == "page=home"));

        let groups = manager.search_all("夜航", 12);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].items[0].title, "夜航");

        let stream = manager
            .resolve_stream("com.example.demo", "track-1", true)
            .expect("解析");
        assert!(matches!(stream, StreamSpec::Http(http) if http.seekable));
    }

    #[test]
    fn safe_mode_blocks_enabling_plugins() {
        let temp = tempfile::tempdir().expect("临时目录");
        seed_plugin(temp.path());
        let manager = PluginHostManager::open(
            temp.path(),
            "0.1.0",
            "0.9.0",
            SafeMode {
                enabled: true,
                reason: Some("测试安全模式".to_owned()),
                auto: false,
            },
            None,
        )
        .expect("管理器");
        let id = PluginId::parse("com.example.demo").expect("ID");
        assert!(matches!(
            manager.set_enabled(&id, true),
            Err(HostError::SafeModeActive(_))
        ));
        assert_eq!(
            manager.list_summaries()[0].runtime_state,
            PluginRuntimeState::SafeModeDisabled
        );
        assert!(manager.has_plugin("com.example.demo"));
        assert!(!manager.is_plugin_enabled("com.example.demo"));
        assert!(manager.seed_music_sources().is_empty());
    }

    #[test]
    fn seed_music_sources_returns_enabled_sources_without_invoking_wasm() {
        let temp = tempfile::tempdir().expect("临时目录");
        seed_plugin(temp.path());
        let manager = PluginHostManager::open(
            temp.path(),
            "0.1.0",
            "0.9.0",
            SafeMode::default(),
            Some(Arc::new(FailingBackend)),
        )
        .expect("管理器");
        assert!(manager.has_plugin("com.example.demo"));
        assert!(manager.is_plugin_enabled("com.example.demo"));
        let seeded = manager.seed_music_sources();
        assert_eq!(seeded.len(), 1);
        assert_eq!(seeded[0].plugin_id, "com.example.demo");
        assert_eq!(seeded[0].name, "Demo");
    }

    #[test]
    fn blocks_ssrf_stream_urls_and_strips_private_cover_urls() {
        struct SsrfBackend;
        impl PluginRuntimeBackend for SsrfBackend {
            fn validate_and_probe(
                &self,
                _plugin: &LoadedPlugin,
                _data_root: &Path,
                _logs_root: &Path,
                _config: &PluginConfig,
                _limits: &HttpLimits,
            ) -> Result<(), CallError> {
                Ok(())
            }

            fn search(
                &self,
                _call: &PluginCall<'_>,
                query: &str,
                _limit: u32,
            ) -> Result<Vec<MediaItem>, CallError> {
                Ok(vec![MediaItem {
                    id: MediaItemId::parse("ssrf-1").expect("ID"),
                    kind: MediaKind::Track,
                    title: query.to_owned(),
                    subtitle: None,
                    artist: None,
                    album: None,
                    duration_ms: None,
                    cover_url: Some("http://127.0.0.1:8080/internal.png".to_owned()),
                    track_no: None,
                    disc_no: None,
                    year: None,
                    format_hint: None,
                    bitrate_kbps: None,
                    is_live: false,
                    extra: std::collections::BTreeMap::new(),
                }])
            }

            fn resolve_stream(
                &self,
                _call: &PluginCall<'_>,
                _item_id: &str,
                _prefer_lossless: bool,
            ) -> Result<StreamSpec, CallError> {
                Ok(StreamSpec::Http(HttpStream {
                    url: "http://169.254.169.254/latest/meta-data/".to_owned(),
                    headers: Vec::new(),
                    format_hint: None,
                    bitrate_kbps: None,
                    duration_ms: None,
                    seekable: true,
                    is_live: false,
                    expires_at_unix: None,
                }))
            }
        }

        let temp = tempfile::tempdir().expect("临时目录");
        seed_plugin(temp.path());
        let manager = PluginHostManager::open(
            temp.path(),
            "0.1.0",
            "0.9.0",
            SafeMode::default(),
            Some(Arc::new(SsrfBackend)),
        )
        .expect("管理器");
        let groups = manager.search_all("probe", 5);
        assert_eq!(groups.len(), 1);
        assert!(
            groups[0].items[0].cover_url.is_none(),
            "回环封面地址必须被脱敏移除"
        );
        assert!(
            manager
                .resolve_stream("com.example.demo", "ssrf-1", true)
                .is_err(),
            "链路本地元数据地址必须被防 SSRF 拦截"
        );
    }

    #[test]
    fn refresh_ui_pages_trips_watchdog_on_ui_status_timeout_but_not_unsupported() {
        struct TimeoutStatusBackend;
        impl PluginRuntimeBackend for TimeoutStatusBackend {
            fn validate_and_probe(
                &self,
                _plugin: &LoadedPlugin,
                _data_root: &Path,
                _logs_root: &Path,
                _config: &PluginConfig,
                _limits: &HttpLimits,
            ) -> Result<(), CallError> {
                Ok(())
            }

            fn ui_status(
                &self,
                _call: &PluginCall<'_>,
            ) -> Result<capstan_plugin_api::SourceStatus, CallError> {
                Err(CallError::new(
                    CallErrorKind::Timeout,
                    "ui_status exceeded budget",
                ))
            }
        }

        struct UnsupportedStatusBackend;
        impl PluginRuntimeBackend for UnsupportedStatusBackend {
            fn validate_and_probe(
                &self,
                _plugin: &LoadedPlugin,
                _data_root: &Path,
                _logs_root: &Path,
                _config: &PluginConfig,
                _limits: &HttpLimits,
            ) -> Result<(), CallError> {
                Ok(())
            }

            fn ui_status(
                &self,
                _call: &PluginCall<'_>,
            ) -> Result<capstan_plugin_api::SourceStatus, CallError> {
                Err(CallError::unsupported("plugin does not export ui_status"))
            }
        }

        let temp_timeout = tempfile::tempdir().expect("临时目录");
        seed_plugin(temp_timeout.path());
        let timeout_manager = PluginHostManager::open(
            temp_timeout.path(),
            "0.1.0",
            "0.9.0",
            SafeMode::default(),
            Some(Arc::new(TimeoutStatusBackend)),
        )
        .expect("管理器");
        for _ in 0..3 {
            timeout_manager.refresh_ui_pages().expect("刷新页面");
        }
        let rows = timeout_manager.list_summaries();
        assert!(
            matches!(
                rows[0].runtime_state,
                PluginRuntimeState::Tripped { failures: 3, .. }
            ),
            "ui_status 连续超时必须计入熔断：{:?}",
            rows[0].runtime_state
        );

        let temp_unsupported = tempfile::tempdir().expect("临时目录");
        seed_plugin(temp_unsupported.path());
        let unsupported_manager = PluginHostManager::open(
            temp_unsupported.path(),
            "0.1.0",
            "0.9.0",
            SafeMode::default(),
            Some(Arc::new(UnsupportedStatusBackend)),
        )
        .expect("管理器");
        for _ in 0..5 {
            unsupported_manager.refresh_ui_pages().expect("刷新页面");
        }
        let rows = unsupported_manager.list_summaries();
        assert!(
            !matches!(rows[0].runtime_state, PluginRuntimeState::Tripped { .. }),
            "未实现 ui_status 不应触发熔断：{:?}",
            rows[0].runtime_state
        );
    }

    #[test]
    fn stream_cache_epoch_advances_on_config_and_lifecycle_changes() {
        let temp = tempfile::tempdir().expect("临时目录");
        seed_plugin(temp.path());
        let manager =
            PluginHostManager::open(temp.path(), "0.1.0", "0.9.0", SafeMode::default(), None)
                .expect("管理器");
        let id = PluginId::parse("com.example.demo").expect("插件 ID");

        let e0 = manager.stream_cache_epoch(id.as_str());
        let (_, config) = manager.load_config(&id).expect("读配置");
        manager.save_config(&id, &config).expect("存配置");
        let e1 = manager.stream_cache_epoch(id.as_str());
        assert!(e1 > e0, "修改插件配置应推进流缓存代次");

        manager.set_enabled(&id, false).expect("停用插件");
        let e2 = manager.stream_cache_epoch(id.as_str());
        assert!(e2 > e1, "停用插件应推进流缓存代次");

        manager.refresh().expect("刷新注册表");
        let e3 = manager.stream_cache_epoch(id.as_str());
        assert!(e3 > e2, "刷新注册表应推进流缓存代次");
    }

    struct RecordingBackend {
        evicted: Arc<Mutex<Vec<String>>>,
    }

    impl PluginRuntimeBackend for RecordingBackend {
        fn validate_and_probe(
            &self,
            _plugin: &LoadedPlugin,
            _data_root: &Path,
            _logs_root: &Path,
            _config: &PluginConfig,
            _limits: &HttpLimits,
        ) -> Result<(), CallError> {
            Ok(())
        }

        fn evict(&self, plugin_id: &str) {
            self.evicted
                .lock()
                .expect("驱逐记录锁")
                .push(plugin_id.to_owned());
        }
    }

    #[test]
    fn media_url_authorization_respects_safe_mode_disable_and_circuit() {
        let temp = tempfile::tempdir().expect("临时目录");
        seed_plugin(temp.path());
        let manager = PluginHostManager::open(
            temp.path(),
            "0.1.0",
            "0.9.0",
            SafeMode::default(),
            Some(Arc::new(UiBackend)),
        )
        .expect("管理器");
        let id = PluginId::parse("com.example.demo").expect("ID");
        let url = "https://cdn.example.test/a.mp3";
        assert!(
            manager.authorize_plugin_media_url(id.as_str(), url).is_ok(),
            "运行中的插件应能授权媒体地址"
        );

        for _ in 0..3 {
            let _ = manager.record_failure(&id, "trap");
        }
        assert!(
            matches!(
                manager.authorize_plugin_media_url(id.as_str(), url),
                Err(HostError::CircuitOpen { .. })
            ),
            "熔断冷却期内必须拒绝媒体地址授权"
        );

        manager.set_enabled(&id, false).expect("停用插件");
        assert!(
            matches!(
                manager.authorize_plugin_media_url(id.as_str(), url),
                Err(HostError::NotFound(_))
            ),
            "停用插件不得继续授权媒体地址"
        );
        assert!(!manager.plugin_allows_private_network(id.as_str()));

        let safe_temp = tempfile::tempdir().expect("临时目录");
        seed_plugin(safe_temp.path());
        let safe_manager = PluginHostManager::open(
            safe_temp.path(),
            "0.1.0",
            "0.9.0",
            SafeMode {
                enabled: true,
                reason: Some("测试安全模式".to_owned()),
                auto: false,
            },
            Some(Arc::new(UiBackend)),
        )
        .expect("管理器");
        assert!(matches!(
            safe_manager.authorize_plugin_media_url(id.as_str(), url),
            Err(HostError::SafeModeActive(_))
        ));
        assert!(!safe_manager.plugin_allows_private_network(id.as_str()));
    }

    #[test]
    fn refresh_evicts_instances_for_removed_or_upgraded_plugins() {
        let temp = tempfile::tempdir().expect("临时目录");
        seed_plugin(temp.path());
        let evicted = Arc::new(Mutex::new(Vec::new()));
        let manager = PluginHostManager::open(
            temp.path(),
            "0.1.0",
            "0.9.0",
            SafeMode::default(),
            Some(Arc::new(RecordingBackend {
                evicted: Arc::clone(&evicted),
            })),
        )
        .expect("管理器");

        manager.refresh().expect("首次刷新");
        assert!(evicted.lock().expect("记录").is_empty(), "未变化不应驱逐");

        let dir = temp.path().join("plugins").join("com.example.demo");
        fs::write(
            dir.join("manifest.toml"),
            MANIFEST.replace("plugin.wasm", "plugin2.wasm"),
        )
        .expect("改清单");
        fs::write(dir.join("plugin2.wasm"), b"\0asm").expect("新入口");
        manager.refresh().expect("升级后刷新");
        assert_eq!(
            evicted.lock().expect("记录").as_slice(),
            ["com.example.demo"],
            "入口文件变化必须驱逐旧实例"
        );

        fs::remove_dir_all(&dir).expect("删除插件目录");
        manager.refresh().expect("卸载后刷新");
        assert_eq!(
            evicted.lock().expect("记录").len(),
            2,
            "插件从注册表消失时必须驱逐"
        );
    }

    #[test]
    fn uninstall_clears_plugin_log_and_evicts_before_removal() {
        let temp = tempfile::tempdir().expect("临时目录");
        seed_plugin(temp.path());
        let evicted = Arc::new(Mutex::new(Vec::new()));
        let manager = PluginHostManager::open(
            temp.path(),
            "0.1.0",
            "0.9.0",
            SafeMode::default(),
            Some(Arc::new(RecordingBackend {
                evicted: Arc::clone(&evicted),
            })),
        )
        .expect("管理器");
        let id = PluginId::parse("com.example.demo").expect("ID");
        let log_path = manager.log_path_for(id.as_str());
        fs::create_dir_all(log_path.parent().expect("日志目录")).expect("建日志目录");
        fs::write(&log_path, b"old log").expect("写日志");

        manager.uninstall(&id, false).expect("卸载");
        assert!(!log_path.exists(), "卸载必须删除 logs/plugins/<id>.log");
        assert_eq!(
            evicted.lock().expect("记录").as_slice(),
            ["com.example.demo"],
            "卸载必须先驱逐驻留实例"
        );
    }

    #[test]
    fn lyrics_providers_hides_tripped_plugins() {
        let temp = tempfile::tempdir().expect("临时目录");
        seed_plugin(temp.path());
        let manager = PluginHostManager::open(
            temp.path(),
            "0.1.0",
            "0.9.0",
            SafeMode::default(),
            Some(Arc::new(UiBackend)),
        )
        .expect("管理器");
        let id = PluginId::parse("com.example.demo").expect("ID");
        assert_eq!(manager.lyrics_providers().len(), 1);
        for _ in 0..3 {
            let _ = manager.record_failure(&id, "trap");
        }
        assert!(
            manager.lyrics_providers().is_empty(),
            "熔断插件不应继续出现在歌词提供者列表"
        );
    }

    struct StubAudioDecoder {
        info: super::PluginAudioStreamInfo,
    }

    impl super::PluginAudioDecoder for StubAudioDecoder {
        fn info(&self) -> &super::PluginAudioStreamInfo {
            &self.info
        }

        fn decode(&mut self, _max_frames: u32) -> Result<super::PluginDecodedChunk, CallError> {
            Ok(super::PluginDecodedChunk {
                frames: 2,
                interleaved_f32: vec![0.1, -0.1, 0.2, -0.2],
                is_eof: true,
            })
        }

        fn seek(&mut self, target_frame: u64) -> Result<u64, CallError> {
            Ok(target_frame)
        }

        fn close(&mut self) {}
    }

    struct DecoderBackend;

    impl PluginRuntimeBackend for DecoderBackend {
        fn validate_and_probe(
            &self,
            _plugin: &LoadedPlugin,
            _data_root: &Path,
            _logs_root: &Path,
            _config: &PluginConfig,
            _limits: &HttpLimits,
        ) -> Result<(), CallError> {
            Ok(())
        }

        fn open_audio_decoder(
            &self,
            _call: &PluginCall<'_>,
            _path: &Path,
        ) -> Result<Box<dyn super::PluginAudioDecoder>, CallError> {
            Ok(Box::new(StubAudioDecoder {
                info: super::PluginAudioStreamInfo {
                    format: "tak".to_owned(),
                    sample_rate: 44_100,
                    channels: 2,
                    bit_depth: Some(16),
                    total_frames: Some(44_100),
                },
            }))
        }
    }

    #[test]
    fn open_audio_decoder_routes_by_format_and_respects_enable_toggle() {
        let temp = tempfile::tempdir().expect("临时目录");
        let dir = temp.path().join("plugins").join("community.tak");
        fs::create_dir_all(&dir).expect("建插件目录");
        fs::write(
            dir.join("manifest.toml"),
            r#"
schema_version = 1
id = "community.tak"
name = "TAK Decoder"
version = "0.1.0"
api_version = "0.3.0"
entrypoint = "plugin.wasm"

[permissions.audio]
decoder = true

[contributions]
decoder_formats = ["tak"]
"#,
        )
        .expect("写清单");
        fs::write(dir.join("plugin.wasm"), b"\0asm").expect("写占位 wasm");

        let manager = PluginHostManager::open(
            temp.path(),
            "0.3.0",
            "0.10.0",
            SafeMode::default(),
            Some(Arc::new(DecoderBackend)),
        )
        .expect("管理器");
        let id = PluginId::parse("community.tak").expect("ID");
        let media = temp.path().join("song.tak");
        fs::write(&media, b"tBaK").expect("写媒体");

        let mut decoder = manager
            .open_audio_decoder(&media, "TAK")
            .expect("打开成功")
            .expect("应匹配到 TAK 插件");
        assert_eq!(decoder.info().sample_rate, 44_100);
        let chunk = decoder.decode(1024).expect("解码成功");
        assert_eq!(chunk.frames, 2);
        assert!(chunk.is_eof);
        assert_eq!(decoder.seek(123).expect("跳转"), 123);

        manager.set_enabled(&id, false).expect("停用插件");
        assert!(
            manager
                .open_audio_decoder(&media, "tak")
                .expect("停用后不报错")
                .is_none(),
            "停用后不应再命中解码插件"
        );
    }
}
