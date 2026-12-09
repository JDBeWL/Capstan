//! 插件中心内的单插件整页客制化与账号配置子视图。
//! 将账号登录（二维码与自动轮询）、分组声明式客制化项与权限诊断路径展开在完整页面内。

use std::sync::Arc;

use capstan_plugin_api::ui::{BannerTone, Block};
use capstan_plugin_api::{SettingKind, SettingSchema, SettingValue};

use super::{
    BadgeTone, CONTENT_MAX_W, PluginCenterView, PluginDraft, PluginRow, config_path_for,
    log_path_for, pending_confirm_card, runtime_state_badge, status_pill,
};
use crate::common::button::{ButtonKind, button_shell};
use crate::components::source_switcher::plugin_brand_icon;
use crate::icon::{Glyph, icon_inherit};
use crate::platform::*;
use crate::shell::MusicSource;
use crate::theme;

impl PluginCenterView {
    pub(super) fn render_detail_header(&self, plugin_id: &str) -> Div {
        let back_shell = self.shell.clone();
        let row = self.rows.iter().find(|entry| entry.id == plugin_id);
        let title = row.map_or_else(|| plugin_id.to_owned(), |entry| entry.name.clone());
        let subtitle = row.map_or("插件详情", |entry| {
            if entry.is_music_source {
                "音乐来源客制化与账号"
            } else {
                "扩展配置与详情"
            }
        });

        div()
            .flex_none()
            .w_full()
            .max_w(px(CONTENT_MAX_W))
            .mx_auto()
            .flex()
            .flex_col()
            .gap(px(theme::GAP_SM))
            .pt(px(theme::GAP_LG))
            .pb(px(theme::GAP_MD))
            .px(px(theme::PAGE_PAD))
            .child(
                div().flex().items_center().child(
                    button_shell("pc-detail-back", ButtonKind::Ghost)
                        .on_click(move |_, _, cx| {
                            back_shell.update(cx, |shell, cx| {
                                shell.set_plugin_center_target(None, cx);
                            });
                        })
                        .child(icon_inherit(Glyph::ArrowLeft, 15.))
                        .child("返回插件中心"),
                ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(crate::common::section::eyebrow(subtitle))
                    .child(crate::common::section::page_title(title)),
            )
    }

    pub(super) fn render_detail_body(&self, plugin_id: &str, cx: &mut Context<Self>) -> Div {
        let entity = cx.entity();
        let mut body = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(theme::GAP_LG))
            .px(px(theme::PAGE_PAD))
            .pb(px(theme::GAP_XL + theme::GAP_MD));

        let Some(row) = self.rows.iter().find(|entry| entry.id == plugin_id) else {
            return body.child(
                div()
                    .w_full()
                    .p(px(theme::GAP_LG))
                    .rounded(px(theme::radius_md()))
                    .bg(theme::panel())
                    .border_1()
                    .border_color(theme::border())
                    .text_size(px(theme::FONT_BODY))
                    .text_color(theme::text_muted())
                    .child(format!("未找到插件 {plugin_id}，可能已被卸载或尚未加载。")),
            );
        };

        let is_active_source = self.shell.read(cx).active_source().plugin_id() == Some(plugin_id);
        body = body.child(self.render_hero_card(row, is_active_source, &entity));

        if let Some(pending) = self.pending.as_ref()
            && pending.id == plugin_id
        {
            body = body.child(pending_confirm_card(pending, &entity));
        }

        if let Some(status) = self.status.as_deref() {
            body = body.child(
                div()
                    .w_full()
                    .px(px(theme::GAP_MD))
                    .py(px(theme::GAP_SM))
                    .rounded(px(theme::radius_sm()))
                    .bg(theme::elevated())
                    .border_1()
                    .border_color(theme::border())
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_muted())
                    .child(status.to_owned()),
            );
        }

