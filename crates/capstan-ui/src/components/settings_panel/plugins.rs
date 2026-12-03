//! 设置页的插件管理区：独立仓库 Release 安装、安装前权限确认卡、检查更新与权限 diff 二次确认、
//! 安全模式提示、启用前 WASM 校验与熔断状态展示，以及基于 `plugins-data/<id>/config.json` 的声明式设置表单。

use std::path::PathBuf;

use super::appearance::{block_row, section};
use super::*;
use capstan_pkg::{PendingPluginInstall, PluginUpdateCheck};
use capstan_plugin_api::{API_VERSION, Permission, PluginId, SettingKind, SettingValue};
use capstan_plugin_host::{
    KeyringVault, PluginConfig, PluginHostManager, PluginRuntimeState, PluginSummary, SecretVault,
};

const HOST_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Debug)]
pub(super) struct PluginRow {
    pub id: String,
    pub name: String,
    pub version: String,
    pub enabled: bool,
    pub permissions: String,
    pub settings_count: usize,
    pub can_check_update: bool,
    pub runtime_state: PluginRuntimeState,
}

pub(super) struct PluginDraft {
    pub id: String,
    pub name: String,
    pub schemas: Vec<capstan_plugin_api::SettingSchema>,
    pub config: PluginConfig,
    pub inputs: Vec<(String, Entity<InputState>)>,
}

pub(super) fn plugins_dir(host: Option<&PluginHostManager>) -> Option<PathBuf> {
    if let Some(host) = host {
        return Some(host.plugins_dir().to_path_buf());
    }
    capstan_store::persist::data_dir().map(|dir| dir.join("plugins"))
}

pub(super) fn config_path_for(host: Option<&PluginHostManager>, id: &str) -> Option<PathBuf> {
    if let Some(host) = host {
        return Some(host.config_path_for(id));
    }
    capstan_store::persist::data_dir()
        .map(|dir| dir.join("plugins-data").join(id).join("config.json"))
}

fn row_from_summary(summary: PluginSummary) -> PluginRow {
    PluginRow {
        id: summary.id,
        name: summary.name,
        version: summary.version,
        enabled: summary.enabled,
        permissions: summary.permissions,
        settings_count: summary.settings_count,
        can_check_update: summary.can_check_update,
        runtime_state: summary.runtime_state,
    }
}

pub(super) fn load_rows(host: Option<&PluginHostManager>) -> Vec<PluginRow> {
    let Some(host) = host else {
        return Vec::new();
    };
    host.list_summaries()
        .into_iter()
        .map(row_from_summary)
        .collect()
}

