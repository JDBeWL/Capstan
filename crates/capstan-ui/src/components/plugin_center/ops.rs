//! 插件中心的异步操作与配置落盘，覆盖安装暂存、权限确认、检查更新、启停卸载与账号轮询。

use std::path::Path;
use std::time::Duration;

use capstan_pkg::PluginUpdateCheck;
use capstan_plugin_api::ui::Block;
use capstan_plugin_api::{API_VERSION, PluginId, SettingKind, SettingValue};
use capstan_plugin_host::{KeyringVault, SecretVault};

use super::{
    HOST_VERSION, PluginCenterEvent, PluginCenterView, PluginDraft, config_path_for, load_rows,
    plugins_dir,
};
use crate::platform::*;
use crate::shell::NavSection;

fn value_text(value: Option<&SettingValue>) -> String {
    match value {
        Some(SettingValue::Bool(value)) => (if *value { "开启" } else { "关闭" }).to_owned(),
        Some(SettingValue::Number(value)) => value.to_string(),
        Some(SettingValue::Text(value)) => value.clone(),
        None => String::new(),
    }
}

impl PluginCenterView {
    pub(super) fn stop_account_poll(&mut self) {
        self.account_poll = None;
        self.account_task = None;
    }

    pub(super) fn reload_catalog(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(host) = self.host.clone() else {
            self.rows = load_rows(None);
            self.status = Some("已刷新插件列表".to_owned());
            cx.emit(PluginCenterEvent::PluginsChanged);
            cx.notify();
            return;
        };
        // `refresh()` 会扫描目录并加载清单，不能阻塞渲染帧。
        self.busy = true;
        self.status = Some("正在刷新插件列表…".to_owned());
        let executor = cx.background_executor().clone();
        self.plugin_task = Some(cx.spawn(async move |this, cx| {
            executor
                .spawn(async move {
                    let _ = host.refresh();
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.busy = false;
                view.rows = load_rows(view.host.as_deref());
                view.status = Some("已刷新插件列表".to_owned());
                cx.emit(PluginCenterEvent::PluginsChanged);
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// 取下当前草稿并归还其二维码显存。离开目标、替换草稿或卸载插件时都必须走这里，
    /// 否则 `account_qr_cache` 里的 `RenderImage` 只靠 `Arc` 释放，GPUI 图集不会回收。
    pub(super) fn take_draft_checked(&mut self, cx: &mut Context<Self>) -> Option<PluginDraft> {
        let mut draft = self.draft.take()?;
        if let Some((_, image)) = draft.account_qr_cache.take() {
            cx.drop_image(image, None);
        }
        Some(draft)
    }

    /// 按当前 `plugin_center_target` 同步单插件草稿与输入框；离开目标或切回总览时停止账号轮询。
    pub(super) fn sync_draft_for_target(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = self
            .shell
            .read(cx)
            .plugin_center_target()
            .map(str::to_owned);
        let Some(plugin_id) = target else {
            if self.draft.is_some() {
                self.take_draft_checked(cx);
                self.draft_dirty = false;
                self.stop_account_poll();
            }
            return;
        };

        let same_target = self
            .draft
            .as_ref()
            .is_some_and(|draft| draft.id == plugin_id);
        if same_target && !self.draft_dirty {
            return;
        }
        self.draft_dirty = false;
        self.stop_account_poll();
        if !same_target {
            self.scroll.set_offset(point(px(0.), px(0.)));
        }

        let Some(host) = self.host.clone() else {
            self.take_draft_checked(cx);
            return;
        };
        let Ok(parsed_id) = PluginId::parse(&plugin_id) else {
            self.take_draft_checked(cx);
            return;
        };
        let Ok((plugin, config)) = host.load_config(&parsed_id) else {
            self.take_draft_checked(cx);
            return;
        };

        let inputs: Vec<(String, Entity<InputState>)> = plugin
            .manifest
            .settings
            .iter()
            .filter(|schema| {
                matches!(
                    schema.kind,
                    SettingKind::Text { .. } | SettingKind::Secret | SettingKind::Number { .. }
                )
            })
            .map(|schema| {
                let secret = matches!(schema.kind, SettingKind::Secret);
                let value = if secret {
                    String::new()
                } else {
                    value_text(config.get(&schema.key))
                };
                let input = cx.new(|cx| InputState::new(window, cx).default_value(value));
                if secret {
                    // 密钥框必须遮蔽输入，不能让密码/令牌全程明文显示。
                    input.update(cx, |state, cx| state.set_masked(true, window, cx));
                }
                (schema.key.clone(), input)
            })
            .collect();

        let has_account_ui = self
            .rows
            .iter()
            .find(|row| row.id == plugin_id)
            .is_some_and(|row| row.is_ready() && row.supports_auth());

        // 旧草稿可能还挂着二维码位图，替换前先归还图集。
        self.take_draft_checked(cx);
        self.draft = Some(PluginDraft {
            id: plugin.id().to_string(),
            has_account_ui,
            account_loading: has_account_ui,
            account_blocks: Vec::new(),
            account_error: None,
            account_qr_cache: None,
            schemas: plugin.manifest.settings.clone(),
            config,
            inputs,
        });

        if has_account_ui {
            self.fetch_account(plugin_id, true, cx);
        }
    }

    pub(super) fn fetch_account(
        &mut self,
        plugin_id: String,
        show_loading: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.host.clone() else {
            return;
        };
        if show_loading
            && let Some(draft) = self.draft.as_mut()
            && draft.id == plugin_id
        {
            draft.account_loading = true;
            draft.account_error = None;
        }
        let executor = cx.background_executor().clone();
        let expected_id = plugin_id.clone();
        self.account_task = Some(cx.spawn(async move |this, cx| {
            let result = executor
                .spawn(async move { host.render_page(&plugin_id, "account", None, None) })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.shell.read(cx).nav_section() != NavSection::Plugins {
                    view.stop_account_poll();
                    return;
                }
                let Some(draft) = view.draft.as_mut() else {
                    view.account_poll = None;
                    return;
                };
                if draft.id != expected_id {
                    view.account_poll = None;
                    return;
                }
                let had_qr = draft
                    .account_blocks
                    .iter()
                    .any(|block| matches!(block, Block::QrCode { .. }));
                draft.account_loading = false;
                match result {
                    Ok(blocks) => {
                        let poll_ms = blocks
                            .iter()
                            .filter_map(|block| match block {
                                Block::QrCode {
                                    poll_interval_ms, ..
                                } => poll_interval_ms.map(u64::from),
                                _ => None,
                            })
                            .min()
                            .map(|ms| ms.clamp(800, 60_000));
                        let new_qr_data = blocks.iter().find_map(|block| match block {
                            Block::QrCode { data, .. } if !data.is_empty() => Some(data.clone()),
                            _ => None,
                        });
                        if let Some(data) = new_qr_data {
                            let need_render = draft
                                .account_qr_cache
                                .as_ref()
                                .is_none_or(|(cached, _)| cached != &data);
                            if need_render
                                && let Some((image, _)) =
                                    crate::common::qrcode::render_qr_image(&data, 200)
                            {
                                // 新二维码就位时把旧图交还图集，不能只依赖 Arc 释放。
                                if let Some((_, old)) =
                                    draft.account_qr_cache.replace((data, image))
                                {
                                    cx.drop_image(old, None);
                                }
                            }
                        } else if let Some((_, old)) = draft.account_qr_cache.take() {
                            cx.drop_image(old, None);
                        }
                        let has_qr_now = poll_ms.is_some();
                        draft.account_blocks = blocks;
                        draft.account_error = None;
                        if had_qr && !has_qr_now {
                            view.status = Some("登录成功，正在同步音乐来源与歌单…".to_owned());
                            cx.emit(PluginCenterEvent::PluginsChanged);
                        }
                        if let Some(ms) = poll_ms {
                            let poll_id = expected_id.clone();
                            let timer_exec = cx.background_executor().clone();
                            view.account_poll = Some(cx.spawn(async move |this, cx| {
                                timer_exec.timer(Duration::from_millis(ms)).await;
                                let _ = this.update(cx, |view, cx| {
                                    if view.shell.read(cx).nav_section() == NavSection::Plugins
                                        && view.draft.as_ref().is_some_and(|d| d.id == poll_id)
                                    {
                                        view.fetch_account(poll_id, false, cx);
                                    }
                                });
                            }));
                        } else {
                            view.account_poll = None;
                        }
                    }
                    Err(error) => {
                        draft.account_error = Some(error.to_string());
                        view.account_poll = None;
                    }
                }
                cx.notify();
            });
        }));
    }

    pub(super) fn run_account_action(
        &mut self,
        plugin_id: String,
        action_id: String,
        label: String,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.host.clone() else {
            return;
        };
        self.account_poll = None;
        let executor = cx.background_executor().clone();
        let target_plugin = plugin_id.clone();
        self.account_task = Some(cx.spawn(async move |this, cx| {
            let result = executor
                .spawn(async move { host.invoke_ui_action(&plugin_id, &action_id, "") })
                .await;
            let _ = this.update(cx, |view, cx| {
                match result {
                    Ok(()) => {
                        view.status = Some(format!("已执行「{label}」"));
                        cx.emit(PluginCenterEvent::PluginsChanged);
                        view.fetch_account(target_plugin, true, cx);
                    }
                    Err(error) => {
                        if let Some(draft) = view.draft.as_mut() {
                            draft.account_error = Some(format!("「{label}」失败：{error}"));
                        }
                    }
                }
                cx.notify();
            });
        }));
    }

    pub(super) fn run_plugin_action(
        &mut self,
        plugin_id: String,
        action_id: String,
        label: String,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.host.clone() else {
            self.status = Some("插件运行时未启用".to_owned());
            cx.notify();
            return;
        };
        self.status = Some(format!("正在执行「{label}」…"));
        cx.notify();
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .spawn(async move { host.invoke_ui_action(&plugin_id, &action_id, "") })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.status = Some(match result {
                    Ok(()) => format!("已执行「{label}」"),
                    Err(error) => format!("执行「{label}」失败：{error}"),
                });
                view.rows = load_rows(view.host.as_deref());
                cx.emit(PluginCenterEvent::PluginsChanged);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn set_setting_value(
        &mut self,
        key: &str,
        value: SettingValue,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self.draft.as_mut() else {
            return;
        };
        let Some(schema) = draft
            .schemas
            .iter()
            .find(|schema| schema.key == key)
            .cloned()
        else {
            return;
        };
        if let Err(error) = draft.config.set(&schema, value) {
            self.status = Some(format!("设置保存失败：{error}"));
            cx.notify();
            return;
        }
        let Some(config_path) = config_path_for(self.host.as_deref(), &draft.id) else {
            return;
        };
        if let Err(error) = draft.config.save(&config_path) {
            self.status = Some(format!("设置保存失败：{error}"));
        } else {
            self.status = Some(format!("已保存「{}」", schema.label.pick("zh-CN")));
            cx.emit(PluginCenterEvent::PluginsChanged);
        }
        cx.notify();
    }

    pub(super) fn save_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.draft.as_ref() else {
            return;
        };
        let plugin_id = draft.id.clone();
        let mut config = draft.config.clone();
        // 密钥值先收集起来，稍后放到后台线程写系统凭据库；UI 线程同步调 Keyring 可能卡住。
        let mut secrets: Vec<(String, String)> = Vec::new();
        let mut secret_inputs: Vec<Entity<InputState>> = Vec::new();
        for (key, input) in &draft.inputs {
            let Some(schema) = draft.schemas.iter().find(|schema| schema.key == *key) else {
                continue;
            };
            let raw = input.read(cx).value().trim().to_owned();
            let value = match &schema.kind {
                SettingKind::Secret => {
                    if raw.is_empty() {
                        continue;
                    }
                    secrets.push((key.clone(), raw));
                    secret_inputs.push(input.clone());
                    continue;
                }
                SettingKind::Number { .. } => {
                    let Ok(number) = raw.parse::<f64>() else {
                        self.status = Some(format!("「{}」需要数字", schema.label.pick("zh-CN")));
                        cx.notify();
                        return;
                    };
                    SettingValue::Number(number)
                }
                _ => SettingValue::Text(raw),
            };
            if let Err(error) = config.set(schema, value) {
                self.status = Some(format!("设置保存失败：{error}"));
                cx.notify();
                return;
            }
        }
        let Some(config_path) = config_path_for(self.host.as_deref(), &plugin_id) else {
            return;
        };
        if let Err(error) = config.save(&config_path) {
            self.status = Some(format!("设置保存失败：{error}"));
            cx.notify();
            return;
        }
        if let Some(draft_mut) = self.draft.as_mut() {
            draft_mut.config = config;
        }
        // 已提交的凭据输入框立即清空，避免明文长期留在界面上。
        for input in &secret_inputs {
            input.update(cx, |state, cx| state.set_value("", window, cx));
        }
        self.status = Some("插件配置已保存".to_owned());
        self.toast.update(cx, |toast, cx| {
            toast.show_plain("插件配置已保存".to_owned(), cx);
        });
        // 含凭据的保存在后台写完系统凭据库后再触发全量刷新，避免插件重拉状态时
        // 仍读到旧凭据或空凭据。
        if secrets.is_empty() {
            cx.emit(PluginCenterEvent::PluginsChanged);
        }
        self.rows = load_rows(self.host.as_deref());
        cx.notify();

        if secrets.is_empty() {
            return;
        }
        // 系统凭据库写入放到后台，避免在 UI 线程同步阻塞。
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .spawn(async move {
                    let vault = KeyringVault::for_plugin(&plugin_id);
                    for (key, value) in &secrets {
                        vault.set(key, value)?;
                    }
                    Ok::<(), String>(())
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                match result {
                    Ok(()) => {
                        view.status = Some("插件配置与凭据已保存".to_owned());
                        // 凭据已真正写入系统凭据库，此时再刷新，插件重拉状态才拿得到新凭据。
                        cx.emit(PluginCenterEvent::PluginsChanged);
                    }
                    Err(error) => {
                        view.status = Some(format!("凭据保存失败：{error}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn install_plugin(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let input = self.install_input.read(cx).value().trim().to_owned();
        if input.is_empty() {
            self.status = Some("请先填写插件仓库链接或本地路径".to_owned());
            cx.notify();
            return;
        }
        let remote = input.starts_with("http://")
            || input.starts_with("https://")
            || input.starts_with("github:")
            || input.starts_with("gitlab:")
            || input.starts_with("codeberg:")
            || input.starts_with("gitea:");
        self.start_plugin_prepare(input, remote, cx);
    }

    pub(super) fn install_plugin_from_local_path(&mut self, path: &Path, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.shell.update(cx, |shell, cx| {
            shell.set_plugin_center_target(None, cx);
        });
        self.start_plugin_prepare(path.to_string_lossy().into_owned(), false, cx);
    }

    pub(super) fn pick_local_plugin_file(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        // Windows 原生文件对话框不支持在同一窗口同时选文件和文件夹，拆开两个按钮便于直接选中压缩包。
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(SharedString::from("选择 .capstan-pkg 插件包")),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            if let Some(path) = paths.into_iter().next() {
                let _ = this.update(cx, |view, cx| {
                    view.start_plugin_prepare(path.to_string_lossy().into_owned(), false, cx);
                });
            }
        })
        .detach();
    }

    pub(super) fn pick_local_plugin_dir(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(SharedString::from("选择插件目录")),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            if let Some(path) = paths.into_iter().next() {
                let _ = this.update(cx, |view, cx| {
                    view.start_plugin_prepare(path.to_string_lossy().into_owned(), false, cx);
                });
            }
        })
        .detach();
    }

    fn start_plugin_prepare(&mut self, input: String, remote: bool, cx: &mut Context<Self>) {
        let Some(root) = plugins_dir(self.host.as_deref()) else {
            self.status = Some("没有可写的插件目录".to_owned());
            cx.notify();
            return;
        };
        self.pending = None;
        self.busy = true;
        self.status = Some(if remote {
            "正在查询 Release 资产并下载校验…".to_owned()
        } else {
            "正在暂存并校验本地插件…".to_owned()
        });
        let executor = cx.background_executor().clone();
        self.plugin_task = Some(cx.spawn(async move |this, cx| {
            let result = executor
                .spawn(async move {
                    if remote {
                        capstan_pkg::prepare_plugin_from_link(
                            &input,
                            &root,
                            API_VERSION,
                            HOST_VERSION,
                        )
                    } else {
                        capstan_pkg::prepare_plugin_from_path(
                            &input,
                            &root,
                            API_VERSION,
                            HOST_VERSION,
                        )
                    }
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.busy = false;
                match result {
                    Ok(pending) => {
                        view.status = Some(if pending.is_upgrade() {
                            format!(
                                "已暂存 {} v{}，请核对升级确认卡后提交。",
                                pending.name, pending.version
                            )
                        } else {
                            format!(
                                "已暂存 {} v{}，请核对权限确认卡后安装。",
                                pending.name, pending.version
                            )
                        });
                        view.pending = Some(pending);
                    }
                    Err(error) => {
                        view.status = Some(format!("解析失败：{error}"));
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn check_plugin_update(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(root) = plugins_dir(self.host.as_deref()) else {
            return;
        };
        let plugin_dir = root.join(id);
        self.pending = None;
        self.busy = true;
        self.status = Some(format!("正在检查 {id} 的远端更新…"));
        let id_owned = id.to_owned();
        let executor = cx.background_executor().clone();
        self.plugin_task = Some(cx.spawn(async move |this, cx| {
            let result = executor
                .spawn(async move {
                    capstan_pkg::check_and_prepare_plugin_update(
                        &plugin_dir,
                        &root,
                        API_VERSION,
                        HOST_VERSION,
                    )
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.busy = false;
                match result {
                    Ok(PluginUpdateCheck::UpToDate { version }) => {
                        view.status = Some(format!("{id_owned} 已是最新版本 v{version}"));
                    }
                    Ok(PluginUpdateCheck::Available(pending)) => {
                        if pending.id == id_owned {
                            view.status = Some(format!(
                                "发现新版本 {} v{}，请确认权限变更后升级。",
                                pending.name, pending.version
                            ));
                            view.pending = Some(*pending);
                        } else {
                            view.status = Some(format!(
                                "检查更新失败：远端包 ID 为 {}，与当前插件 {id_owned} 不一致，已拒绝更新",
                                pending.id
                            ));
                        }
                    }
                    Err(error) => {
                        view.status = Some(format!("检查更新失败：{error}"));
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn confirm_pending_plugin(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(pending) = self.pending.take() else {
            return;
        };
        let Some(root) = plugins_dir(self.host.as_deref()) else {
            return;
        };
        let is_upgrade = pending.is_upgrade();
        // 提交会写盘并重建插件索引，必须离开 UI 线程。
        self.busy = true;
        self.status = Some("正在提交安装…".to_owned());
        let executor = cx.background_executor().clone();
        let host = self.host.clone();
        self.plugin_task = Some(cx.spawn(async move |this, cx| {
            let result = executor
                .spawn(async move {
                    let installed = capstan_pkg::commit_prepared_plugin(pending, &root);
                    if let (Ok(installed), Some(host)) = (&installed, host.as_ref()) {
                        // 先标停用再 refresh：反过来会有一个极短的默认启用窗口，
                        // 宿主会实例化尚未获得用户授权的 WASM。
                        if !is_upgrade && let Ok(id) = PluginId::parse(installed.id.clone()) {
                            let _ = host.mark_disabled(&id);
                        }
                        let _ = host.refresh();
                    }
                    installed
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.busy = false;
                match result {
                    Ok(installed) => {
                        view.rows = load_rows(view.host.as_deref());
                        view.draft_dirty = true;
                        view.status = Some(if is_upgrade {
                            format!("已升级插件：{} v{}", installed.name, installed.version)
                        } else {
                            format!(
                                "已安装插件：{} v{}（默认停用，请点击「确认并启用」激活）",
                                installed.name, installed.version
                            )
                        });
                        cx.emit(PluginCenterEvent::PluginsChanged);
                    }
                    Err(error) => {
                        view.status = Some(format!("提交安装失败（已回滚）：{error}"));
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn cancel_pending_plugin(&mut self, cx: &mut Context<Self>) {
        self.pending = None;
        self.status = Some("已取消安装并清理暂存目录".to_owned());
        cx.notify();
    }

    pub(super) fn set_plugin_enabled(&mut self, id: &str, enabled: bool, cx: &mut Context<Self>) {
        // 已有任务在跑时不得替换并丢弃上一个 UI 回调，也不能并发操作宿主。
        if self.busy {
            return;
        }
        let Some(host) = self.host.clone() else {
            return;
        };
        let Ok(parsed_id) = PluginId::parse(id) else {
            return;
        };
        if !enabled {
            // 停用同样会触发 refresh_ui_pages()（实例化已启用插件的 WASM 并探测网络），
            // 必须放到后台线程，避免阻塞渲染帧。
            self.busy = true;
            self.status = Some(format!("正在停用插件 {parsed_id}…"));
            let executor = cx.background_executor().clone();
            self.plugin_task = Some(cx.spawn(async move |this, cx| {
                let result = executor
                    .spawn(async move {
                        let outcome = host.set_enabled(&parsed_id, false);
                        (host, parsed_id, outcome)
                    })
                    .await;
                let _ = this.update(cx, |view, cx| {
                    view.busy = false;
                    let (host, parsed_id, outcome) = result;
                    match outcome {
                        Ok(()) => {
                            view.status = Some(format!("已停用插件 {parsed_id}"));
                            view.draft_dirty = true;
                            cx.emit(PluginCenterEvent::PluginsChanged);
                        }
                        Err(error) => view.status = Some(format!("停用失败：{error}")),
                    }
                    view.rows = load_rows(Some(&host));
                    cx.notify();
                });
            }));
            cx.notify();
            return;
        }

        // 启用时会编译并校验 WASM Component，放到后台线程避免阻塞渲染帧。
        self.busy = true;
        self.status = Some(format!("正在校验并加载插件 {parsed_id} 的 WASM 组件…"));
        let executor = cx.background_executor().clone();
        self.plugin_task = Some(cx.spawn(async move |this, cx| {
            let result = executor
                .spawn(async move {
                    let outcome = host.set_enabled(&parsed_id, true);
                    (host, parsed_id, outcome)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.busy = false;
                let (host, parsed_id, outcome) = result;
                match outcome {
                    Ok(()) => {
                        view.status = Some(format!("已启用插件 {parsed_id}（WASM 校验通过）"));
                        view.draft_dirty = true;
                        cx.emit(PluginCenterEvent::PluginsChanged);
                    }
                    Err(error) => {
                        view.status = Some(format!("启用插件 {parsed_id} 失败：{error}"));
                    }
                }
                view.rows = load_rows(Some(&host));
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn uninstall_plugin(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(host) = self.host.clone() else {
            return;
        };
        let Ok(parsed_id) = PluginId::parse(id) else {
            return;
        };
        // 卸载内部同样会刷新所有插件页与来源状态，放到后台线程执行。
        let target = id.to_owned();
        self.busy = true;
        self.status = Some(format!("正在卸载插件 {parsed_id}…"));
        let executor = cx.background_executor().clone();
        self.plugin_task = Some(cx.spawn(async move |this, cx| {
            let result = executor
                .spawn(async move {
                    let outcome = host.uninstall(&parsed_id, true);
                    (host, parsed_id, outcome)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.busy = false;
                let (host, parsed_id, outcome) = result;
                match outcome {
                    Ok(_) => {
                        view.status =
                            Some(format!("已卸载插件 {parsed_id}（并清理数据目录与凭据项）"));
                        if view.shell.read(cx).plugin_center_target() == Some(target.as_str()) {
                            view.shell.update(cx, |shell, cx| {
                                shell.set_plugin_center_target(None, cx);
                            });
                            view.take_draft_checked(cx);
                            view.stop_account_poll();
                        }
                        cx.emit(PluginCenterEvent::PluginsChanged);
                    }
                    Err(error) => {
                        view.status = Some(format!("卸载失败：{error}"));
                    }
                }
                view.rows = load_rows(Some(&host));
                cx.notify();
            });
        }));
        cx.notify();
    }
}
