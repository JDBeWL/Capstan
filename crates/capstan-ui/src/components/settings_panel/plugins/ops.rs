//! 设置面板里的插件异步操作与配置落盘，覆盖安装暂存、权限确认、检查更新、启停卸载与账号轮询。

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use capstan_pkg::PluginUpdateCheck;
use capstan_plugin_api::ui::Block;
use capstan_plugin_api::{API_VERSION, PluginId, SettingKind, SettingValue};
use capstan_plugin_host::{
    KeyringVault, LoadedPlugin, PluginConfig, PluginHostManager, SecretVault,
};

use super::{HOST_VERSION, PluginDraft, config_path_for, load_rows, plugins_dir};

/// 单插件配置的异步加载状态。render 只读取这里，不再同步调用 `host.load_config`。
#[derive(Clone)]
enum DraftConfigState {
    /// 后台正在读配置；这一帧先不建草稿。
    Loading,
    Ready {
        // 清单结构较大，装箱避免让整个枚举每帧按最大值搬运。
        plugin: Box<LoadedPlugin>,
        config: PluginConfig,
    },
    /// 上次加载失败。保留「没有草稿」的原行为，等下一次显式刷新再重试。
    Failed,
}

static DRAFT_CONFIG_CACHE: OnceLock<Mutex<HashMap<String, DraftConfigState>>> = OnceLock::new();
/// 缓存代次。任何显式刷新都会推进它，用于丢弃迟到的后台加载结果。
static DRAFT_CONFIG_EPOCH: AtomicU64 = AtomicU64::new(0);

fn draft_config_cache() -> &'static Mutex<HashMap<String, DraftConfigState>> {
    DRAFT_CONFIG_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn draft_config_state(plugin_id: &str) -> Option<DraftConfigState> {
    draft_config_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(plugin_id)
        .cloned()
}

/// 作废缓存。插件安装、卸载、启停或配置落盘后调用，迟到结果会被代次检查丢弃。
fn clear_draft_config_cache() {
    DRAFT_CONFIG_EPOCH.fetch_add(1, Ordering::AcqRel);
    draft_config_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
}

fn store_draft_config(plugin_id: &str, state: DraftConfigState, epoch: u64) {
    if DRAFT_CONFIG_EPOCH.load(Ordering::Acquire) != epoch {
        return;
    }
    draft_config_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(plugin_id.to_owned(), state);
}
use crate::components::settings_panel::{SettingsPanel, SettingsPanelEvent};
use crate::platform::*;

/// 保存插件配置时优先走宿主 `save_config`，以便同步推进流缓存代次；无宿主时退回直接落盘。
fn save_plugin_config(
    host: Option<&PluginHostManager>,
    plugin_id: &str,
    config_path: &Path,
    config: &PluginConfig,
) -> Result<(), String> {
    if let Some(host) = host
        && let Ok(id) = PluginId::parse(plugin_id)
    {
        return host
            .save_config(&id, config)
            .map_err(|error| error.to_string());
    }
    config.save(config_path).map_err(|error| error.to_string())
}

fn value_text(value: Option<&SettingValue>) -> String {
    match value {
        Some(SettingValue::Bool(value)) => (if *value { "开启" } else { "关闭" }).to_owned(),
        Some(SettingValue::Number(value)) => value.to_string(),
        Some(SettingValue::Text(value)) => value.clone(),
        None => String::new(),
    }
}

impl SettingsPanel {
    /// 根视图完成后台插件状态刷新后调用，同步最新插件列表与账号摘要。
    pub fn refresh_plugin_rows(&mut self, cx: &mut Context<Self>) {
        self.plugins.rows = load_rows(self.plugin_host.as_deref());
        clear_draft_config_cache();
        // 图标已在装载或刷新阶段确定，这里只投递后台解码，render 之后只读缓存。
        for row in &self.plugins.rows {
            if let Some(path) = row.icon_path.as_deref() {
                crate::components::source_switcher::prefetch_plugin_icon(path, cx);
            }
        }
        cx.notify();
    }

    pub(in crate::components::settings_panel) fn stop_plugin_account_poll(&mut self) {
        self.plugins.account_poll = None;
        self.plugins.account_task = None;
    }