pub(super) fn plugin_section(
    host: Option<&PluginHostManager>,
    input: &Entity<InputState>,
    rows: &[PluginRow],
    pending: Option<&PendingPluginInstall>,
    installing: bool,
    status: Option<&str>,
    panel: &Entity<SettingsPanel>,
) -> Div {
    let install_panel = panel.clone();
    let pick_panel = panel.clone();
    let install_btn = button_shell("plugin-install", ButtonKind::Primary)
        .when(installing, |button| button.opacity(0.55))
        .on_click(move |_, _, cx| {
            install_panel.update(cx, SettingsPanel::install_plugin);
        })
        .child(if installing {
            "解析中…"
        } else {
            "解析安装"
        });
    let pick_btn = button_shell("plugin-pick-local", ButtonKind::Ghost)
        .when(installing, |button| button.opacity(0.55))
        .on_click(move |_, _, cx| {
            pick_panel.update(cx, SettingsPanel::pick_local_plugin);
        })
        .child("选择本地包");

    let mut block = section("Plugins", "插件");

    if let Some(host) = host
        && host.safe_mode().enabled
    {
        let reason = host
            .safe_mode()
            .reason
            .as_deref()
            .unwrap_or("已启用安全模式");
        block = block.child(block_row(
            div()
                .w_full()
                .p(px(theme::GAP_SM))
                .rounded(px(theme::radius_sm()))
                .border_1()
                .border_color(theme::accent())
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text())
                .child(format!(
                    "安全模式已开启（{reason}）：全部第三方插件已暂停，仍可卸载或调整设置。"
                )),
        ));
    }

    block = block.child(block_row(
        div()
            .flex()
            .flex_col()
            .gap(px(theme::GAP_SM))
            .child(
                div()
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_muted())
                    .child("插件运行在 WASM 沙箱中，按清单最小权限门控。支持独立插件仓库 Release 链接或本地 .capstan-pkg，解析后会先展示权限确认卡再落盘。"),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(theme::GAP_SM))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h(px(crate::common::button::BTN_H))
                            .px(px(theme::GAP_SM))
                            .flex()
                            .items_center()
                            .border_1()
                            .border_color(theme::border())
                            .rounded(px(theme::radius_sm()))
                            .child(Input::new(input).appearance(false).cleanable(false)),
                    )
                    .child(install_btn)
                    .child(pick_btn),
            ),
    ));

    if let Some(pending) = pending {
        block = block.child(block_row(pending_confirm_card(pending, panel)));
    }

    if rows.is_empty() {
        block = block.child(block_row(
            div()
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_muted())
                .child("还没有安装插件。可以粘贴独立插件仓库链接，或导入 .capstan-pkg / 目录。"),
        ));
    } else {
        for row in rows {
            block = block.child(block_row(plugin_row_view(row, installing, panel)));
        }
    }

    if let Some(status) = status {
        block = block.child(block_row(
            div()
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_muted())
                .child(status.to_owned()),
        ));
    }
    block
}

fn pending_confirm_card(pending: &PendingPluginInstall, panel: &Entity<SettingsPanel>) -> Div {
    let confirm_panel = panel.clone();
    let cancel_panel = panel.clone();
    let heading = match &pending.existing_version {
        Some(old) => format!(
            "升级确认卡 · {}（v{old} → v{}）",
            pending.name, pending.version
        ),
        None => format!("安装确认卡 · {} v{}", pending.name, pending.version),
    };
    let sha_short: String = pending.sha256.chars().take(16).collect();
    let sha_line = format!(
        "SHA-256：{sha_short}…（{}）",
        if pending.sha256_verified {
            "已通过 Release SHA256SUMS 校验"
        } else {
            "已记录本地摘要"
        }
    );

    let mut card = div()
        .w_full()
        .p(px(theme::GAP_MD))
        .rounded(px(theme::radius_sm()))
        .border_1()
        .border_color(theme::accent())
        .flex()
        .flex_col()
        .gap(px(theme::GAP_XS))
        .child(
            div()
                .text_size(px(theme::FONT_BODY))
                .font_weight(theme::WEIGHT_SUBTITLE)
                .text_color(theme::text())
                .child(heading),
        )
        .child(
            div()
                .text_size(px(theme::FONT_MICRO))
                .text_color(theme::text_muted())
                .child(format!("ID：{} · 来源：{}", pending.id, pending.source_url)),
        )
        .child(
            div()
                .text_size(px(theme::FONT_MICRO))
                .text_color(theme::text_muted())
                .child(sha_line),
        );

    let permissions: Vec<Permission> = pending.permissions.iter().collect();
    let mut perm_box = div()
        .flex()
        .flex_col()
        .gap(px(2.))
        .pt(px(theme::GAP_XS))
        .child(
            div()
                .text_size(px(theme::FONT_CAPTION))
                .font_weight(theme::WEIGHT_SUBTITLE)
                .text_color(theme::text())
                .child("声明权限明细："),
        );
    if permissions.is_empty() {
        perm_box = perm_box.child(
            div()
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_muted())
                .child("· 无特殊权限（纯沙箱计算）"),
        );
    } else {
        for permission in permissions {
            let detail = if permission == Permission::Network {
                let domains = pending
                    .permissions
                    .network_domains()
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("、");
                format!("· {} [{}]", permission.label_zh(), domains)
            } else {
                format!("· {}", permission.label_zh())
            };
            perm_box = perm_box.child(
                div()
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_muted())
                    .child(detail),
            );
        }
    }
    card = card.child(perm_box);

    if let Some(delta) = &pending.permission_delta
        && delta.requires_confirmation()
    {
        card = card.child(
            div()
                .pt(px(theme::GAP_XS))
                .text_size(px(theme::FONT_CAPTION))
                .font_weight(theme::WEIGHT_SUBTITLE)
                .text_color(theme::accent())
                .child(format!(
                    "新增敏感权限变更（需二次确认）：{}",
                    delta.summary()
                )),
        );
    }

    let confirm_label = if pending.is_upgrade() {
        "确认升级"
    } else {
        "确认安装"
    };
    card.child(
        div()
            .pt(px(theme::GAP_SM))
            .flex()
            .items_center()
            .gap(px(theme::GAP_SM))
            .child(
                button_shell("plugin-confirm-commit", ButtonKind::Primary)
                    .on_click(move |_, _, cx| {
                        confirm_panel.update(cx, SettingsPanel::confirm_pending_plugin);
                    })
                    .child(confirm_label),
            )
            .child(
                button_shell("plugin-confirm-cancel", ButtonKind::Ghost)
                    .on_click(move |_, _, cx| {
                        cancel_panel.update(cx, SettingsPanel::cancel_pending_plugin);
                    })
                    .child("取消"),
            ),
    )
}

