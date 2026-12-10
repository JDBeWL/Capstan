//! Wasmtime Component Model 绑定。完整的 `plugin` world 以及 7 个单能力 world。
//! 从 `lib.rs` 抽出，让 `bindgen!` 展开产生的 FFI/unsafe 代码集中在同一个文件里。

#![allow(unsafe_code, clippy::all, clippy::pedantic, unused_variables)]

wasmtime::component::bindgen!({
    path: "../capstan-plugin-api/wit/capstan-plugin.wit",
    world: "plugin",
});

// 单能力 world 的绑定，宿主按组件实际导出逐个加载，未导出的能力返回 unsupported。
#[allow(unsafe_code, clippy::all, clippy::pedantic, unused_variables)]
pub(super) mod media_bindings {
    wasmtime::component::bindgen!({
        path: "../capstan-plugin-api/wit/capstan-plugin.wit",
        world: "media-source-plugin",
        with: {
            "capstan:plugin/types": crate::bindings::capstan::plugin::types,
            "capstan:plugin/host-http": crate::bindings::capstan::plugin::host_http,
            "capstan:plugin/host-settings": crate::bindings::capstan::plugin::host_settings,
            "capstan:plugin/host-storage": crate::bindings::capstan::plugin::host_storage,
            "capstan:plugin/host-secrets": crate::bindings::capstan::plugin::host_secrets,
            "capstan:plugin/host-log": crate::bindings::capstan::plugin::host_log,
        },
    });
}

#[allow(unsafe_code, clippy::all, clippy::pedantic, unused_variables)]
pub(super) mod decoder_bindings {
    wasmtime::component::bindgen!({
        path: "../capstan-plugin-api/wit/capstan-plugin.wit",
        world: "audio-decoder-plugin",
        with: {
            "capstan:plugin/types": crate::bindings::capstan::plugin::types,
            "capstan:plugin/host-http": crate::bindings::capstan::plugin::host_http,
            "capstan:plugin/host-settings": crate::bindings::capstan::plugin::host_settings,
            "capstan:plugin/host-storage": crate::bindings::capstan::plugin::host_storage,
            "capstan:plugin/host-secrets": crate::bindings::capstan::plugin::host_secrets,
            "capstan:plugin/host-log": crate::bindings::capstan::plugin::host_log,
        },
    });
}

#[allow(unsafe_code, clippy::all, clippy::pedantic, unused_variables)]
pub(super) mod dsp_bindings {
    wasmtime::component::bindgen!({
        path: "../capstan-plugin-api/wit/capstan-plugin.wit",
        world: "dsp-plugin",
        with: {
            "capstan:plugin/host-http": crate::bindings::capstan::plugin::host_http,
            "capstan:plugin/host-settings": crate::bindings::capstan::plugin::host_settings,
            "capstan:plugin/host-storage": crate::bindings::capstan::plugin::host_storage,
            "capstan:plugin/host-secrets": crate::bindings::capstan::plugin::host_secrets,
            "capstan:plugin/host-log": crate::bindings::capstan::plugin::host_log,
        },
    });
}

#[allow(unsafe_code, clippy::all, clippy::pedantic, unused_variables)]
pub(super) mod lyrics_bindings {
    wasmtime::component::bindgen!({
        path: "../capstan-plugin-api/wit/capstan-plugin.wit",
        world: "lyrics-provider-plugin",
        with: {
            "capstan:plugin/host-http": crate::bindings::capstan::plugin::host_http,
            "capstan:plugin/host-settings": crate::bindings::capstan::plugin::host_settings,
            "capstan:plugin/host-storage": crate::bindings::capstan::plugin::host_storage,
            "capstan:plugin/host-secrets": crate::bindings::capstan::plugin::host_secrets,
            "capstan:plugin/host-log": crate::bindings::capstan::plugin::host_log,
        },
    });
}

#[allow(unsafe_code, clippy::all, clippy::pedantic, unused_variables)]
pub(super) mod metadata_bindings {
    wasmtime::component::bindgen!({
        path: "../capstan-plugin-api/wit/capstan-plugin.wit",
        world: "metadata-provider-plugin",
        with: {
            "capstan:plugin/host-http": crate::bindings::capstan::plugin::host_http,
            "capstan:plugin/host-settings": crate::bindings::capstan::plugin::host_settings,
            "capstan:plugin/host-storage": crate::bindings::capstan::plugin::host_storage,
            "capstan:plugin/host-secrets": crate::bindings::capstan::plugin::host_secrets,
            "capstan:plugin/host-log": crate::bindings::capstan::plugin::host_log,
        },
    });
}

#[allow(unsafe_code, clippy::all, clippy::pedantic, unused_variables)]
pub(super) mod ui_bindings {
    wasmtime::component::bindgen!({
        path: "../capstan-plugin-api/wit/capstan-plugin.wit",
        world: "ui-contribution-plugin",
        with: {
            "capstan:plugin/host-http": crate::bindings::capstan::plugin::host_http,
            "capstan:plugin/host-settings": crate::bindings::capstan::plugin::host_settings,
            "capstan:plugin/host-storage": crate::bindings::capstan::plugin::host_storage,
            "capstan:plugin/host-secrets": crate::bindings::capstan::plugin::host_secrets,
            "capstan:plugin/host-log": crate::bindings::capstan::plugin::host_log,
        },
    });
}

#[allow(unsafe_code, clippy::all, clippy::pedantic, unused_variables)]
pub(super) mod events_bindings {
    wasmtime::component::bindgen!({
        path: "../capstan-plugin-api/wit/capstan-plugin.wit",
        world: "events-plugin",
        with: {
            "capstan:plugin/host-http": crate::bindings::capstan::plugin::host_http,
            "capstan:plugin/host-settings": crate::bindings::capstan::plugin::host_settings,
            "capstan:plugin/host-storage": crate::bindings::capstan::plugin::host_storage,
            "capstan:plugin/host-secrets": crate::bindings::capstan::plugin::host_secrets,
            "capstan:plugin/host-log": crate::bindings::capstan::plugin::host_log,
        },
    });
}

/// 解码插件 v3 契约（`capstan:decoder@0.3.0`）。独立于 `0.2.0` 的 `Plugin` 绑定，
/// 仅向 guest 暴露单文件只读 `host-media-io` 与 `host-log`。
#[allow(unsafe_code, clippy::all, clippy::pedantic, unused_variables)]
pub(super) mod decoder_v3_bindings {
    wasmtime::component::bindgen!({
        path: "../capstan-plugin-api/wit/capstan-decoder-v3.wit",
        world: "audio-decoder-plugin",
    });
}