        if let Some(draft) = self.draft.as_ref().filter(|draft| draft.id == plugin_id) {
            if draft.has_account_ui {
                body = body.child(render_account_card(draft, &entity));
            }
            body = body.child(render_settings_groups(draft, &entity));
        } else if !row.enabled {
            body = body.child(
                div()
                    .w_full()
                    .p(px(theme::GAP_MD))
                    .rounded(px(theme::radius_md()))
                    .bg(theme::panel())
                    .border_1()
                    .border_color(theme::border())
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_muted())
                    .child("插件当前处于停用状态，启用后即可登录账号与使用全部客制化能力。"),
            );
        }

        body = body.child(self.render_diagnostics_card(row));
        body
    }

    fn render_hero_card(
        &self,
        row: &PluginRow,
        is_active_source: bool,
        entity: &Entity<Self>,
    ) -> Div {
        let ready = row.is_ready();
        let busy = self.busy;
        let is_safe_mode = matches!(
            row.runtime_state,
            capstan_plugin_host::PluginRuntimeState::SafeModeDisabled
        );
        let (state_label, state_tone, detail_error) = runtime_state_badge(&row.runtime_state);

        let switch_view = entity.clone();
        let switch_id = row.id.clone();
        let update_view = entity.clone();
        let update_id = row.id.clone();
        let toggle_view = entity.clone();
        let toggle_id = row.id.clone();
        let toggle_target = !row.enabled;
        let remove_view = entity.clone();
        let remove_id = row.id.clone();

        let mut meta_parts = vec![format!("v{}", row.version)];
        if let Some(author) = row.author.as_deref()
            && !author.trim().is_empty()
        {
            meta_parts.push(format!("作者：{author}"));
        }
        if row.is_music_source {
            meta_parts.push(row.status_summary());
        }

        let mut actions = div()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(theme::GAP_XS));

        if row.is_music_source && ready {
            actions = actions.child(
                button_shell(
                    "pc-detail-switch",
                    if is_active_source {
                        ButtonKind::Ghost
                    } else {
                        ButtonKind::Primary
                    },
                )
                .when(is_active_source, |button| button.opacity(0.6))
                .on_click(move |_, _, cx| {
                    if !is_active_source {
                        switch_view.update(cx, |this, cx| {
                            this.switch_source(
                                MusicSource::Plugin {
                                    plugin_id: switch_id.clone(),
                                },
                                cx,
                            );
                        });
                    }
                })
                .child(if is_active_source {
                    "当前音乐来源"
                } else {
                    "切换到此音乐来源"
                }),
            );
        }

        if row.can_check_update {
            actions = actions.child(
                button_shell("pc-detail-update", ButtonKind::Ghost)
                    .when(busy, |button| button.opacity(0.55))
                    .on_click(move |_, _, cx| {
                        update_view.update(cx, |this, cx| this.check_plugin_update(&update_id, cx));
                    })
                    .child("检查更新"),
            );
        }

        actions = actions
            .child(
                button_shell(
                    "pc-detail-toggle",
                    if row.enabled {
                        ButtonKind::Secondary
                    } else {
                        ButtonKind::Primary
                    },
                )
                .when(busy || is_safe_mode, |button| button.opacity(0.55))
                .on_click(move |_, _, cx| {
                    if !is_safe_mode {
                        toggle_view.update(cx, |this, cx| {
                            this.set_plugin_enabled(&toggle_id, toggle_target, cx);
                        });
                    }
                })
                .child(if row.enabled {
                    "停用"
                } else {
                    "确认并启用"
                }),
            )
            .child(
                button_shell("pc-detail-remove", ButtonKind::Ghost)
                    .on_click(move |_, _, cx| {
                        remove_view.update(cx, |this, cx| this.uninstall_plugin(&remove_id, cx));
                    })
                    .child("卸载"),
            );

        let mut card = div()
            .w_full()
            .p(px(theme::GAP_LG))
            .rounded(px(theme::radius_md()))
            .bg(theme::panel())
            .border_1()
            .border_color(theme::border())
            .flex()
            .flex_col()
            .gap(px(theme::GAP_MD))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(theme::GAP_MD))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(260.))
                            .flex()
                            .items_center()
                            .gap(px(theme::GAP_MD))
                            .child(plugin_brand_icon(
                                row.icon_path.as_deref(),
                                row.accent_color.as_deref(),
                                56.0,
                                14.0,
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_wrap()
                                            .items_center()
                                            .gap(px(theme::GAP_XS))
                                            .child(
                                                div()
                                                    .text_size(px(theme::FONT_SUBTITLE))
                                                    .font_weight(theme::WEIGHT_SUBTITLE)
                                                    .text_color(theme::text())
                                                    .child(row.name.clone()),
                                            )
                                            .child(status_pill(
                                                if row.is_music_source {
                                                    "音乐来源"
                                                } else {
                                                    "功能扩展"
                                                },
                                                BadgeTone::Neutral,
                                            ))
                                            .child(status_pill(state_label, state_tone))
                                            .when(is_active_source, |line| {
                                                line.child(status_pill(
                                                    "当前来源",
                                                    BadgeTone::Active,
                                                ))
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(theme::FONT_CAPTION))
                                            .text_color(theme::text_muted())
                                            .child(meta_parts.join(" · ")),
                                    )
                                    .when_some(
                                        row.description
                                            .as_deref()
                                            .filter(|text| !text.trim().is_empty()),
                                        |col, desc| {
                                            col.child(
                                                div()
                                                    .text_size(px(theme::FONT_CAPTION))
                                                    .text_color(theme::text_faint())
                                                    .child(desc.to_owned()),
                                            )
                                        },
                                    ),
                            ),
                    )
                    .child(actions),
            );

        if let Some(error) = detail_error {
            card = card.child(
                div()
                    .p(px(theme::GAP_SM))
                    .rounded(px(theme::radius_sm()))
                    .bg(theme::elevated())
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::danger())
                    .child(error),
            );
        }
        card
    }

    fn render_diagnostics_card(&self, row: &PluginRow) -> Div {
        let config_path = config_path_for(self.host.as_deref(), &row.id)
            .map_or_else(|| "不可用".to_owned(), |path| path.display().to_string());
        let log_path = log_path_for(self.host.as_deref(), &row.id)
            .map_or_else(|| "不可用".to_owned(), |path| path.display().to_string());
        let source_repo = row
            .source_repo
            .clone()
            .unwrap_or_else(|| "本地导入包".to_owned());

        div()
            .w_full()
            .p(px(theme::GAP_LG))
            .rounded(px(theme::radius_md()))
            .bg(theme::panel())
            .border_1()
            .border_color(theme::border())
            .flex()
            .flex_col()
            .gap(px(theme::GAP_SM))
            .child(
                div()
                    .text_size(px(theme::FONT_BODY))
                    .font_weight(theme::WEIGHT_SUBTITLE)
                    .text_color(theme::text())
                    .child("权限与诊断信息"),
            )
            .child(info_row("插件标识", &row.id))
            .child(info_row(
                "已授权权限",
                if row.permissions.is_empty() {
                    "无特殊权限（纯沙箱）"
                } else {
                    &row.permissions
                },
            ))
            .child(info_row("更新来源", &source_repo))
            .child(info_row("配置文件", &config_path))
            .child(info_row("运行日志", &log_path))
            .child(
                div()
                    .pt(px(theme::GAP_XS))
                    .text_size(px(theme::FONT_MICRO))
                    .text_color(theme::text_faint())
                    .child("客制化配置存储在 plugins-data/<id>/config.json，敏感凭据保存在系统钥匙串，插件升级时均会自动保留。"),
            )
    }
}

