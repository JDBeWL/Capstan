//! 编译缓存开关与实例缓存条目。

use super::*;

/// 编译缓存的磁盘目录。放在系统临时目录下的 capstan 子目录，避免依赖平台数据目录库。
pub(super) fn compilation_cache_dir() -> PathBuf {
    std::env::temp_dir().join("capstan").join("wasmtime-cache")
}

/// 尽力启用 Wasmtime 磁盘编译缓存。缓存目录不可写或配置无效时只记日志并退回
/// 每次重新编译，绝不因为缓存问题让插件运行时启动失败。
pub(super) fn enable_compilation_cache(config: &mut Config, dir: &Path) -> bool {
    let mut cache_config = CacheConfig::new();
    cache_config.with_directory(dir);
    match Cache::new(cache_config) {
        Ok(cache) => {
            config.cache(Some(cache));
            true
        }
        Err(error) => {
            log::warn!("WASM 编译缓存不可用，降级为每次重新编译：{error}");
            false
        }
    }
}

#[derive(Clone)]
pub(super) struct CachedComponent {
    pub(super) len: u64,
    pub(super) modified: Option<SystemTime>,
    pub(super) component: Component,
}

/// 单插件实例缓存上限。实例保留线性内存与初始化状态，避免每次调用重新实例化；
/// 上限同时约束常驻内存（每实例最多 256 MiB），超出后淘汰最早插入的实例。
pub(super) const MAX_CACHED_INSTANCES: usize = 4;
/// 自定义字节流专用实例在缓存键上的后缀。音频解码线程独享该实例的锁，
/// 不与控制面（`ui_render` / `search` / `browse`）共享，避免长请求阻塞读取。
pub(super) const STREAM_INSTANCE_SUFFIX: &str = "#stream";

pub(super) struct CachedInstance {
    pub(super) len: u64,
    pub(super) modified: Option<SystemTime>,
    pub(super) config: String,
    pub(super) permissions: String,
    pub(super) instance: Arc<Mutex<PluginInstance>>,
    /// 最近一次命中的单调时刻，用于淘汰真正的 LRU，而不是 `HashMap` 的随机键顺序。
    pub(super) last_used: u64,
}
