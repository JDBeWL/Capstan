//! WASM 插件运行时边界，提供 Component Model 编译与校验、完整 WIT 绑定调用以及
//! epoch 超时中断。所有实例共享一个 epoch ticker，实例化与每次导出调用前都会设置
//! deadline，死循环或长时间占用会被 trap，不会卡住 UI 或音频线程。本 crate 不依赖 GPUI。
//!
//! 本文件只作为门面，包含模块声明、跨模块共用的导入与别名以及 `pub use`。

use std::collections::HashMap;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use capstan_plugin_host::{
    CallError, CallErrorKind, CustomByteStreamReader, HttpLimits, HttpProxy, KeyringVault,
    LoadedPlugin, OpenedCustomStream, OpenedStream, PermissionGate, PluginAudioDecoder, PluginCall,
    PluginConfig, PluginLyricDocument, PluginLyricLine, PluginLyricWord, PluginRuntimeBackend,
    PluginStorage, SecretVault, StreamFailureHook,
};
use wasmtime::component::{Component, HasSelf, Linker};
use wasmtime::{Cache, CacheConfig, Config, Engine, Module, Store};

use capstan_plugin_api::{
    Block, Card, CardAction, HlsStream, HttpStream, MediaItem as ApiItem, MediaKind as ApiKind,
    NavPage as ApiNavPage, SourceStatus as ApiSourceStatus, StreamSpec as ApiStream, Tab,
};

mod backend;
mod bindings;
mod cache;
mod convert;
mod decoder_v3;
mod epoch;
mod imports;
mod instance;
mod runtime;
mod stream;

pub use backend::WasmRuntimeBackend;
pub use decoder_v3::WasmDecoderSession;
pub use imports::HostState;
pub use instance::PluginInstance;
pub use runtime::{PluginRuntime, RuntimeConfig, RuntimeError};

use backend::*;
use cache::*;
use convert::*;
use decoder_v3::DecoderHostState;
use epoch::*;
use instance::*;
use runtime::*;
use stream::*;