fn info_row(label: &str, value: &str) -> Div {
    div()
        .w_full()
        .flex()
        .items_start()
        .justify_between()
        .gap(px(theme::GAP_MD))
        .py(px(4.))
        .border_b_1()
        .border_color(theme::border().opacity(0.6))
        .child(
            div()
                .flex_none()
                .w(px(96.))
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_muted())
                .child(label.to_owned()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text())
                .child(value.to_owned()),
        )
}

fn is_header_account_action(action_id: &str, label: &str, primary: bool) -> bool {
    if primary {
        return false;
    }
    let id = action_id.trim().to_ascii_lowercase();
    matches!(
        id.as_str(),
        "logout" | "signout" | "sign_out" | "sign-out" | "disconnect" | "unbind"
    ) || label.contains("退出登录")
        || label.contains("登出")
        || label.contains("断开连接")
}

fn render_account_card(draft: &PluginDraft, entity: &Entity<PluginCenterView>) -> Div {
    let refresh_view = entity.clone();
    let refresh_id = draft.id.clone();

    let header_buttons: Vec<(usize, String, String)> = draft
        .account_blocks
        .iter()
        .enumerate()
        .filter_map(|(idx, block)| match block {
            Block::Button {
                label,
                action_id,
                primary,
            } if is_header_account_action(action_id, label, *primary) => {
                Some((idx, label.clone(), action_id.clone()))
            }
            _ => None,
        })
        .collect();

    let mut header_actions = div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(theme::GAP_SM));
    for (btn_idx, label, action_id) in &header_buttons {
        let action_view = entity.clone();
        let action_plugin = draft.id.clone();
        let action_id = action_id.clone();
        let action_label = label.clone();
        header_actions = header_actions.child(
            button_shell(
                format!("pc-account-header-btn-{}-{btn_idx}", draft.id),
                ButtonKind::Secondary,
            )
            .on_click(move |_, _, cx| {
                action_view.update(cx, |this, cx| {
                    this.run_account_action(
                        action_plugin.clone(),
                        action_id.clone(),
                        action_label.clone(),
                        cx,
                    );
                });
            })
            .child(label.clone()),
        );
    }
    header_actions = header_actions.child(
        button_shell("pc-account-refresh", ButtonKind::Ghost)
            .on_click(move |_, _, cx| {
                refresh_view.update(cx, |this, cx| {
                    this.fetch_account(refresh_id.clone(), true, cx);
                });
            })
            .child(icon_inherit(Glyph::Refresh, 14.))
            .child("刷新状态"),
    );

    let mut card = div()
        .w_full()
        .p(px(theme::GAP_LG))
        .rounded(px(theme::radius_md()))
        .bg(theme::panel())
        .border_1()
        .border_color(theme::border())
        .flex()
        .flex_col()
        .gap(px(theme::GAP_MD))
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(theme::GAP_SM))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(theme::FONT_BODY))
                                .font_weight(theme::WEIGHT_SUBTITLE)
                                .text_color(theme::text())
                                .child("账号与连接"),
                        )
                        .child(
                            div()
                                .text_size(px(theme::FONT_CAPTION))
                                .text_color(theme::text_muted())
                                .child(
                                    "登录后顶栏音乐来源切换器、左侧歌单与流媒体搜索都会自动同步。",
                                ),
                        ),
                )
                .child(header_actions),
        );

    if draft.account_loading && draft.account_blocks.is_empty() {
        return card.child(
            div()
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_muted())
                .child("正在检查登录状态…"),
        );
    }

    if let Some(error) = draft.account_error.as_deref() {
        card = card.child(
            div()
                .p(px(theme::GAP_SM))
                .rounded(px(theme::radius_sm()))
                .bg(theme::elevated())
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::danger())
                .child(error.to_owned()),
        );
    }

    let blocks = &draft.account_blocks;
    let mut idx = 0;
    while idx < blocks.len() {
        if matches!(blocks[idx], Block::Button { .. }) {
            let mut row = div()
                .w_full()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(theme::GAP_SM));
            let mut row_has_buttons = false;
            while let Some(Block::Button {
                label,
                action_id,
                primary,
            }) = blocks.get(idx)
            {
                if is_header_account_action(action_id, label, *primary) {
                    idx += 1;
                    continue;
                }
                row_has_buttons = true;
                let action_view = entity.clone();
                let action_plugin = draft.id.clone();
                let action_id = action_id.clone();
                let action_label = label.clone();
                let kind = if *primary {
                    ButtonKind::Primary
                } else {
                    ButtonKind::Secondary
                };
                row = row.child(
                    button_shell(format!("pc-account-btn-{}-{idx}", draft.id), kind)
                        .on_click(move |_, _, cx| {
                            action_view.update(cx, |this, cx| {
                                this.run_account_action(
                                    action_plugin.clone(),
                                    action_id.clone(),
                                    action_label.clone(),
                                    cx,
                                );
                            });
                        })
                        .child(label.clone()),
                );
                idx += 1;
            }
            if row_has_buttons {
                card = card.child(row);
            }
            continue;
        }

        match &blocks[idx] {
            Block::Banner { text, tone } => {
                let color = match tone {
                    BannerTone::Success | BannerTone::Warning => theme::trace(),
                    BannerTone::Error => theme::danger(),
                    BannerTone::Info => theme::text_muted(),
                };
                card = card.child(
                    div()
                        .px(px(theme::GAP_MD))
                        .py(px(theme::GAP_SM))
                        .rounded(px(theme::radius_sm()))
                        .bg(theme::elevated())
                        .text_size(px(theme::FONT_CAPTION))
                        .text_color(color)
                        .child(text.clone()),
                );
            }
            Block::Paragraph { text } => {
                card = card.child(
                    div()
                        .text_size(px(theme::FONT_CAPTION))
                        .text_color(theme::text_muted())
                        .child(text.clone()),
                );
            }
            Block::QrCode {
                data,
                caption,
                poll_interval_ms,
            } => {
                let qr_img = draft
                    .account_qr_cache
                    .as_ref()
                    .filter(|(cached, _)| cached == data)
                    .map(|(_, image)| Arc::clone(image));
                let copy_data = data.clone();
                let copy_view = entity.clone();

                let mut qr_box = div()
                    .w_full()
                    .py(px(theme::GAP_SM))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(theme::GAP_SM));
                if let Some(caption) = caption {
                    qr_box = qr_box.child(
                        div()
                            .text_size(px(theme::FONT_BODY))
                            .font_weight(theme::WEIGHT_SUBTITLE)
                            .text_color(theme::text())
                            .child(caption.clone()),
                    );
                }
                if let Some(image) = qr_img {
                    qr_box = qr_box.child(
                        div()
                            .p(px(10.))
                            .rounded(px(theme::radius_md()))
                            .bg(rgb(0x00ff_ffff))
                            .border_1()
                            .border_color(theme::border())
                            .child(
                                img(ImageSource::Render(image))
                                    .size(px(200.))
                                    .object_fit(ObjectFit::Contain),
                            ),
                    );
                }
                qr_box = qr_box.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(theme::GAP_SM))
                        .when(poll_interval_ms.is_some(), |line| {
                            line.child(
                                div()
                                    .text_size(px(theme::FONT_MICRO))
                                    .text_color(theme::text_faint())
                                    .child("扫码确认后将自动完成登录"),
                            )
                        })
                        .child(
                            button_shell(format!("pc-qr-copy-{idx}"), ButtonKind::Ghost)
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        copy_data.clone(),
                                    ));
                                    copy_view.update(cx, |this, cx| {
                                        this.toast.update(cx, |toast, cx| {
                                            toast.show_plain("已复制扫码链接".to_owned(), cx);
                                        });
                                    });
                                })
                                .child("复制扫码链接"),
                        ),
                );
                card = card.child(qr_box);
            }
            _ => {}
        }
        idx += 1;
    }

    card
}