    /// 取下当前插件草稿并归还二维码显存。离开设置页、切回总览或卸载插件时都必须走这里，
    /// 否则 `account_qr_cache` 里的 `RenderImage` 只靠 `Arc` 释放，图集不会回收。
    pub(in crate::components::settings_panel) fn take_plugin_draft_checked(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<PluginDraft> {
        let mut draft = self.plugins.draft.take()?;
        if let Some((_, image)) = draft.account_qr_cache.take() {
            cx.drop_image(image, None);
        }
        Some(draft)
    }

    pub(super) fn reload_plugin_catalog(&mut self, cx: &mut Context<Self>) {
        if self.plugins.busy {
            return;
        }
        let Some(host) = self.plugin_host.as_ref().map(Arc::clone) else {
            clear_draft_config_cache();
            self.plugins.rows = load_rows(None);
            self.plugins.status = Some("已刷新插件列表".to_owned());
            cx.emit(SettingsPanelEvent::PluginsChanged);
            cx.notify();
            return;
        };
        // `refresh()` 会扫描目录并加载清单，不能阻塞渲染帧。
        self.plugins.busy = true;
        self.plugins.status = Some("正在刷新插件列表…".to_owned());
        let executor = cx.background_executor().clone();
        self.plugins.plugin_task = Some(cx.spawn(async move |this, cx| {
            executor
                .spawn(async move {
                    let _ = host.refresh();
                })
                .await;
            let _ = this.update(cx, |panel, cx| {
                panel.plugins.busy = false;
                // 清单与配置可能都变了，旧缓存全部作废。
                clear_draft_config_cache();
                panel.plugins.rows = load_rows(panel.plugin_host.as_deref());
                panel.plugins.status = Some("已刷新插件列表".to_owned());
                cx.emit(SettingsPanelEvent::PluginsChanged);
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// 按快照中的 `active_plugin_id` 同步单插件草稿与输入框；回到总览时停止账号轮询。
    pub(in crate::components::settings_panel) fn sync_plugin_draft(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(plugin_id) = self.snapshot.active_plugin_id.clone() else {
            if self.plugins.draft.is_some() {
                self.take_plugin_draft_checked(cx);
                self.plugins.draft_dirty = false;
                self.stop_plugin_account_poll();
            }
            return;
        };

        let same_target = self
            .plugins
            .draft
            .as_ref()
            .is_some_and(|draft| draft.id == plugin_id);
        if same_target && !self.plugins.draft_dirty {
            return;
        }
        self.plugins.draft_dirty = false;
        self.stop_plugin_account_poll();
        if !same_target {
            self.plugins.detail_scroll.set_offset(point(px(0.), px(0.)));
            // 目标已切换时，旧插件草稿立即释放。新目标配置由后台预取，期间宁可显示空态，
            // 也不能短暂展示上一个插件的设置与账号信息。
            self.take_plugin_draft_checked(cx);
        }

        let Some(host) = self.plugin_host.as_ref().map(Arc::clone) else {
            self.take_plugin_draft_checked(cx);
            return;
        };
        let Ok(parsed_id) = PluginId::parse(&plugin_id) else {
            self.take_plugin_draft_checked(cx);
            return;
        };
        // 配置读取走后台预取缓存。render 命中缓存才建草稿，未命中先返回，
        // 后台完成后 notify 再由下一帧继续，绝不在渲染路径同步读插件配置。
        let (plugin, config) = match draft_config_state(&plugin_id) {
            Some(DraftConfigState::Ready { plugin, config }) => (plugin, config),
            Some(DraftConfigState::Loading) => return,
            Some(DraftConfigState::Failed) => {
                self.take_plugin_draft_checked(cx);
                return;
            }
            None => {
                Self::start_draft_config_load(plugin_id.clone(), host, parsed_id, cx);
                return;
            }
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
                    // 密钥框必须遮蔽输入，避免密码或令牌明文展示。
                    input.update(cx, |state, cx| state.set_masked(true, window, cx));
                }
                (schema.key.clone(), input)
            })
            .collect();

        let has_account_ui = self
            .plugins
            .rows
            .iter()
            .find(|row| row.id == plugin_id)
            .is_some_and(|row| row.is_ready() && row.supports_auth());

        self.take_plugin_draft_checked(cx);
        self.plugins.draft = Some(PluginDraft {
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
            self.fetch_plugin_account(plugin_id, true, cx);
        }
    }

    /// 后台预取单插件配置。缓存先占位为 `Loading`，结果按发起时的代次写回，
    /// 期间若插件列表被刷新，迟到的结果会被丢弃。
    fn start_draft_config_load(
        plugin_id: String,
        host: Arc<PluginHostManager>,
        parsed_id: PluginId,
        cx: &mut Context<Self>,
    ) {
        let epoch = DRAFT_CONFIG_EPOCH.load(Ordering::Acquire);
        draft_config_cache()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(plugin_id.clone(), DraftConfigState::Loading);
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .spawn(async move { host.load_config(&parsed_id) })
                .await;
            match result {
                Ok((plugin, config)) => store_draft_config(
                    &plugin_id,
                    DraftConfigState::Ready {
                        plugin: Box::new(plugin),
                        config,
                    },
                    epoch,
                ),
                Err(_) => store_draft_config(&plugin_id, DraftConfigState::Failed, epoch),
            }
            // 后台结果落地后通知一次，下一帧 render 才会从缓存重建草稿。
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    pub(super) fn fetch_plugin_account(
        &mut self,
        plugin_id: String,
        show_loading: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.plugin_host.as_ref().map(Arc::clone) else {
            return;
        };
        if show_loading
            && let Some(draft) = self.plugins.draft.as_mut()
            && draft.id == plugin_id
        {
            draft.account_loading = true;
            draft.account_error = None;
        }
        let executor = cx.background_executor().clone();
        let expected_id = plugin_id.clone();
        self.plugins.account_task = Some(cx.spawn(async move |this, cx| {
            let result = executor
                .spawn(async move { host.render_page(&plugin_id, "account", None, None) })
                .await;
            let _ = this.update(cx, |panel, cx| {
                if !panel.snapshot.nav_is_settings {
                    panel.stop_plugin_account_poll();
                    return;
                }
                let Some(draft) = panel.plugins.draft.as_mut() else {
                    panel.plugins.account_poll = None;
                    return;
                };
                if draft.id != expected_id {
                    panel.plugins.account_poll = None;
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
                                && let Some((_, old)) =
                                    draft.account_qr_cache.replace((data, image))
                            {
                                cx.drop_image(old, None);
                            }
                        } else if let Some((_, old)) = draft.account_qr_cache.take() {
                            cx.drop_image(old, None);
                        }
                        let has_qr_now = poll_ms.is_some();
                        draft.account_blocks = blocks;
                        draft.account_error = None;
                        if had_qr && !has_qr_now {
                            panel.plugins.status =
                                Some("登录成功，正在同步插件状态与数据…".to_owned());
                            cx.emit(SettingsPanelEvent::PluginsChanged);
                        }
                        if let Some(ms) = poll_ms {
                            let poll_id = expected_id.clone();
                            let timer_exec = cx.background_executor().clone();
                            panel.plugins.account_poll = Some(cx.spawn(async move |this, cx| {
                                timer_exec.timer(Duration::from_millis(ms)).await;
                                let _ = this.update(cx, |panel, cx| {
                                    if panel.snapshot.nav_is_settings
                                        && panel
                                            .plugins
                                            .draft
                                            .as_ref()
                                            .is_some_and(|draft| draft.id == poll_id)
                                    {
                                        panel.fetch_plugin_account(poll_id, false, cx);
                                    }
                                });
                            }));
                        } else {
                            panel.plugins.account_poll = None;
                        }
                    }
                    Err(error) => {
                        draft.account_error = Some(error.to_string());
                        panel.plugins.account_poll = None;
                    }
                }
                cx.notify();
            });
        }));
    }

    pub(super) fn run_plugin_account_action(
        &mut self,
        plugin_id: String,
        action_id: String,
        label: String,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.plugin_host.as_ref().map(Arc::clone) else {
            return;
        };
        self.plugins.account_poll = None;
        let executor = cx.background_executor().clone();
        let target_plugin = plugin_id.clone();
        self.plugins.account_task = Some(cx.spawn(async move |this, cx| {
            let result = executor
                .spawn(async move { host.invoke_ui_action(&plugin_id, &action_id, "") })
                .await;
            let _ = this.update(cx, |panel, cx| {
                // 用户已离开该插件的账号页，迟到的结果不得回写状态，更不能触发刷新。
                if !panel.snapshot.nav_is_settings
                    || panel
                        .plugins
                        .draft
                        .as_ref()
                        .is_none_or(|draft| draft.id != target_plugin)
                {
                    return;
                }
                match result {
                    Ok(()) => {
                        panel.plugins.status = Some(format!("已执行「{label}」"));
                        cx.emit(SettingsPanelEvent::PluginsChanged);
                        panel.fetch_plugin_account(target_plugin, true, cx);
                    }
                    Err(error) => {
                        if let Some(draft) = panel.plugins.draft.as_mut() {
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
        let Some(host) = self.plugin_host.as_ref().map(Arc::clone) else {
            self.plugins.status = Some("插件运行时未启用".to_owned());
            cx.notify();
            return;
        };
        self.plugins.status = Some(format!("正在执行「{label}」…"));
        cx.notify();
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .spawn(async move { host.invoke_ui_action(&plugin_id, &action_id, "") })
                .await;
            let _ = this.update(cx, |panel, cx| {
                panel.plugins.status = Some(match result {
                    Ok(()) => format!("已执行「{label}」"),
                    Err(error) => format!("执行「{label}」失败：{error}"),
                });
                clear_draft_config_cache();
                panel.plugins.rows = load_rows(panel.plugin_host.as_deref());
                cx.emit(SettingsPanelEvent::PluginsChanged);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn set_plugin_setting_value(
        &mut self,
        key: &str,
        value: SettingValue,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self.plugins.draft.as_mut() else {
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
            self.plugins.status = Some(format!("设置保存失败：{error}"));
            cx.notify();
            return;
        }
        let Some(config_path) = config_path_for(self.plugin_host.as_deref(), &draft.id) else {
            return;
        };
        if let Err(error) = save_plugin_config(
            self.plugin_host.as_deref(),
            &draft.id,
            &config_path,
            &draft.config,
        ) {
            self.plugins.status = Some(format!("设置保存失败：{error}"));
        } else {
            clear_draft_config_cache();
            self.plugins.status = Some(format!("已保存「{}」", schema.label.pick("zh-CN")));
            cx.emit(SettingsPanelEvent::PluginsChanged);
        }
        cx.notify();
    }

    pub(super) fn save_plugin_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.plugins.draft.as_ref() else {
            return;
        };
        let plugin_id = draft.id.clone();
        let mut config = draft.config.clone();
        // 密钥值延后到后台线程写系统凭据库，避免同步调用 Keyring 阻塞界面线程。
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
                        self.plugins.status =
                            Some(format!("「{}」需要数字", schema.label.pick("zh-CN")));
                        cx.notify();
                        return;
                    };
                    SettingValue::Number(number)
                }
                _ => SettingValue::Text(raw),
            };
            if let Err(error) = config.set(schema, value) {
                self.plugins.status = Some(format!("设置保存失败：{error}"));
                cx.notify();
                return;
            }
        }
        let Some(config_path) = config_path_for(self.plugin_host.as_deref(), &plugin_id) else {
            return;
        };
        if let Err(error) = save_plugin_config(
            self.plugin_host.as_deref(),
            &plugin_id,
            &config_path,
            &config,
        ) {
            self.plugins.status = Some(format!("设置保存失败：{error}"));
            cx.notify();
            return;
        }
        // 配置已覆盖磁盘，下一次进入该插件时重新从缓存预取。
        clear_draft_config_cache();
        if let Some(draft_mut) = self.plugins.draft.as_mut() {
            draft_mut.config = config;
        }
        for input in &secret_inputs {
            input.update(cx, |state, cx| state.set_value("", window, cx));
        }
        self.plugins.status = Some("插件配置已保存".to_owned());
        cx.emit(SettingsPanelEvent::ShowToast("插件配置已保存".to_owned()));
        if secrets.is_empty() {
            cx.emit(SettingsPanelEvent::PluginsChanged);
        }
        self.plugins.rows = load_rows(self.plugin_host.as_deref());
        cx.notify();

        if secrets.is_empty() {
            return;
        }
        let host = self.plugin_host.as_ref().map(Arc::clone);
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .spawn(async move {
                    // 走宿主封装才能在写凭据后同步推进流缓存代次；索引记录也由宿主统一完成。
                    if let Some(host) = host {
                        let id = PluginId::parse(&plugin_id).map_err(|error| error.to_string())?;
                        for (key, value) in &secrets {
                            host.set_secret(&id, key, value)?;
                        }
                    } else {
                        let vault = KeyringVault::for_plugin(&plugin_id);
                        for (key, value) in &secrets {
                            vault.set(key, value)?;
                        }
                    }
                    Ok::<(), String>(())
                })
                .await;
            let _ = this.update(cx, |panel, cx| {
                match result {
                    Ok(()) => {
                        panel.plugins.status = Some("插件配置与凭据已保存".to_owned());
                        cx.emit(SettingsPanelEvent::PluginsChanged);
                    }
                    Err(error) => {
                        panel.plugins.status = Some(format!("凭据保存失败：{error}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 开始从输入框链接解析安装插件；成功发起时返回 `true` 以便弹窗关闭。
    pub(super) fn install_plugin(&mut self, cx: &mut Context<Self>) -> bool {
        if self.plugins.busy {
            return false;
        }
        let input = self
            .plugins
            .install_input
            .read(cx)
            .value()
            .trim()
            .to_owned();
        if input.is_empty() {
            self.plugins.status = Some("请先填写插件仓库链接或本地路径".to_owned());
            cx.notify();
            return false;
        }
        let remote = input.starts_with("http://")
            || input.starts_with("https://")
            || input.starts_with("github:")
            || input.starts_with("gitlab:")
            || input.starts_with("codeberg:")
            || input.starts_with("gitea:");
        self.start_plugin_prepare(input, remote, cx);
        true
    }

    pub(in crate::components::settings_panel) fn install_plugin_from_local_path(
        &mut self,
        path: &Path,
        cx: &mut Context<Self>,
    ) {
        if self.plugins.busy {
            return;
        }
        if self.snapshot.active_plugin_id.is_some() {
            cx.emit(SettingsPanelEvent::SelectPlugin(None));
        }
        self.start_plugin_prepare(path.to_string_lossy().into_owned(), false, cx);
    }

    pub(super) fn pick_local_plugin_file(&mut self, cx: &mut Context<Self>) {
        if self.plugins.busy {
            return;
        }
        // Windows 原生对话框不能在同一窗口同时选文件和文件夹，拆开两个按钮便于直接选压缩包。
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
                let _ = this.update(cx, |panel, cx| {
                    panel.start_plugin_prepare(path.to_string_lossy().into_owned(), false, cx);
                });
            }
        })
        .detach();
    }

    pub(super) fn pick_local_plugin_dir(&mut self, cx: &mut Context<Self>) {
        if self.plugins.busy {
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
                let _ = this.update(cx, |panel, cx| {
                    panel.start_plugin_prepare(path.to_string_lossy().into_owned(), false, cx);
                });
            }
        })
        .detach();
    }

    fn start_plugin_prepare(&mut self, input: String, remote: bool, cx: &mut Context<Self>) {
        let Some(root) = plugins_dir(self.plugin_host.as_deref()) else {
            self.plugins.status = Some("没有可写的插件目录".to_owned());
            cx.notify();
            return;
        };
        self.plugins.pending = None;
        self.plugins.busy = true;
        self.plugins.status = Some(if remote {
            "正在查询 Release 资产并下载校验…".to_owned()
        } else {
            "正在暂存并校验本地插件…".to_owned()
        });
        let executor = cx.background_executor().clone();
        self.plugins.plugin_task = Some(cx.spawn(async move |this, cx| {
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
            let _ = this.update(cx, |panel, cx| {
                panel.plugins.busy = false;
                match result {
                    Ok(pending) => {
                        panel.plugins.status = Some(if pending.is_upgrade() {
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
                        panel.plugins.pending = Some(pending);
                    }
                    Err(error) => {
                        panel.plugins.status = Some(format!("解析失败：{error}"));
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn check_plugin_update(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.plugins.busy {
            return;
        }
        let Some(root) = plugins_dir(self.plugin_host.as_deref()) else {
            return;
        };
        let plugin_dir = root.join(id);
        self.plugins.pending = None;
        self.plugins.busy = true;
        self.plugins.status = Some(format!("正在检查 {id} 的远端更新…"));
        let id_owned = id.to_owned();
        let executor = cx.background_executor().clone();
        self.plugins.plugin_task = Some(cx.spawn(async move |this, cx| {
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
            let _ = this.update(cx, |panel, cx| {
                panel.plugins.busy = false;
                match result {
                    Ok(PluginUpdateCheck::UpToDate { version }) => {
                        panel.plugins.status = Some(format!("{id_owned} 已是最新版本 v{version}"));
                    }
                    Ok(PluginUpdateCheck::Available(pending)) => {
                        if pending.id == id_owned {
                            panel.plugins.status = Some(format!(
                                "发现新版本 {} v{}，请确认权限变更后升级。",
                                pending.name, pending.version
                            ));
                            panel.plugins.pending = Some(*pending);
                        } else {
                            panel.plugins.status = Some(format!(
                                "检查更新失败：远端包 ID 为 {}，与当前插件 {id_owned} 不一致，已拒绝更新",
                                pending.id
                            ));
                        }
                    }
                    Err(error) => {
                        panel.plugins.status = Some(format!("检查更新失败：{error}"));
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn confirm_pending_plugin(&mut self, cx: &mut Context<Self>) {
        if self.plugins.busy {
            return;
        }
        let Some(pending) = self.plugins.pending.take() else {
            return;
        };
        let Some(root) = plugins_dir(self.plugin_host.as_deref()) else {
            return;
        };
        let is_upgrade = pending.is_upgrade();
        // 提交会写盘并重建插件索引，必须放到后台线程。
        self.plugins.busy = true;
        self.plugins.status = Some("正在提交安装…".to_owned());
        let executor = cx.background_executor().clone();
        let host = self.plugin_host.as_ref().map(Arc::clone);
        self.plugins.plugin_task = Some(cx.spawn(async move |this, cx| {
            let result = executor
                .spawn(async move {
                    let installed = capstan_pkg::commit_prepared_plugin(pending, &root);
                    if let (Ok(installed), Some(host)) = (&installed, host.as_ref()) {
                        // 先标停用再刷新，防止未获授权的新插件在窗口期内被实例化。
                        if !is_upgrade && let Ok(id) = PluginId::parse(installed.id.clone()) {
                            let _ = host.mark_disabled(&id);
                        }
                        let _ = host.refresh();
                    }
                    installed
                })
                .await;
            let _ = this.update(cx, |panel, cx| {
                panel.plugins.busy = false;
                clear_draft_config_cache();
                match result {
                    Ok(installed) => {
                        panel.plugins.rows = load_rows(panel.plugin_host.as_deref());
                        panel.plugins.draft_dirty = true;
                        panel.plugins.status = Some(if is_upgrade {
                            format!("已升级插件：{} v{}", installed.name, installed.version)
                        } else {
                            format!(
                                "已安装插件：{} v{}（默认停用，请点击「启用」激活）",
                                installed.name, installed.version
                            )
                        });
                        cx.emit(SettingsPanelEvent::PluginsChanged);
                    }
                    Err(error) => {
                        panel.plugins.status = Some(format!("提交安装失败（已回滚）：{error}"));
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn cancel_pending_plugin(&mut self, cx: &mut Context<Self>) {
        self.plugins.pending = None;
        self.plugins.status = Some("已取消安装并清理暂存目录".to_owned());
        cx.notify();
    }

    pub(super) fn set_plugin_enabled(&mut self, id: &str, enabled: bool, cx: &mut Context<Self>) {
        if self.plugins.busy {
            return;
        }
        let Some(host) = self.plugin_host.as_ref().map(Arc::clone) else {
            return;
        };
        let Ok(parsed_id) = PluginId::parse(id) else {
            return;
        };
        self.plugins.busy = true;
        self.plugins.status = Some(if enabled {
            format!("正在校验并加载插件 {parsed_id} 的 WASM 组件…")
        } else {
            format!("正在停用插件 {parsed_id}…")
        });
        let executor = cx.background_executor().clone();
        self.plugins.plugin_task = Some(cx.spawn(async move |this, cx| {
            let result = executor
                .spawn(async move {
                    let outcome = host.set_enabled(&parsed_id, enabled);
                    // 启停会改变可用解码格式（`.tak` 等），必须同步给曲库的可播性判定。
                    host.sync_decoder_formats();
                    (host, parsed_id, outcome)
                })
                .await;
            let _ = this.update(cx, |panel, cx| {
                panel.plugins.busy = false;
                let (host, parsed_id, outcome) = result;
                clear_draft_config_cache();
                match outcome {
                    Ok(()) => {
                        panel.plugins.status = Some(if enabled {
                            format!("已启用插件 {parsed_id}（WASM 校验通过）")
                        } else {
                            format!("已停用插件 {parsed_id}")
                        });
                        panel.plugins.draft_dirty = true;
                        cx.emit(SettingsPanelEvent::PluginsChanged);
                    }
                    Err(error) => {
                        panel.plugins.status = Some(if enabled {
                            format!("启用插件 {parsed_id} 失败：{error}")
                        } else {
                            format!("停用失败：{error}")
                        });
                    }
                }
                panel.plugins.rows = load_rows(Some(&host));
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn uninstall_plugin(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.plugins.busy {
            return;
        }
        let Some(host) = self.plugin_host.as_ref().map(Arc::clone) else {
            return;
        };
        let Ok(parsed_id) = PluginId::parse(id) else {
            return;
        };
        let target = id.to_owned();
        self.plugins.busy = true;
        self.plugins.status = Some(format!("正在卸载插件 {parsed_id}…"));
        let executor = cx.background_executor().clone();
        self.plugins.plugin_task = Some(cx.spawn(async move |this, cx| {
            let result = executor
                .spawn(async move {
                    let outcome = host.uninstall(&parsed_id, true);
                    host.sync_decoder_formats();
                    (host, parsed_id, outcome)
                })
                .await;
            let _ = this.update(cx, |panel, cx| {
                panel.plugins.busy = false;
                let (host, parsed_id, outcome) = result;
                clear_draft_config_cache();
                match outcome {
                    Ok(_) => {
                        panel.plugins.status =
                            Some(format!("已卸载插件 {parsed_id}（并清理数据目录与凭据项）"));
                        if panel
                            .plugins
                            .draft
                            .as_ref()
                            .is_some_and(|draft| draft.id == target)
                        {
                            panel.take_plugin_draft_checked(cx);
                            panel.stop_plugin_account_poll();
                        }
                        cx.emit(SettingsPanelEvent::PluginUninstalled(target));
                        cx.emit(SettingsPanelEvent::PluginsChanged);
                    }
                    Err(error) => {
                        panel.plugins.status = Some(format!("卸载失败：{error}"));
                    }
                }
                panel.plugins.rows = load_rows(Some(&host));
                cx.notify();
            });
        }));
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::{DRAFT_CONFIG_EPOCH, clear_draft_config_cache, draft_config_state};

    #[test]
    fn clearing_config_cache_discards_inflight_results() {
        let epoch = DRAFT_CONFIG_EPOCH.load(Ordering::Acquire);
        clear_draft_config_cache();
        // 代次推进后，此前发起的后台加载结果不会再写回缓存。
        assert_ne!(epoch, DRAFT_CONFIG_EPOCH.load(Ordering::Acquire));
        assert!(draft_config_state("community.missing").is_none());
    }
}
