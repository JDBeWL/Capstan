//! 插件运行时后端契约，以及一次插件调用的宿主侧上下文与错误分类。

use std::path::Path;

use capstan_plugin_api::{Block, MediaItem, NavPage, PageRequest, SourceStatus, StreamSpec};

use crate::config::PluginConfig;
use crate::http::HttpLimits;
use crate::plugin::LoadedPlugin;

use super::media::{OpenedStream, PluginAudioDecoder};
use super::model::{PluginLyricDocument, SecretChangeHook, StreamFailureHook};

/// 一次插件调用的宿主侧上下文。后端据此打开隔离 Store、挂载权限门控与配置。
pub struct PluginCall<'a> {
    pub plugin: &'a LoadedPlugin,
    pub data_root: &'a Path,
    pub logs_root: &'a Path,
    pub config: &'a PluginConfig,
    pub limits: &'a HttpLimits,
    /// 自定义字节流在解码阶段发生 trap、超时时回调，用于计入宿主熔断器。
    pub on_stream_failure: Option<StreamFailureHook>,
    /// 插件写入凭据后回调，用于推进流缓存代次。
    pub on_secret_changed: Option<SecretChangeHook>,
}

/// 插件调用失败的分类。熔断器只把宿主可隔离的异常（trap、超时、实例化失败）计入失败；
/// 断网、HTTP 401 等业务与网络错误不应导致插件被自动停用。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallErrorKind {
    Trap,
    Timeout,
    Instantiate,
    Plugin,
    Unsupported,
    Other,
}

impl CallErrorKind {
    #[must_use]
    pub fn counts_toward_circuit(self) -> bool {
        matches!(self, Self::Trap | Self::Timeout | Self::Instantiate)
    }
}

/// 后端返回的结构化调用错误。`message` 供日志与 UI 展示，`kind` 供熔断策略判断。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallError {
    pub kind: CallErrorKind,
    pub message: String,
}

impl CallError {
    pub fn new(kind: CallErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    #[must_use]
    pub fn plugin(message: impl Into<String>) -> Self {
        Self::new(CallErrorKind::Plugin, message)
    }

    #[must_use]
    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::new(CallErrorKind::Unsupported, message)
    }
}

impl std::fmt::Display for CallError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for CallError {}

/// 运行时后端抽象。`capstan-plugin-wasm` 实现它并在二进制入口注入。
pub trait PluginRuntimeBackend: Send + Sync {
    /// 编译并校验 Component 入口文件，同时在隔离 `Store` 中完成一次链接与实例化检查。
    fn validate_and_probe(
        &self,
        plugin: &LoadedPlugin,
        data_root: &Path,
        logs_root: &Path,
        config: &PluginConfig,
        limits: &HttpLimits,
    ) -> Result<(), CallError>;

    /// 释放指定插件的驻留实例与编译产物。停用、卸载或仅标记停用时必须调用，
    /// 否则 WASM `Store`（最高 256 MiB 线性内存）与后台代理线程会一直留在内存里。
    /// 默认空实现，便于只做校验的测试后端。
    fn evict(&self, _plugin_id: &str) {}

    /// 声明式导航页。默认返回空列表，便于只实现校验的测试后端。
    fn ui_pages(&self, _call: &PluginCall<'_>) -> Result<Vec<NavPage>, CallError> {
        Ok(Vec::new())
    }

    /// 插件账号与连接状态摘要，展示在来源切换器与设置插件页。
    fn ui_status(&self, _call: &PluginCall<'_>) -> Result<SourceStatus, CallError> {
        Ok(SourceStatus::default())
    }

    /// 渲染一个插件页面。返回宿主可直接消费的块模型。
    fn ui_render(
        &self,
        _call: &PluginCall<'_>,
        _request: &PageRequest,
    ) -> Result<Vec<Block>, CallError> {
        Err(CallError::unsupported("当前运行时后端不支持声明式 UI"))
    }

    /// 执行页面按钮、搜索栏或表单动作。
    fn ui_action(
        &self,
        _call: &PluginCall<'_>,
        _action_id: &str,
        _payload: &str,
    ) -> Result<(), CallError> {
        Err(CallError::unsupported("当前运行时后端不支持 UI 动作"))
    }