fn plugin_row_view(row: &PluginRow, busy: bool, panel: &Entity<SettingsPanel>) -> Div {
    let toggle_panel = panel.clone();
    let remove_panel = panel.clone();
    let update_panel = panel.clone();
    let settings_panel = panel.clone();
    let id = row.id.clone();
    let settings_id = row.id.clone();
    let toggle_id = row.id.clone();
    let update_id = row.id.clone();
    let enabled = row.enabled;
    let is_load_error = matches!(row.runtime_state, PluginRuntimeState::LoadError(_));
    let is_safe_mode = matches!(row.runtime_state, PluginRuntimeState::SafeModeDisabled);

    let (status_label, status_color, detail_error) = match &row.runtime_state {
        PluginRuntimeState::Ready => ("已启用", theme::accent(), None),
        PluginRuntimeState::Disabled => ("已停用", theme::text_faint(), None),
        PluginRuntimeState::SafeModeDisabled => ("安全模式暂停", theme::text_muted(), None),
        PluginRuntimeState::Tripped { reason, failures } => (
            "已熔断",
            theme::accent(),
            Some(format!("连续异常 {failures} 次：{reason}")),
        ),
        PluginRuntimeState::LoadError(error) => ("加载异常", theme::accent(), Some(error.clone())),
    };

    let toggle_label = if enabled { "停用" } else { "确认并启用" };
    let toggle = button_shell(
        format!("plugin-toggle-{}", row.id),
        if enabled {
            ButtonKind::Ghost
        } else {
            ButtonKind::Secondary
        },
    )
    .when(busy || is_safe_mode, |button| button.opacity(0.55))
    .on_click(move |_, _, cx| {
        if !is_safe_mode {
            toggle_panel.update(cx, |panel, cx| {
                panel.set_plugin_enabled(&toggle_id, !enabled, cx);
            });
        }
    })
    .child(toggle_label);

    let remove = button_shell(format!("plugin-remove-{}", row.id), ButtonKind::Ghost)
        .on_click(move |_, _, cx| {
            remove_panel.update(cx, |panel, cx| {
                panel.uninstall_plugin(&id, cx);
            });
        })
        .child("卸载");

    let mut container = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(theme::GAP_XS))
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(theme::GAP_MD))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(theme::GAP_SM))
                        .child(
                            div()
                                .text_size(px(theme::FONT_BODY))
                                .font_weight(theme::WEIGHT_SUBTITLE)
                                .text_color(theme::text())
                                .child(row.name.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(theme::FONT_CAPTION))
                                .text_color(theme::text_muted())
                                .child(format!("v{}", row.version)),
                        )
                        .child(
                            div()
                                .text_size(px(theme::FONT_CAPTION))
                                .text_color(status_color)
                                .child(status_label),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(theme::GAP_XS))
                        .children(row.can_check_update.then(|| {
                            button_shell(format!("plugin-update-{}", row.id), ButtonKind::Ghost)
                                .when(busy, |button| button.opacity(0.55))
                                .on_click(move |_, _, cx| {
                                    update_panel.update(cx, |panel, cx| {
                                        panel.check_plugin_update(&update_id, cx);
                                    });
                                })
                                .child("检查更新")
                        }))
                        .children((row.settings_count > 0 && !is_load_error).then(|| {
                            button_shell(format!("plugin-settings-{}", row.id), ButtonKind::Ghost)
                                .on_click(move |_, window, cx| {
                                    open_plugin_settings(&settings_panel, &settings_id, window, cx);
                                })
                                .child("设置")
                        }))
                        .children((!is_load_error).then_some(toggle))
                        .child(remove),
                ),
        )
        .child(
            div()
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_muted())
                .child(format!(
                    "{} · {} 项设置",
                    if row.permissions.is_empty() {
                        "无权限"
                    } else {
                        &row.permissions
                    },
                    row.settings_count
                )),
        )
        .child(
            div()
                .text_size(px(theme::FONT_MICRO))
                .text_color(theme::text_faint())
                .truncate()
                .child(row.id.clone()),
        );

    if let Some(error) = detail_error {
        container = container.child(
            div()
                .text_size(px(theme::FONT_MICRO))
                .text_color(theme::accent())
                .child(error),
        );
    }
    container
}