fn render_settings_groups(draft: &PluginDraft, entity: &Entity<PluginCenterView>) -> Div {
    let mut container = div().w_full().flex().flex_col().gap(px(theme::GAP_MD));

    if draft.schemas.is_empty() {
        return container.child(
            div()
                .w_full()
                .p(px(theme::GAP_LG))
                .rounded(px(theme::radius_md()))
                .bg(theme::panel())
                .border_1()
                .border_color(theme::border())
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_muted())
                .child("该插件没有声明额外客制化项。"),
        );
    }

    // 按清单声明顺序归组，保留插件作者编排的阅读节奏。
    let mut groups: Vec<(String, Vec<&SettingSchema>)> = Vec::new();
    for schema in &draft.schemas {
        let group_name = schema
            .group
            .as_ref()
            .map(|text| text.pick("zh-CN").trim())
            .filter(|name| !name.is_empty())
            .unwrap_or("客制化与通用设置")
            .to_owned();
        if let Some((_, list)) = groups.iter_mut().find(|(name, _)| *name == group_name) {
            list.push(schema);
        } else {
            groups.push((group_name, vec![schema]));
        }
    }

    for (group_idx, (group_name, schemas)) in groups.into_iter().enumerate() {
        let has_group_inputs = schemas.iter().any(|schema| {
            matches!(
                schema.kind,
                SettingKind::Text { .. } | SettingKind::Secret | SettingKind::Number { .. }
            )
        });
        let mut card = div()
            .w_full()
            .p(px(theme::GAP_LG))
            .rounded(px(theme::radius_md()))
            .bg(theme::panel())
            .border_1()
            .border_color(theme::border())
            .flex()
            .flex_col()
            .gap(px(theme::GAP_MD))
            .child(
                div()
                    .text_size(px(theme::FONT_BODY))
                    .font_weight(theme::WEIGHT_SUBTITLE)
                    .text_color(theme::text())
                    .child(group_name),
            );

        for schema in schemas {
            card = card.child(render_setting_item(draft, schema, entity));
        }

        if has_group_inputs {
            let save_view = entity.clone();
            card = card.child(
                div().pt(px(theme::GAP_XS)).flex().justify_end().child(
                    button_shell(format!("pc-save-group-{group_idx}"), ButtonKind::Primary)
                        .on_click(move |_, window, cx| {
                            save_view.update(cx, |view, cx| view.save_settings(window, cx));
                        })
                        .child("保存配置"),
                ),
            );
        }

        container = container.child(card);
    }

    container
}