    /// 音乐来源的顶层目录（如个人歌单、每日推荐或收藏夹），供侧栏展示。
    fn list_roots(&self, _call: &PluginCall<'_>) -> Result<Vec<MediaItem>, CallError> {
        Ok(Vec::new())
    }

    /// 按条目 ID 读取单个合集、专辑、艺术家或曲目元信息。
    fn get_item(
        &self,
        _call: &PluginCall<'_>,
        _item_id: &str,
    ) -> Result<Option<MediaItem>, CallError> {
        Ok(None)
    }

    /// 多源搜索。
    fn search(
        &self,
        _call: &PluginCall<'_>,
        _query: &str,
        _limit: u32,
    ) -> Result<Vec<MediaItem>, CallError> {
        Err(CallError::unsupported("当前运行时后端不支持媒体搜索"))
    }

    /// 浏览指定合集、歌单、推荐节点下的曲目列表。
    fn browse(
        &self,
        _call: &PluginCall<'_>,
        _node_id: &str,
        _limit: u32,
    ) -> Result<Vec<MediaItem>, CallError> {
        Err(CallError::unsupported("当前运行时后端不支持合集浏览"))
    }

    /// 解析远程播放地址；数据面仍由宿主原生音频引擎完成。
    fn resolve_stream(
        &self,
        _call: &PluginCall<'_>,
        _item_id: &str,
        _prefer_lossless: bool,
    ) -> Result<StreamSpec, CallError> {
        Err(CallError::unsupported("当前运行时后端不支持流解析"))
    }

    /// 解析并打开播放流；若插件返回 `custom-byte-stream`，由后端保持对应实例存活以供分块读取。
    fn open_stream(
        &self,
        call: &PluginCall<'_>,
        item_id: &str,
        prefer_lossless: bool,
    ) -> Result<OpenedStream, CallError> {
        match self.resolve_stream(call, item_id, prefer_lossless)? {
            StreamSpec::Http(http) => Ok(OpenedStream::Http(http)),
            StreamSpec::Hls(hls) => Ok(OpenedStream::Hls(hls)),
            StreamSpec::CustomByteStream(_) => {
                Err(CallError::unsupported("当前运行时后端不支持自定义字节流"))
            }
        }
    }

    /// 把收藏状态同步回来源站。
    fn sync_like(
        &self,
        _call: &PluginCall<'_>,
        _item_id: &str,
        _liked: bool,
    ) -> Result<(), CallError> {
        Err(CallError::unsupported("当前运行时后端不支持收藏同步"))
    }

    /// 搜索歌词候选 ID 列表。
    fn lyrics_search(
        &self,
        _call: &PluginCall<'_>,
        _title: &str,
        _artist: &str,
        _album: Option<&str>,
        _duration_ms: Option<u64>,
    ) -> Result<Vec<String>, CallError> {
        Ok(Vec::new())
    }

    /// 拉取指定候选的逐字歌词文档。
    fn lyrics_fetch(
        &self,
        _call: &PluginCall<'_>,
        _candidate_id: &str,
    ) -> Result<PluginLyricDocument, CallError> {
        Err(CallError::unsupported("当前运行时后端不支持插件歌词拉取"))
    }

    /// 投递播放与曲库生命周期事件。
    fn deliver_event(
        &self,
        _call: &PluginCall<'_>,
        _kind: &str,
        _payload_json: &str,
    ) -> Result<(), CallError> {
        Ok(())
    }

    /// 打开一份本地音频文件的插件解码会话（`capstan:decoder@0.3.0`）。
    /// 宿主只把单个文件以只读 `host-media-io` 绑定进会话，插件拿不到路径也无法枚举目录。
    fn open_audio_decoder(
        &self,
        _call: &PluginCall<'_>,
        _path: &Path,
    ) -> Result<Box<dyn PluginAudioDecoder>, CallError> {
        Err(CallError::unsupported("当前运行时后端不支持插件音频解码器"))
    }
}