use bindings::Plugin as PluginBindings;
use bindings::capstan::plugin::types::{
    MediaItem as WitItem, MediaKind as WitKind, Page as WitPage, QualityPreference as WitQuality,
    StreamSpec as WitStream,
};
use bindings::exports::capstan::plugin::audio_decoder::{DecodedChunk, ProbeInfo};
use bindings::exports::capstan::plugin::dsp::{
    Parameter as DspParameter, ProcessorInfo as DspProcessorInfo,
};
use bindings::exports::capstan::plugin::events::HostEvent as WitHostEvent;
use bindings::exports::capstan::plugin::lyrics_provider::LyricDocument;
use bindings::exports::capstan::plugin::metadata_provider::{Cover, TagCompletion};
use bindings::exports::capstan::plugin::ui_contribution::{
    Block as WitBlock, BlockKind as WitBlockKind, NavPage, PageRequest as WitPageRequest,
    SourceStatus as WitSourceStatus,
};
use bindings::{
    decoder_bindings, decoder_v3_bindings, dsp_bindings, events_bindings, lyrics_bindings,
    media_bindings, metadata_bindings, ui_bindings,
};

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::time::Duration;

    use capstan_plugin_api::{PermissionSet, PermissionSpec, PluginManifest, SettingValue};
    use capstan_plugin_host::{
        HttpLimits, HttpProxy, MemoryVault, PermissionGate, PluginConfig, PluginStorage,
    };
    use wit_parser::ManglingAndAbi;

    use crate::bindings::capstan::plugin::host_log::Host as LogHost;
    use crate::bindings::capstan::plugin::host_secrets::Host as SecretsHost;
    use crate::bindings::capstan::plugin::host_settings::Host as SettingsHost;
    use crate::bindings::capstan::plugin::host_storage::Host as StorageHost;

    use super::{
        HostState, MAX_RETURNED_ITEMS, PluginRuntime, RuntimeConfig, RuntimeError,
        ensure_returned_items, sniff_image_mime,
    };

    fn runtime(timeout_ms: u64) -> PluginRuntime {
        PluginRuntime::new(&RuntimeConfig {
            timeout: Duration::from_millis(timeout_ms),
            max_bytes: 1024 * 1024,
        })
        .expect("运行时")
    }

    #[test]
    fn epoch_ticker_stays_parked_while_no_plugin_is_running() {
        let runtime = runtime(50);
        // 没有任何调用时 ticker 必须完全挂起，不能每 5ms 空转一次。
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(runtime.epoch_ticks(), 0, "空闲时 epoch ticker 不应推进");

        let error = runtime
            .probe_core(b"(module (func (export \"run\") (loop br 0)))")
            .expect_err("死循环必须被 epoch 中断");
        assert!(matches!(error, RuntimeError::Timeout(_)), "{error}");
        assert!(
            runtime.epoch_ticks() > 0,
            "有调用执行时 ticker 必须推进 epoch"
        );

        // 调用结束后 ticker 重新挂起。先等最后一轮 tick 落定，再确认计数不再变化。
        std::thread::sleep(Duration::from_millis(60));
        let settled = runtime.epoch_ticks();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(
            runtime.epoch_ticks(),
            settled,
            "调用结束后 ticker 必须重新阻塞，而不是继续空转"
        );
    }

    #[test]
    fn unusable_cache_directory_degrades_to_no_cache() {
        let temp = tempfile::tempdir().expect("临时目录");
        // 父路径是普通文件时无法创建缓存目录，必须降级为不缓存而不是让运行时启动失败。
        let blocker = temp.path().join("blocker");
        std::fs::write(&blocker, b"not a directory").expect("写占位文件");
        let cache_dir = blocker.join("wasmtime-cache");
        let mut config = wasmtime::Config::new();
        assert!(
            !super::enable_compilation_cache(&mut config, &cache_dir),
            "不可用的缓存目录应返回 false"
        );
        assert!(
            wasmtime::Engine::new(&config).is_ok(),
            "缓存降级后引擎仍必须可用"
        );
    }

    #[test]
    fn interrupts_an_infinite_loop_without_hanging_the_host() {
        let runtime = runtime(50);
        let error = runtime
            .probe_core(b"(module (func (export \"run\") (loop br 0)))")
            .expect_err("死循环必须被 epoch 中断");
        assert!(matches!(error, RuntimeError::Timeout(_)), "{error}");
    }

    #[test]
    fn runs_a_normal_module_and_rejects_invalid_bytes() {
        let runtime = runtime(100);
        runtime
            .probe_core(b"(module (func (export \"run\")))")
            .expect("正常模块应执行");
        assert!(runtime.probe_core(b"not wasm").is_err());
    }

    #[test]
    fn rejects_modules_exceeding_the_memory_limit() {
        let runtime = runtime(100);
        // 8000 页 ≈ 500 MiB，超过单实例 256 MiB 上限，实例化必须失败。
        let error = runtime
            .probe_core(b"(module (memory 8000) (func (export \"run\")))")
            .expect_err("超过内存上限的模块必须拒绝实例化");
        assert!(matches!(error, RuntimeError::Instantiate(_)), "{error}");
    }

    #[test]
    fn rejects_oversized_component_files_before_compilation() {
        let temp = tempfile::tempdir().expect("临时目录");
        let path = temp.path().join("plugin.wasm");
        std::fs::write(&path, vec![0u8; 2048]).expect("写文件");
        let runtime = PluginRuntime::new(&RuntimeConfig {
            timeout: Duration::from_millis(50),
            max_bytes: 1024,
        })
        .expect("运行时");
        assert!(matches!(
            runtime.validate_component(&path),
            Err(RuntimeError::TooLarge(_))
        ));
    }

    /// 用正式 WIT 生成一个完整 world 的 dummy Component：
    /// 它真实导出七个接口，函数体为 `unreachable`，足以验证导入链接、
    /// 导出索引与 typed call 路径，同时不会误报成功结果。
    fn fixture_component(
        runtime: &PluginRuntime,
        world_name: &str,
    ) -> wasmtime::component::Component {
        let wit = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../capstan-plugin-api/wit/capstan-plugin.wit");
        let mut resolve = wit_parser::Resolve::default();
        let (package, _) = resolve.push_path(&wit).expect("解析 WIT");
        let world = resolve
            .select_world(&[package], Some(world_name))
            .expect("选择 world");
        let mut module = wit_component::dummy_module(
            &resolve,
            world,
            ManglingAndAbi::Standard32,
            wit_component::IndexType::I32,
        );
        wit_component::embed_component_metadata(
            &mut module,
            &resolve,
            world,
            wit_component::StringEncoding::UTF8,
            true,
        )
        .expect("嵌入组件元数据");
        let bytes = wit_component::ComponentEncoder::default()
            .module(&module)
            .expect("加载核心模块")
            .validate(true)
            .encode()
            .expect("编码 Component");
        runtime
            .validate_component_bytes(&bytes)
            .expect("校验 Component")
    }

    #[test]
    fn instantiates_the_full_wit_fixture_and_links_host_imports() {
        let temp = tempfile::tempdir().expect("临时目录");
        let runtime = runtime(200);
        let component = fixture_component(&runtime, "plugin");
        let spec = PermissionSpec {
            network: vec!["api.example.com".to_owned()],
            storage: true,
            ..PermissionSpec::default()
        };
        let gate = PermissionGate::new(
            "com.example.fixture",
            PermissionSet::from_spec(&spec).expect("权限"),
        );
        let state = HostState::new(
            "com.example.fixture",
            gate.clone(),
            HttpProxy::new(gate, HttpLimits::default()).expect("HTTP 代理"),
            PluginConfig::new(),
            PluginStorage::open(temp.path().join("storage")).expect("存储"),
            Arc::new(MemoryVault::default()),
            Some(temp.path().join("logs").join("com.example.fixture.log")),
        );
        let mut instance = runtime
            .instantiate_component(&component, state)
            .expect("完整 world 应能实例化并链接宿主导入");
        let error = instance
            .list_roots()
            .expect_err("dummy 组件函数体是 unreachable，调用应 trap");
        assert!(matches!(error, RuntimeError::Trap(_)), "{error}");
        assert!(
            matches!(instance.read_stream(1, 1024), Err(RuntimeError::Trap(_))),
            "custom-byte-stream 读写导出应已链接"
        );
        assert!(instance.logs().is_empty());
    }

    #[test]
    fn lyrics_only_component_needs_no_stubs_for_other_capabilities() {
        let temp = tempfile::tempdir().expect("临时目录");
        let runtime = runtime(200);
        let component = fixture_component(&runtime, "lyrics-provider-plugin");
        let gate = PermissionGate::new(
            "com.example.lyrics",
            PermissionSet::from_spec(&PermissionSpec::default()).expect("权限"),
        );
        let state = HostState::new(
            "com.example.lyrics",
            gate.clone(),
            HttpProxy::new(gate, HttpLimits::default()).expect("HTTP 代理"),
            PluginConfig::new(),
            PluginStorage::open(temp.path().join("storage")).expect("存储"),
            Arc::new(MemoryVault::default()),
            None,
        );
        let mut instance = runtime
            .instantiate_component(&component, state)
            .expect("纯歌词组件不需要实现 media-source 等接口");
        assert!(
            matches!(instance.list_roots(), Err(RuntimeError::Plugin(_))),
            "未导出 media-source 时应返回 unsupported，而不是实例化失败"
        );
        assert!(
            matches!(
                instance.fetch_lyrics("candidate"),
                Err(RuntimeError::Trap(_))
            ),
            "lyrics-provider 导出应已成功加载"
        );
    }

    #[test]
    fn enforces_storage_and_secrets_permissions_and_exposes_settings_and_log_file() {
        let temp = tempfile::tempdir().expect("临时目录");
        let log_path = temp.path().join("logs").join("com.example.denied.log");
        let gate = PermissionGate::new(
            "com.example.denied",
            PermissionSet::from_spec(&PermissionSpec::default()).expect("空权限"),
        );
        let manifest = PluginManifest::parse(
            r#"
schema_version = 1
id = "com.example.denied"
name = "Denied"
version = "1.0.0"

[[settings]]
key = "quality"
label = "音质"
type = "text"
default = "lossless"
"#,
        )
        .expect("清单");
        let mut config = PluginConfig::new();
        config.apply_defaults(&manifest.settings);
        config
            .set(&manifest.settings[0], SettingValue::Text("high".to_owned()))
            .expect("设置");

        let mut state = HostState::new(
            "com.example.denied",
            gate.clone(),
            HttpProxy::new(gate, HttpLimits::default()).expect("HTTP 代理"),
            config,
            PluginStorage::open(temp.path().join("storage")).expect("存储"),
            Arc::new(MemoryVault::default()),
            Some(log_path.clone()),
        );

        assert!(
            StorageHost::write(&mut state, "k".to_owned(), b"v".to_vec()).is_err(),
            "未授权 storage 必须被拒绝"
        );
        assert!(
            SecretsHost::set(&mut state, "token".to_owned(), "abc".to_owned()).is_err(),
            "未授权 secrets 必须被拒绝"
        );
        assert_eq!(
            SettingsHost::get(&mut state, "quality".to_owned()).as_deref(),
            Some("high")
        );
        assert_eq!(SettingsHost::list_keys(&mut state), vec!["quality"]);

        LogHost::log(&mut state, "info".to_owned(), "hello plugin".to_owned());
        let written = std::fs::read_to_string(&log_path).expect("插件日志文件应落盘");
        assert!(written.contains("[info] hello plugin"));
    }

    #[test]
    fn overlong_plugin_log_lines_are_truncated_instead_of_dropped() {
        let temp = tempfile::tempdir().expect("临时目录");
        let gate = PermissionGate::new(
            "com.example.logs",
            PermissionSet::from_spec(&PermissionSpec::default()).expect("权限"),
        );
        let http = HttpProxy::new(gate.clone(), HttpLimits::default()).expect("HTTP 代理");
        let mut state = HostState::new(
            "com.example.logs",
            gate,
            http,
            PluginConfig::new(),
            PluginStorage::open(temp.path().join("storage")).expect("存储"),
            Arc::new(MemoryVault::default()),
            None,
        );

        // 12 KiB 的消息体不能先按 8192 截断再拼 "[info] " 前缀，否则稳定超限后整条丢弃。
        LogHost::log(&mut state, "info".to_owned(), "汉".repeat(4096));
        let logs = state.logs();
        assert_eq!(logs.len(), 1, "超长日志应截断保留，而不是整条丢弃");
        assert!(logs[0].starts_with("[info] "), "{}", &logs[0][..16]);
        assert!(
            logs[0].len() <= 8 * 1024,
            "单行必须落在上限内：{} 字节",
            logs[0].len()
        );
    }

    #[test]
    fn enforces_plugin_storage_quota() {
        let temp = tempfile::tempdir().expect("临时目录");
        let spec = PermissionSpec {
            storage: true,
            ..PermissionSpec::default()
        };
        let gate = PermissionGate::new(
            "com.example.quota",
            PermissionSet::from_spec(&spec).expect("权限"),
        );
        let http = HttpProxy::new(gate.clone(), HttpLimits::default()).expect("HTTP 代理");
        let mut state = HostState::new(
            "com.example.quota",
            gate,
            http,
            PluginConfig::new(),
            PluginStorage::open(temp.path().join("storage")).expect("存储"),
            Arc::new(MemoryVault::default()),
            None,
        );

        let oversized = vec![0u8; 4 * 1024 * 1024 + 1];
        assert!(
            StorageHost::write(&mut state, "big".to_owned(), oversized).is_err(),
            "单值超过上限必须拒绝"
        );
        assert!(StorageHost::write(&mut state, "ok".to_owned(), vec![0u8; 1024]).is_ok());
        assert_eq!(
            StorageHost::list_keys(&mut state).expect("列表"),
            vec!["ok"]
        );
    }

    /// 读取 workspace 根 `Cargo.toml` 的产品版本，避免测试里硬编码宿主版本与真实产物脱节。
    fn product_version() -> String {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
        let text = std::fs::read_to_string(&manifest)
            .unwrap_or_else(|error| panic!("读取 {} 失败：{error}", manifest.display()));
        let doc: toml::Value = toml::from_str(&text).expect("解析 workspace Cargo.toml");
        doc["workspace"]["metadata"]["product"]["version"]
            .as_str()
            .expect("缺少 [workspace.metadata.product] version")
            .to_owned()
    }

    #[test]
    fn loads_local_netease_reference_component_when_built() {
        let unpacked = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../packages/capstan-plugin-netease/dist/unpacked");
        if !unpacked.join("plugin.wasm").is_file() {
            return;
        }
        let temp = tempfile::tempdir().expect("临时目录");
        let plugin_dir = temp.path().join("plugins").join("community.netease");
        std::fs::create_dir_all(&plugin_dir).expect("创建插件目录");
        std::fs::copy(
            unpacked.join("manifest.toml"),
            plugin_dir.join("manifest.toml"),
        )
        .expect("复制清单");
        std::fs::copy(unpacked.join("plugin.wasm"), plugin_dir.join("plugin.wasm"))
            .expect("复制组件");
        if unpacked.join("icon.png").is_file() {
            std::fs::copy(unpacked.join("icon.png"), plugin_dir.join("icon.png"))
                .expect("复制图标");
        }

        let backend =
            Arc::new(super::WasmRuntimeBackend::new(&RuntimeConfig::default()).expect("WASM 后端"));
        let manager = capstan_plugin_host::PluginHostManager::open(
            temp.path(),
            capstan_plugin_api::API_VERSION,
            product_version(),
            capstan_plugin_host::SafeMode::default(),
            Some(backend),
        )
        .expect("打开宿主管理器");

        let id = capstan_plugin_api::PluginId::parse("community.netease").expect("ID");
        manager
            .set_enabled(&id, true)
            .expect("真实编译的网易云 WASM 组件必须通过链接与实例化探针");
        manager.refresh_ui_pages().expect("刷新侧栏页与音乐来源");
        let pages = manager.ui_pages();
        assert_eq!(pages.len(), 2);
        assert_eq!(pages[0].page.id, "home");
        assert_eq!(pages[1].page.id, "library");

        let sources = manager.music_sources();
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].plugin_id, "community.netease");
        assert!(sources[0].status.supports_auth);
        assert!(sources[0].icon_path.is_some());

        let blocks = manager
            .render_page("community.netease", "home", None, None)
            .expect("渲染网易云首页");
        assert!(!blocks.is_empty(), "网易云首页应返回至少一个内容块");
        manager
            .invoke_ui_action("community.netease", "refresh_cache", "")
            .expect("执行 UI 动作");
    }

    #[test]
    fn custom_stream_marks_closed_and_evicts_cache_after_trap() {
        use std::collections::HashMap;
        use std::io::Read;
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let temp = tempfile::tempdir().expect("临时目录");
        let runtime = runtime(200);
        let component = fixture_component(&runtime, "plugin");
        let gate = PermissionGate::new(
            "com.example.stream",
            PermissionSet::from_spec(&PermissionSpec::default()).expect("权限"),
        );
        let state = HostState::new(
            "com.example.stream",
            gate.clone(),
            HttpProxy::new(gate, HttpLimits::default()).expect("HTTP 代理"),
            PluginConfig::new(),
            PluginStorage::open(temp.path().join("storage")).expect("存储"),
            Arc::new(MemoryVault::default()),
            None,
        );
        let instance = Arc::new(Mutex::new(
            runtime
                .instantiate_component(&component, state)
                .expect("实例化 dummy 组件"),
        ));
        let cache_key = "com.example.stream#stream".to_owned();
        let instances = Arc::new(Mutex::new(HashMap::from([(
            cache_key.clone(),
            super::CachedInstance {
                len: 0,
                modified: None,
                config: String::new(),
                permissions: String::new(),
                instance: Arc::clone(&instance),
                last_used: 1,
            },
        )])));
        let failures = Arc::new(AtomicUsize::new(0));
        let failures_hook = Arc::clone(&failures);

        let mut stream = super::PluginCustomStream {
            instance,
            instances: Arc::clone(&instances),
            cache_key: cache_key.clone(),
            on_failure: Some(Arc::new(move |_| {
                failures_hook.fetch_add(1, Ordering::SeqCst);
            })),
            handle: 1,
            total_len: Some(1024),
            seekable: true,
            offset: 0,
            buf: Vec::new(),
            buf_pos: 0,
            closed: false,
        };

        let mut buf = [0u8; 64];
        assert!(stream.read(&mut buf).is_err(), "dummy read_stream 应 trap");
        assert!(
            stream.closed,
            "trap 后必须标记 closed=true，避免 Drop 再次调用损坏实例的 close_stream"
        );
        assert!(
            !instances.lock().expect("lock").contains_key(&cache_key),
            "trap 后必须立即从缓存驱逐损坏实例"
        );
        assert_eq!(failures.load(Ordering::SeqCst), 1);

        // 后续再次读取应直接返回 BrokenPipe，不再重入损坏实例也不重复计数。
        let retry = stream
            .read(&mut buf)
            .expect_err("已关闭的损坏流不得再次进入 WASM");
        assert_eq!(retry.kind(), std::io::ErrorKind::BrokenPipe);
        assert_eq!(failures.load(Ordering::SeqCst), 1);

        drop(stream);
    }

    #[test]
    fn sniffs_common_image_formats_and_falls_back_to_png() {
        assert_eq!(
            sniff_image_mime(b"\x89PNG\r\n\x1a\nrest"),
            "image/png",
            "PNG 魔数"
        );
        assert_eq!(
            sniff_image_mime(&[0xFF, 0xD8, 0xFF, 0xE0, 0x00]),
            "image/jpeg",
            "JPEG 魔数"
        );
        let mut webp = b"RIFF\x00\x00\x00\x00WEBP".to_vec();
        webp.push(0);
        assert_eq!(sniff_image_mime(&webp), "image/webp", "RIFF/WEBP 魔数");
        assert_eq!(
            sniff_image_mime(b"not-an-image"),
            "image/png",
            "无法识别时回退 PNG，让 UI 解码失败并展示占位图"
        );
    }

    #[test]
    fn caps_media_item_counts_returned_to_the_host() {
        assert!(ensure_returned_items(MAX_RETURNED_ITEMS, "search").is_ok());
        let error = ensure_returned_items(MAX_RETURNED_ITEMS + 1, "search")
            .expect_err("超过条目上限必须拒绝");
        assert_eq!(error.kind, super::CallErrorKind::Plugin);
        assert!(error.message.contains("上限"), "{}", error.message);
    }

    #[test]
    fn decoder_v3_host_media_io_enforces_bounds_and_one_mib_cap() {
        use crate::bindings::decoder_v3_bindings::capstan::decoder::host_media_io::Host as MediaIoHost;
        use crate::decoder_v3::{DecoderHostState, MAX_READ_AT_BYTES};

        let temp = tempfile::tempdir().expect("临时目录");
        let media_path = temp.path().join("sample.tak");
        std::fs::write(&media_path, b"tBaK0123456789").expect("写媒体文件");
        let file = std::fs::File::open(&media_path).expect("打开");
        let len = file.metadata().expect("元数据").len();

        let mut state = DecoderHostState::new_file("community.tak-decoder", file, len, None);
        assert_eq!(MediaIoHost::byte_len(&mut state), Some(14));
        assert_eq!(
            MediaIoHost::read_at(&mut state, 0, 4).expect("读魔数"),
            b"tBaK"
        );
        assert_eq!(
            MediaIoHost::read_at(&mut state, 10, 64).expect("读尾部"),
            b"6789"
        );
        assert!(
            MediaIoHost::read_at(&mut state, 14, 16)
                .expect("EOF 返回空")
                .is_empty()
        );
        assert!(
            MediaIoHost::read_at(&mut state, 0, MAX_READ_AT_BYTES + 1).is_err(),
            "超过 1 MiB 单次读取上限必须拒绝"
        );
    }

    #[test]
    fn decoder_v3_component_passes_probe_and_routes_open_audio_decoder() {
        let wit = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../capstan-plugin-api/wit/capstan-decoder-v3.wit");
        let mut resolve = wit_parser::Resolve::default();
        let (package, _) = resolve.push_path(&wit).expect("解析 decoder v3 WIT");
        let world = resolve
            .select_world(&[package], Some("audio-decoder-plugin"))
            .expect("选择 audio-decoder-plugin world");
        let mut module = wit_component::dummy_module(
            &resolve,
            world,
            ManglingAndAbi::Standard32,
            wit_component::IndexType::I32,
        );
        wit_component::embed_component_metadata(
            &mut module,
            &resolve,
            world,
            wit_component::StringEncoding::UTF8,
            true,
        )
        .expect("嵌入组件元数据");
        let component_bytes = wit_component::ComponentEncoder::default()
            .module(&module)
            .expect("加载核心模块")
            .validate(true)
            .encode()
            .expect("编码 decoder v3 Component");

        let temp = tempfile::tempdir().expect("临时目录");
        let plugin_dir = temp.path().join("plugins").join("community.tak-decoder");
        std::fs::create_dir_all(&plugin_dir).expect("创建插件目录");
        std::fs::write(
            plugin_dir.join("manifest.toml"),
            r#"
schema_version = 1
id = "community.tak-decoder"
name = "TAK Test Decoder"
version = "0.1.0"
api_version = "0.3.0"
kind = "extension"
entrypoint = "plugin.wasm"

[permissions.audio]
decoder = true

[contributions]
decoder_formats = ["tak"]
"#,
        )
        .expect("写清单");
        std::fs::write(plugin_dir.join("plugin.wasm"), &component_bytes).expect("写组件");

        let backend = Arc::new(
            super::WasmRuntimeBackend::new(&RuntimeConfig {
                timeout: Duration::from_millis(200),
                max_bytes: 8 * 1024 * 1024,
            })
            .expect("WASM 后端"),
        );
        let manager = capstan_plugin_host::PluginHostManager::open(
            temp.path(),
            capstan_plugin_api::API_VERSION,
            product_version(),
            capstan_plugin_host::SafeMode::default(),
            Some(backend),
        )
        .expect("打开宿主管理器");

        let id = capstan_plugin_api::PluginId::parse("community.tak-decoder").expect("ID");
        manager
            .set_enabled(&id, true)
            .expect("decoder v3 组件必须通过 validate_and_probe");
        assert!(manager.active_decoder_formats().contains("tak"));

        let audio_file = temp.path().join("album.tak");
        std::fs::write(&audio_file, b"tBaK").expect("写测试文件");
        // 未声明的格式直接返回 Ok(None)
        assert!(
            manager
                .open_audio_decoder(&audio_file, "flac")
                .expect("未匹配格式返回 Ok(None)")
                .is_none()
        );
        // 匹配的 .tak 路由到 dummy 组件并安全隔离 trap。
        let err = manager
            .open_audio_decoder(&audio_file, "tak")
            .err()
            .expect("dummy 组件 open() 应触发 trap 并被宿主捕获");
        assert!(err.to_string().contains("WASM"), "{err}");
    }

    #[test]
    fn loads_local_tak_decoder_component_and_decodes_real_bitstream_when_built() {
        // 构造合法的 2 帧立体声 16bit/44.1kHz TAK 比特流（含 ID3v2 前导与 CRC-24）。
        fn tak_crc24(bytes: &[u8]) -> [u8; 3] {
            let mut table = [0u32; 256];
            for i in 0..256u32 {
                let mut c = i << 24;
                for _ in 0..8 {
                    let mask = if (c & 0x8000_0000) != 0 {
                        0x864CFB00u32
                    } else {
                        0
                    };
                    c = (c << 1) ^ mask;
                }
                table[i as usize] = c.swap_bytes();
            }
            let mut crc = 0xCE04B7u32;
            for &b in bytes {
                crc = table[((crc as u8) ^ b) as usize] ^ (crc >> 8);
            }
            [
                ((crc >> 16) & 0xff) as u8,
                ((crc >> 8) & 0xff) as u8,
                (crc & 0xff) as u8,
            ]
        }

        struct Bw {
            bytes: Vec<u8>,
            bit: usize,
        }
        impl Bw {
            fn new() -> Self {
                Self {
                    bytes: Vec::new(),
                    bit: 0,
                }
            }
            fn put(&mut self, val: u64, bits: u32) {
                for i in 0..bits as usize {
                    let bi = self.bit / 8;
                    let bo = self.bit % 8;
                    if bi >= self.bytes.len() {
                        self.bytes.push(0);
                    }
                    if ((val >> i) & 1) != 0 {
                        self.bytes[bi] |= 1 << bo;
                    }
                    self.bit += 1;
                }
            }
            fn put_s(&mut self, val: i32, bits: u32) {
                self.put((i64::from(val) as u64) & ((1u64 << bits) - 1), bits);
            }
            fn align(&mut self) {
                let rem = self.bit % 8;
                if rem != 0 {
                    self.put(0, (8 - rem) as u32);
                }
            }
        }

        let unpacked = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../packages/capstan-plugin-tak/dist/unpacked");
        if !unpacked.join("plugin.wasm").is_file() {
            return;
        }

        let total_samples = 512u64 + 4;
        let mut si = Bw::new();
        si.put(2, 6);
        si.put(0, 4);
        si.put(7, 4); // 512 samples/frame
        si.put(total_samples, 35);
        si.put(0, 3);
        si.put(44_100 - 6000, 18);
        si.put(16 - 8, 5);
        si.put(2 - 1, 4);
        si.put(0, 1);
        si.align();
        let streaminfo = si.bytes;

        let build_meta = |kind: u8, payload: &[u8]| -> Vec<u8> {
            if kind == 0 {
                return vec![0, 0, 0, 0];
            }
            let crc = tak_crc24(payload);
            let sz = (payload.len() + 3) as u32;
            let mut out = vec![
                kind,
                (sz & 0xff) as u8,
                ((sz >> 8) & 0xff) as u8,
                ((sz >> 16) & 0xff) as u8,
            ];
            out.extend_from_slice(payload);
            out.extend_from_slice(&crc);
            out
        };

        // Frame 0: 512 samples (first sample L=4096, R=-4096, zero residues)
        let mut f0_hdr = Bw::new();
        f0_hdr.put(0xA0FF, 16);
        f0_hdr.put(0, 3);
        f0_hdr.put(0, 21);
        f0_hdr.align();
        let mut f0_body = Bw::new();
        for first in [4096i16, -4096i16] {
            f0_body.put(0, 1);
            f0_body.put_s(i32::from(first), 16);
            f0_body.put(0, 2);
            f0_body.put(0, 3);
            f0_body.put(0, 1);
            f0_body.put(0, 1);
            f0_body.put(0, 6);
        }
        f0_body.put(0, 1);
        f0_body.put(0, 3);
        f0_body.align();
        let mut f0 = Vec::new();
        f0.extend_from_slice(&f0_hdr.bytes);
        f0.extend_from_slice(&tak_crc24(&f0_hdr.bytes));
        f0.extend_from_slice(&f0_body.bytes);
        f0.extend_from_slice(&tak_crc24(&f0_body.bytes));

        // Frame 1 (last): 4 raw stereo samples
        let mut f1_hdr = Bw::new();
        f1_hdr.put(0xA0FF, 16);
        f1_hdr.put(0x3, 3); // IS_LAST | HAS_INFO
        f1_hdr.put(1, 21);
        f1_hdr.put(3, 14); // 4 - 1
        f1_hdr.put(0, 2);
        for &b in &streaminfo {
            f1_hdr.put(u64::from(b), 8);
        }
        f1_hdr.put(0, 6);
        f1_hdr.align();
        let mut f1_body = Bw::new();
        for &s in &[16384i16, -16384, 8192, -8192, -8192, 8192, 16384, -16384] {
            f1_body.put_s(i32::from(s), 16);
        }
        f1_body.align();
        let mut f1 = Vec::new();
        f1.extend_from_slice(&f1_hdr.bytes);
        f1.extend_from_slice(&tak_crc24(&f1_hdr.bytes));
        f1.extend_from_slice(&f1_body.bytes);
        f1.extend_from_slice(&tak_crc24(&f1_body.bytes));

        let last_packed = (f0.len() as u64) | ((f1.len() as u64) << 40);
        let mut tak_bytes = Vec::new();
        tak_bytes.extend_from_slice(b"ID3\x03\x00\x00\x00\x00\x00\x04\x00\x00\x00\x00");
        tak_bytes.extend_from_slice(b"tBaK");
        tak_bytes.extend_from_slice(&build_meta(1, &streaminfo));
        tak_bytes.extend_from_slice(&build_meta(7, &last_packed.to_le_bytes()));
        tak_bytes.extend_from_slice(&build_meta(0, &[]));
        tak_bytes.extend_from_slice(&f0);
        tak_bytes.extend_from_slice(&f1);

        let temp = tempfile::tempdir().expect("临时目录");
        let plugin_dir = temp.path().join("plugins").join("community.tak-decoder");
        std::fs::create_dir_all(&plugin_dir).expect("创建插件目录");
        std::fs::copy(
            unpacked.join("manifest.toml"),
            plugin_dir.join("manifest.toml"),
        )
        .expect("复制清单");
        std::fs::copy(unpacked.join("plugin.wasm"), plugin_dir.join("plugin.wasm"))
            .expect("复制组件");

        let backend =
            Arc::new(super::WasmRuntimeBackend::new(&RuntimeConfig::default()).expect("WASM 后端"));
        let manager = capstan_plugin_host::PluginHostManager::open(
            temp.path(),
            capstan_plugin_api::API_VERSION,
            product_version(),
            capstan_plugin_host::SafeMode::default(),
            Some(backend),
        )
        .expect("打开宿主管理器");

        let id = capstan_plugin_api::PluginId::parse("community.tak-decoder").expect("ID");
        manager
            .set_enabled(&id, true)
            .expect("真实编译的 TAK WASM 组件必须通过链接与实例化探针");
        assert!(manager.active_decoder_formats().contains("tak"));

        let tak_path = temp.path().join("tlmc-album.tak");
        std::fs::write(&tak_path, &tak_bytes).expect("写测试 TAK");

        let mut decoder = manager
            .open_audio_decoder(&tak_path, "tak")
            .expect("打开 TAK 失败")
            .expect("应命中 community.tak-decoder");
        assert_eq!(decoder.info().format, "tak");
        assert_eq!(decoder.info().sample_rate, 44_100);
        assert_eq!(decoder.info().channels, 2);
        assert_eq!(decoder.info().bit_depth, Some(16));
        assert_eq!(decoder.info().total_frames, Some(total_samples));

        // 顺序解码全部 516 帧并校验样本。
        let mut all = Vec::new();
        loop {
            let chunk = decoder.decode(256).expect("WASM 解码块");
            assert_eq!(chunk.interleaved_f32.len(), chunk.frames as usize * 2);
            all.extend_from_slice(&chunk.interleaved_f32);
            if chunk.is_eof {
                break;
            }
        }
        assert_eq!(all.len(), total_samples as usize * 2);
        assert!((all[0] - 0.125).abs() < 1e-6);
        assert!((all[1] + 0.125).abs() < 1e-6);
        assert!((all[512 * 2] - 0.5).abs() < 1e-6);
        assert!((all[512 * 2 + 1] + 0.25).abs() < 1e-6);

        // 采样级精准跳转到最后一帧内部第 2 个样本（frame 514）。
        assert_eq!(decoder.seek(514).expect("精准 seek"), 514);
        let tail = decoder.decode(16).expect("seek 后解码");
        assert_eq!(tail.frames, 2);
        assert!(tail.is_eof);
        assert!((tail.interleaved_f32[0] - 0.25).abs() < 1e-6);
        assert!((tail.interleaved_f32[1] - 0.5).abs() < 1e-6);

        // 回跳到帧 0。
        assert_eq!(decoder.seek(0).expect("跳回开头"), 0);
        let head = decoder.decode(4).expect("重读开头");
        assert_eq!(head.frames, 4);
        assert!((head.interleaved_f32[0] - 0.125).abs() < 1e-6);
        assert!((head.interleaved_f32[1] + 0.125).abs() < 1e-6);
        decoder.close();
    }
}