fn value_text(value: Option<&SettingValue>) -> String {
    match value {
        Some(SettingValue::Bool(value)) => (if *value { "开启" } else { "关闭" }).to_owned(),
        Some(SettingValue::Number(value)) => value.to_string(),
        Some(SettingValue::Text(value)) => value.clone(),
        None => "未设置".to_owned(),
    }
}

fn open_plugin_settings(
    panel: &Entity<SettingsPanel>,
    id: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let Ok(plugin_id) = PluginId::parse(id) else {
        return;
    };
    let host = panel.read(cx).plugin_host.clone();
    let Some(host) = host else {
        return;
    };
    let Ok((plugin, config)) = host.load_config(&plugin_id) else {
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
            let value = config
                .get(&schema.key)
                .map(|value| value_text(Some(value)))
                .unwrap_or_default();
            let value = if matches!(schema.kind, SettingKind::Secret) {
                String::new()
            } else {
                value
            };
            (
                schema.key.clone(),
                cx.new(|cx| InputState::new(window, cx).default_value(value)),
            )
        })
        .collect();
    let draft = PluginDraft {
        id: plugin.id().to_string(),
        name: plugin.manifest.name.clone(),
        schemas: plugin.manifest.settings.clone(),
        config,
        inputs,
    };
    panel.update(cx, |this, _| this.plugin_draft = Some(draft));
    let dialog_panel = panel.clone();
    let save_panel = panel.clone();
    window.open_dialog(cx, move |dialog, _window, cx| {
        let state = dialog_panel.read(cx);
        let Some(draft) = state.plugin_draft.as_ref() else {
            return dialog.title("插件设置").child("没有可编辑的设置");
        };
        let schemas = draft.schemas.clone();
        let config = draft.config.clone();
        let inputs = draft.inputs.clone();
        let plugin_id = draft.id.clone();
        let name = draft.name.clone();
        let mut body = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(theme::GAP_MD));
        for schema in schemas {
            let key = schema.key.clone();
            let label = schema.label.pick("zh-CN").to_owned();
            let mut row = div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(theme::GAP_MD))
                .child(
                    div()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(theme::FONT_CAPTION))
                                .text_color(theme::text())
                                .child(label),
                        )
                        .child(
                            div()
                                .text_size(px(theme::FONT_MICRO))
                                .text_color(theme::text_faint())
                                .child(key.clone()),
                        ),
                );
            match schema.kind.clone() {
                SettingKind::Toggle => {
                    let current = matches!(config.get(&key), Some(SettingValue::Bool(true)));
                    let toggle_panel = dialog_panel.clone();
                    let toggle_key = key.clone();
                    row = row.child(
                        button_shell(
                            format!("plugin-setting-{plugin_id}-{key}"),
                            ButtonKind::Secondary,
                        )
                        .on_click(move |_, _, cx| {
                            toggle_panel.update(cx, |panel, cx| {
                                panel.set_plugin_setting_value(
                                    &toggle_key,
                                    SettingValue::Bool(!current),
                                    cx,
                                );
                            });
                        })
                        .child(if current { "开启" } else { "关闭" }),
                    );
                }
                SettingKind::Select { options } => {
                    let current = config.get(&key).cloned();
                    let mut choices = div().flex().gap(px(4.));
                    for option in options {
                        let selected = matches!(&current, Some(SettingValue::Text(value)) if value == &option.value);
                        let select_panel = dialog_panel.clone();
                        let select_key = key.clone();
                        let value = option.value.clone();
                        choices = choices.child(
                            button_shell(
                                format!("plugin-setting-{plugin_id}-{key}-{value}"),
                                if selected {
                                    ButtonKind::Primary
                                } else {
                                    ButtonKind::Ghost
                                },
                            )
                            .on_click(move |_, _, cx| {
                                select_panel.update(cx, |panel, cx| {
                                    panel.set_plugin_setting_value(
                                        &select_key,
                                        SettingValue::Text(value.clone()),
                                        cx,
                                    );
                                });
                            })
                            .child(option.label.pick("zh-CN").to_owned()),
                        );
                    }
                    row = row.child(choices);
                }
                SettingKind::Text { .. } | SettingKind::Secret | SettingKind::Number { .. } => {
                    if let Some((_, input)) = inputs.iter().find(|(input_key, _)| input_key == &key)
                    {
                        row = row.child(
                            div()
                                .w(px(220.))
                                .h(px(crate::common::button::BTN_H))
                                .px(px(theme::GAP_SM))
                                .flex()
                                .items_center()
                                .border_1()
                                .border_color(theme::border())
                                .rounded(px(theme::radius_sm()))
                                .child(Input::new(input).appearance(false).cleanable(false)),
                        );
                    }
                }
                SettingKind::ActionButton { .. } => {
                    row = row.child(
                        div()
                            .text_size(px(theme::FONT_CAPTION))
                            .text_color(theme::text_muted())
                            .child("按钮动作需在插件页面执行"),
                    );
                }
            }
            body = body.child(row);
        }
        body = body.child(
            div()
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_muted())
                .child("普通设置保存在 plugins-data/<id>/config.json（升级保留）；凭据项仅写入系统凭据库。"),
        );
        let ok_panel = save_panel.clone();
        dialog
            .title(format!("插件设置 · {name}"))
            .child(body)
            .on_ok(move |_, _, cx| {
                let panel = ok_panel.clone();
                panel.update(cx, SettingsPanel::save_plugin_settings);
                false
            })
    });
}

