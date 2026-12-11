//! Capstan 入口。
// 防止 Windows 下的 panic 弹窗阻断日志收集，并在 release 下关闭命令行窗口。
#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]

mod external_decoder;
mod keymap;
mod single_instance;

use std::path::PathBuf;
use std::sync::Arc;

#[cfg(windows)]
use capstan_audio::AudioBackend;
use capstan_audio::{AudioError, ExclusiveOpenFn};
#[cfg(windows)]
use capstan_audio_exclusive::ExclusiveBackend;
use capstan_plugin_api::API_VERSION;
use capstan_plugin_host::{PluginHostManager, PluginRuntimeBackend, StartupCrashGuard};
use capstan_plugin_wasm::{RuntimeConfig, WasmRuntimeBackend};
use capstan_ui::RootView;
use capstan_ui::platform::*;
use capstan_ui::settings::{self, Settings};

fn main() {
    // 日志与 panic hook 必须在任何可能失败的初始化之前就位；release 没有控制台。
    capstan_ui::logging::init();
    capstan_ui::logging::install_panic_hook();

    application().run(|cx: &mut App| {
        // 组件库必须在开窗之前初始化。
        capstan_ui::platform::init(cx);
        keymap::bind(cx);

        // 窗口几何必须在开窗前设置；`RootView::new` 读取设置时窗口已经创建。
        // 存档落在屏幕外时退回居中。
        let stored = Settings::load();
        let bounds = stored
            .window
            .and_then(|rect| rect.fit(&visible_areas(cx)))
            .map_or_else(
                || {
                    Bounds::centered(
                        None,
                        size(
                            px(settings::DEFAULT_WINDOW_W),
                            px(settings::DEFAULT_WINDOW_H),
                        ),
                        cx,
                    )
                },
                |rect| {
                    Bounds::new(
                        point(px(rect.x), px(rect.y)),
                        size(px(rect.width), px(rect.height)),
                    )
                },
            );

        let options = window_options(bounds);

        // 持久化句柄由二进制装配层创建，UI 只接收。
        let data_dir = capstan_ui::persist::data_dir();
        let Some(data_dir) = data_dir else {
            log::error!("找不到用户数据目录，无法启动持久化");
            cx.quit();
            return;
        };

        // 「用本应用打开」传入的路径。必须在单实例判断前收集，第二实例要把它转交给主实例。
        let initial: Vec<PathBuf> = std::env::args_os()
            .skip(1)
            .filter(|arg| arg != "--safe-mode")
            .map(PathBuf::from)
            .filter(|path| path.exists())
            .collect();

        // 单实例互斥。两个进程共享同一数据目录会并发争抢 SQLite 与 JSON 状态。
        // 主实例的互斥句柄必须活到进程结束，因此 `instance` 留在本作用域（不能移进
        // 开窗闭包，闭包返回即 drop）。第二实例的路径已投递，直接退出。
        let instance = match single_instance::SingleInstance::acquire(&data_dir, &initial) {
            single_instance::Acquire::Primary(instance) => Some(instance),
            single_instance::Acquire::AlreadyRunning => {
                log::info!("已有 Capstan 实例在运行，已将启动参数转交给它");
                return;
            }
            single_instance::Acquire::Unavailable(error) => {
                log::warn!("单实例锁不可用（{error}），按无保护方式继续启动");
                None
            }
        };
        let import_queue = instance
            .as_ref()
            .map(|instance| instance.queue_dir().to_owned());

        // 安全模式与启动崩溃循环保护，连续异常退出或 `--safe-mode` 自动停用全部第三方插件。
        let (startup_guard, safe_mode) =
            StartupCrashGuard::begin_startup(&data_dir, std::env::args_os());
        let safe_mode_enabled = safe_mode.enabled;
        let safe_mode_auto = safe_mode.auto;
        if safe_mode_enabled {
            log::warn!(
                "安全模式已激活（{}），第三方插件全部保持停用",
                safe_mode.reason.as_deref().unwrap_or("未提供原因")
            );
        }

        // 插件宿主与 WASM 运行时在二进制装配层构造并注入，UI 不直接依赖 wasmtime。
        let wasm_backend: Option<Arc<dyn PluginRuntimeBackend>> = if safe_mode_enabled {
            None
        } else {
            match WasmRuntimeBackend::new(&RuntimeConfig::default()) {
                Ok(backend) => Some(Arc::new(backend)),
                Err(err) => {
                    log::error!("初始化 WASM 插件运行时失败（降级为仅本地模式）：{err}");
                    None
                }
            }
        };
        let plugin_host = match PluginHostManager::open(
            &data_dir,
            API_VERSION,
            env!("CAPSTAN_PRODUCT_VERSION"),
            safe_mode,
            wasm_backend,
        ) {
            Ok(manager) => {
                // 把解码插件支持的格式同步给曲库，并向音频引擎注入外部解码器工厂：
                // `.tak` 等格式借此无缝走完 CUE 切分、精准跳转与离线分析。
                manager.sync_decoder_formats();
                let manager = Arc::new(manager);
                external_decoder::install(Arc::clone(&manager));
                Some(manager)
            }
            Err(err) => {
                log::error!("初始化插件宿主失败（降级为仅本地模式）：{err}");
                capstan_audio::decode::external::uninstall();
                None
            }
        };

        let persistence = match capstan_ui::persist::PersistenceHandle::open_shared(data_dir) {
            Ok(handle) => handle,
            Err(err) => {
                log::error!("初始化持久化失败：{err}");
                cx.quit();
                return;
            }
        };

        // 开窗失败只记日志退出，不 panic，release 下没有控制台。
        // gpui 新版要求开窗闭包为 'static，持久化句柄与其后的入参一并移交。
        let open_task = cx.open_window(options, move |window, cx| {
            let view = cx.new(|cx| {
                RootView::new(window, exclusive_factory(), &persistence, plugin_host, cx)
            });

            // 命令行给的路径直接导入，也是「用本应用打开」的落点。
            if !initial.is_empty() {
                view.update(cx, |view, cx| view.import(initial, cx));
            }

            // 已有实例时，后启动的进程把路径写进投递目录。这里轮询取回并导入；
            // 读目录放到后台线程，UI 线程只做合并与重绘。
            if let Some(queue_dir) = import_queue {
                let weak = view.downgrade();
                let executor = cx.background_executor().clone();
                cx.spawn(async move |async_cx| {
                    loop {
                        let dir = queue_dir.clone();
                        let paths = executor
                            .spawn(async move { single_instance::drain_queue(&dir) })
                            .await;
                        if !paths.is_empty() {
                            let _ = weak.update(async_cx, |view, cx| view.import(paths, cx));
                        }
                        executor.timer(single_instance::POLL_INTERVAL).await;
                    }
                })
                .detach();
            }

            // 窗口根必须包一层组件库的 Root，否则主题、浮层、焦点陷阱拿不到 Context。
            #[cfg(windows)]
            window.activate_window();

            capstan_ui::platform::rooted(view, window, cx)
        });
        // `open_window` 在 gpui 新版返回 `Task`。开窗请求排进前台队列，由主循环执行。
        // 这里不能 `block_on` 等它。前台队列正是靠主循环推进的，主循环里阻塞就是死锁，
        // 表现为进程活着、窗口永不出现。改为挂一个前台任务等结果。
        cx.spawn(async move |cx| match open_task.await {
            Ok(_) => cx.update(|cx| {
                // 自动安全模式只是临时降级，插件已被全部停用，若本次启动能正常退出，
                // 就清零崩溃计数，下次启动重新尝试正常模式。显式 `--safe-mode` 则保留
                // 计数，避免一次安全模式下的正常退出掩盖上一轮插件崩溃。
                if !safe_mode_enabled || safe_mode_auto {
                    let quit_guard = startup_guard.clone();
                    std::mem::forget(cx.on_app_quit(move |_| {
                        quit_guard.mark_healthy();
                        async {}
                    }));
                    let close_guard = startup_guard.clone();
                    std::mem::forget(cx.on_window_closed(move |_, _| {
                        close_guard.mark_healthy();
                    }));

                    // 窗口打开不等于启动稳定，插件宿主的后台实例化、首屏渲染与网络探测仍在进行。
                    // 给一段观察期后再清零崩溃计数，后台线程导致的崩溃仍然计入下次安全模式判定。
                    std::thread::spawn(move || {
                        std::thread::sleep(std::time::Duration::from_secs(10));
                        startup_guard.mark_healthy();
                    });
                }
            }),
            Err(err) => {
                log::error!("打开主窗口失败：{err}");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
    });
}

/// 独占后端的构造入口。装配只发生在二进制 crate：
/// `capstan-ui` 只持有工厂类型，不依赖 `capstan-audio-exclusive`。
#[cfg(windows)]
fn exclusive_factory() -> ExclusiveOpenFn {
    Box::new(|device| {
        ExclusiveBackend::open(device)
            .map(|backend| Box::new(backend) as Box<dyn AudioBackend>)
            .map_err(|err| AudioError::Exclusive(err.to_string()))
    })
}

/// 非 Windows 平台没有 WASAPI 独占后端；工厂直接失败，由音频线程回退共享输出。
#[cfg(not(windows))]
fn exclusive_factory() -> ExclusiveOpenFn {
    Box::new(|_device| {
        Err(AudioError::Exclusive(
            "WASAPI 独占输出仅在 Windows 上可用".to_owned(),
        ))
    })
}

/// 主窗口的创建参数。
fn window_options(bounds: Bounds<Pixels>) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        show: !cfg!(windows),
        // 底栏左右两栏各 240px、进度条两端时间标签各 52px。
        window_min_size: Some(size(px(settings::MIN_WINDOW_W), px(settings::MIN_WINDOW_H))),
        // GPUI 默认把非激活窗口的动画帧压到 30 fps（33.3 ms）。歌词页常被当第二块屏用，
        // 焦点在别处时混音过渡与滚动会掉到 30 fps，与「歌词页开着就满帧」不符，故关掉这条限制。
        // 绘制仍由脏标记与逐帧回调驱动，窗口没有变化时不会凭空出帧，关掉限流不等于空转。
        inactive_frame_interval: None,
        // Linux 的窗口管理器默认画服务端标题栏，会和自绘顶栏叠成两条。请求客户端
        // 装饰；Windows 与 macOS 会忽略这个字段，各自沿用透明标题栏方案。
        window_decorations: Some(WindowDecorations::Client),
        titlebar: Some(TitlebarOptions {
            // `appears_transparent: true` 关闭系统标题栏，仅 macOS 与 Windows 支持。
            // 拖拽与窗口控件仍由 GPUI 应答。
            // `title` 进任务栏 tooltip 与无障碍树的窗口名，留空会报出匿名窗口。
            title: Some(SharedString::from("Capstan")),
            appears_transparent: true,
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// 每块屏幕的可见区域（已扣掉任务栏），逻辑像素。存档里的窗口要落进其中一块才算可用。
fn visible_areas(cx: &App) -> Vec<(f32, f32, f32, f32)> {
    cx.displays()
        .iter()
        .map(|display| {
            let bounds = display.visible_bounds();
            (
                f32::from(bounds.origin.x),
                f32::from(bounds.origin.y),
                f32::from(bounds.size.width),
                f32::from(bounds.size.height),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    // 不用 `use super::*`，`platform::*` 里带进来的 gpui `test` 宏会遮蔽内置 `#[test]`。
    use super::window_options;
    use capstan_ui::platform::{Bounds, point, px, size};

    /// 歌词页常常待在失焦的窗口里播放。GPUI 默认把非激活窗口的动画帧压到 30 fps，
    /// 混音过渡与滚动会跟着掉帧，所以这条限制必须一直关着。
    #[test]
    fn 非激活窗口也要满帧() {
        let options = window_options(Bounds::new(
            point(px(0.), px(0.)),
            size(px(1200.), px(800.)),
        ));
        assert!(
            options.inactive_frame_interval.is_none(),
            "失焦不能成为降帧的理由"
        );
    }
}