fn render_setting_item(
    draft: &PluginDraft,
    schema: &SettingSchema,
    entity: &Entity<PluginCenterView>,
) -> Div {
    let key = schema.key.clone();
    let label = schema.label.pick("zh-CN").to_owned();
    let description = schema
        .description
        .as_ref()
        .map(|text| text.pick("zh-CN").to_owned())
        .filter(|text| !text.is_empty());

    let label_col = div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(2.))
        .child(
            div()
                .text_size(px(theme::FONT_BODY))
                .font_weight(theme::WEIGHT_BUTTON)
                .text_color(theme::text())
                .child(label),
        )
        .when_some(description, |col, desc| {
            col.child(
                div()
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_muted())
                    .child(desc),
            )
        });

    let plugin_id = &draft.id;
    match &schema.kind {
        SettingKind::Toggle => {
            let current = matches!(draft.config.get(&key), Some(SettingValue::Bool(true)));
            let toggle_view = entity.clone();
            let toggle_key = key.clone();
            div()
                .w_full()
                .py(px(6.))
                .border_b_1()
                .border_color(theme::border().opacity(0.5))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(theme::GAP_MD))
                .child(label_col)
                .child(
                    button_shell(
                        format!("pc-setting-{plugin_id}-{key}"),
                        if current {
                            ButtonKind::Primary
                        } else {
                            ButtonKind::Secondary
                        },
                    )
                    .on_click(move |_, _, cx| {
                        toggle_view.update(cx, |this, cx| {
                            this.set_setting_value(&toggle_key, SettingValue::Bool(!current), cx);
                        });
                    })
                    .child(if current { "已开启" } else { "已关闭" }),
                )
        }
        SettingKind::Select { options } => {
            let current = draft.config.get(&key).cloned();
            let mut choices = div().w_full().flex().flex_wrap().gap(px(6.));
            for option in options {
                let selected =
                    matches!(&current, Some(SettingValue::Text(value)) if value == &option.value);
                let select_view = entity.clone();
                let select_key = key.clone();
                let value = option.value.clone();
                choices = choices.child(
                    button_shell(
                        format!("pc-setting-{plugin_id}-{key}-{value}"),
                        if selected {
                            ButtonKind::Primary
                        } else {
                            ButtonKind::Secondary
                        },
                    )
                    .on_click(move |_, _, cx| {
                        select_view.update(cx, |this, cx| {
                            this.set_setting_value(
                                &select_key,
                                SettingValue::Text(value.clone()),
                                cx,
                            );
                        });
                    })
                    .child(option.label.pick("zh-CN").to_owned()),
                );
            }
            div()
                .w_full()
                .py(px(6.))
                .border_b_1()
                .border_color(theme::border().opacity(0.5))
                .flex()
                .flex_col()
                .gap(px(theme::GAP_SM))
                .child(label_col)
                .child(choices)
        }
        SettingKind::Text { .. } | SettingKind::Secret | SettingKind::Number { .. } => {
            let mut row = div()
                .w_full()
                .py(px(6.))
                .border_b_1()
                .border_color(theme::border().opacity(0.5))
                .flex()
                .flex_col()
                .gap(px(theme::GAP_XS))
                .child(label_col);
            if let Some((_, input)) = draft.inputs.iter().find(|(input_key, _)| input_key == &key) {
                row = row.child(
                    div()
                        .w_full()
                        .h(px(crate::common::button::BTN_H))
                        .px(px(theme::GAP_SM))
                        .flex()
                        .items_center()
                        .bg(theme::bg())
                        .border_1()
                        .border_color(theme::border())
                        .rounded(px(theme::radius_sm()))
                        .child(Input::new(input).appearance(false).cleanable(false)),
                );
            }
            row
        }
        SettingKind::ActionButton { action, style } => {
            let action_view = entity.clone();
            let action_plugin = draft.id.clone();
            let action_id = action.clone();
            let action_label = schema.label.pick("zh-CN").to_owned();
            let kind = match style {
                capstan_plugin_api::manifest::ActionStyle::Primary => ButtonKind::Primary,
                capstan_plugin_api::manifest::ActionStyle::Danger
                | capstan_plugin_api::manifest::ActionStyle::Default => ButtonKind::Secondary,
            };
            div()
                .w_full()
                .py(px(6.))
                .border_b_1()
                .border_color(theme::border().opacity(0.5))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(theme::GAP_MD))
                .child(label_col)
                .child(
                    button_shell(format!("pc-action-{plugin_id}-{key}"), kind)
                        .on_click(move |_, _, cx| {
                            action_view.update(cx, |this, cx| {
                                this.run_plugin_action(
                                    action_plugin.clone(),
                                    action_id.clone(),
                                    action_label.clone(),
                                    cx,
                                );
                            });
                        })
                        .child(schema.label.pick("zh-CN").to_owned()),
                )
        }
    }
}