impl SettingsPanel {
    pub(super) fn set_plugin_setting_value(
        &mut self,
        key: &str,
        value: SettingValue,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self.plugin_draft.as_mut() else {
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
            self.plugin_status = Some(format!("设置保存失败：{error}"));
            cx.notify();
            return;
        }
        let Some(config_path) = config_path_for(self.plugin_host.as_deref(), &draft.id) else {
            return;
        };
        if let Err(error) = draft.config.save(&config_path) {
            self.plugin_status = Some(format!("设置保存失败：{error}"));
        } else {
            self.plugin_status = Some(format!("已保存「{}」", schema.label.pick("zh-CN")));
        }
        cx.notify();
    }

    pub(super) fn save_plugin_settings(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = self.plugin_draft.as_ref() else {
            return;
        };
        let mut config = draft.config.clone();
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
                    let vault = KeyringVault::for_plugin(&draft.id);
                    if let Err(error) = vault.set(key, &raw) {
                        self.plugin_status = Some(format!("凭据保存失败：{error}"));
                        cx.notify();
                        return;
                    }
                    continue;
                }
                SettingKind::Number { .. } => {
                    let Ok(number) = raw.parse::<f64>() else {
                        self.plugin_status =
                            Some(format!("「{}」需要数字", schema.label.pick("zh-CN")));
                        cx.notify();
                        return;
                    };
                    SettingValue::Number(number)
                }
                _ => SettingValue::Text(raw),
            };
            if let Err(error) = config.set(schema, value) {
                self.plugin_status = Some(format!("设置保存失败：{error}"));
                cx.notify();
                return;
            }
        }
        let Some(config_path) = config_path_for(self.plugin_host.as_deref(), &draft.id) else {
            return;
        };
        if let Err(error) = config.save(&config_path) {
            self.plugin_status = Some(format!("设置保存失败：{error}"));
        } else {
            self.plugin_status = Some("插件设置已保存".to_owned());
        }
        self.plugins = load_rows(self.plugin_host.as_deref());
        self.plugin_draft = None;
        cx.notify();
    }

    pub(super) fn install_plugin(&mut self, cx: &mut Context<Self>) {
        if self.installing_plugin {
            return;
        }
        let input = self.plugin_input.read(cx).value().trim().to_owned();
        if input.is_empty() {
            self.plugin_status = Some("请先填写插件仓库链接或本地路径".to_owned());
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

    pub(super) fn pick_local_plugin(&mut self, cx: &mut Context<Self>) {
        if self.installing_plugin {
            return;
        }
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: true,
            multiple: false,
            prompt: Some(SharedString::from("导入插件")),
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
            self.plugin_status = Some("没有可写的插件目录".to_owned());
            cx.notify();
            return;
        };
        self.pending_plugin = None;
        self.installing_plugin = true;
        self.plugin_status = Some(if remote {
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
            let _ = this.update(cx, |panel, cx| {
                panel.installing_plugin = false;
                match result {
                    Ok(pending) => {
                        panel.plugin_status = Some(if pending.is_upgrade() {
                            format!(
                                "已暂存 {} v{}，请核对上方升级确认卡后提交。",
                                pending.name, pending.version
                            )
                        } else {
                            format!(
                                "已暂存 {} v{}，请核对上方权限确认卡后安装。",
                                pending.name, pending.version
                            )
                        });
                        panel.pending_plugin = Some(pending);
                    }
                    Err(error) => {
                        panel.plugin_status = Some(format!("解析失败：{error}"));
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn check_plugin_update(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.installing_plugin {
            return;
        }
        let Some(root) = plugins_dir(self.plugin_host.as_deref()) else {
            return;
        };
        let plugin_dir = root.join(id);
        self.pending_plugin = None;
        self.installing_plugin = true;
        self.plugin_status = Some(format!("正在检查 {id} 的远端更新…"));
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
            let _ = this.update(cx, |panel, cx| {
                panel.installing_plugin = false;
                match result {
                    Ok(PluginUpdateCheck::UpToDate { version }) => {
                        panel.plugin_status = Some(format!("{id_owned} 已是最新版本 v{version}"));
                    }
                    Ok(PluginUpdateCheck::Available(pending)) => {
                        panel.plugin_status = Some(format!(
                            "发现新版本 {} v{}，请确认权限变更后升级。",
                            pending.name, pending.version
                        ));
                        panel.pending_plugin = Some(*pending);
                    }
                    Err(error) => {
                        panel.plugin_status = Some(format!("检查更新失败：{error}"));
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn confirm_pending_plugin(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_plugin.take() else {
            return;
        };
        let Some(root) = plugins_dir(self.plugin_host.as_deref()) else {
            return;
        };
        let is_upgrade = pending.is_upgrade();
        match capstan_pkg::commit_prepared_plugin(pending, &root) {
            Ok(installed) => {
                if let Some(host) = &self.plugin_host {
                    let _ = host.refresh();
                    if !is_upgrade && let Ok(id) = PluginId::parse(installed.id.clone()) {
                        let _ = host.mark_disabled(&id);
                    }
                }
                self.plugins = load_rows(self.plugin_host.as_deref());
                self.plugin_status = Some(if is_upgrade {
                    format!("已升级插件：{} v{}", installed.name, installed.version)
                } else {
                    format!(
                        "已安装插件：{} v{}（默认停用，请点击「确认并启用」激活）",
                        installed.name, installed.version
                    )
                });
            }
            Err(error) => {
                self.plugin_status = Some(format!("提交安装失败（已回滚）：{error}"));
            }
        }
        cx.notify();
    }

    pub(super) fn cancel_pending_plugin(&mut self, cx: &mut Context<Self>) {
        // Drop 自动清理暂存目录与临时压缩包。
        self.pending_plugin = None;
        self.plugin_status = Some("已取消安装并清理暂存目录".to_owned());
        cx.notify();
    }

    pub(super) fn set_plugin_enabled(&mut self, id: &str, enabled: bool, cx: &mut Context<Self>) {
        let Some(host) = self.plugin_host.clone() else {
            return;
        };
        let Ok(id) = PluginId::parse(id) else {
            return;
        };
        if !enabled {
            match host.set_enabled(&id, false) {
                Ok(()) => self.plugin_status = Some(format!("已停用插件 {id}")),
                Err(error) => self.plugin_status = Some(format!("停用失败：{error}")),
            }
            self.plugins = load_rows(Some(&host));
            cx.notify();
            return;
        }
        // 启用时会编译并校验 WASM Component，放到后台线程避免阻塞 UI 渲染帧。
        self.installing_plugin = true;
        self.plugin_status = Some(format!("正在校验并加载插件 {id} 的 WASM 组件…"));
        let executor = cx.background_executor().clone();
        self.plugin_task = Some(cx.spawn(async move |this, cx| {
            let result = executor
                .spawn(async move {
                    let outcome = host.set_enabled(&id, true);
                    (host, id, outcome)
                })
                .await;
            let _ = this.update(cx, |panel, cx| {
                panel.installing_plugin = false;
                let (host, id, outcome) = result;
                match outcome {
                    Ok(()) => {
                        panel.plugin_status = Some(format!("已启用插件 {id}（WASM 校验通过）"));
                    }
                    Err(error) => {
                        panel.plugin_status = Some(format!("启用插件 {id} 失败：{error}"));
                    }
                }
                panel.plugins = load_rows(Some(&host));
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn uninstall_plugin(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(host) = &self.plugin_host else {
            return;
        };
        let Ok(id) = PluginId::parse(id) else {
            return;
        };
        match host.uninstall(&id, true) {
            Ok(_) => {
                self.plugin_status = Some(format!("已卸载插件 {id}（并清理数据目录与凭据项）"));
            }
            Err(error) => {
                self.plugin_status = Some(format!("卸载失败：{error}"));
            }
        }
        self.plugins = load_rows(Some(host));
        cx.notify();
    }
}
