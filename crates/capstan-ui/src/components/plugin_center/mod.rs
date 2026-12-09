//! 独立插件中心页，统一承担音乐来源管理、插件安装升级与单插件客制化设置。
//! `plugin_center_target` 为 `None` 时显示插件总览，为 `Some(id)` 时进入单插件整页客制化视图。

mod detail;
mod ops;

use std::path::PathBuf;
use std::sync::Arc;

use capstan_pkg::PendingPluginInstall;
use capstan_plugin_api::ui::Block;
use capstan_plugin_api::{Permission, SettingSchema, SourceStatus};
use capstan_plugin_host::{PluginConfig, PluginHostManager, PluginRuntimeState, PluginSummary};

use crate::common::button::{ButtonKind, button_shell};
use crate::common::thousands;
use crate::common::toast::ToastEntity;
use crate::components::SettingsEntity;
use crate::components::source_switcher::{local_source_icon, plugin_brand_icon};
use crate::entities::LibraryEntity;
use crate::icon::{Glyph, icon, icon_inherit};
use crate::platform::*;
use crate::shell::{MusicSource, NavSection, ShellEntity};
use crate::theme;

const CONTENT_MAX_W: f32 = 1200.0;
const HOST_VERSION: &str = env!("CARGO_PKG_VERSION");

/// 插件中心向外发出的事件。根视图收到后刷新音乐来源、侧栏歌单、页面缓存与歌词提供方。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PluginCenterEvent {
    PluginsChanged,
}

#[derive(Clone, Debug)]
pub(super) struct PluginRow {
    pub id: String,
    pub name: String,
    pub version: String,
    pub is_music_source: bool,
    pub description: Option<String>,
    pub author: Option<String>,
    pub icon_path: Option<PathBuf>,
    pub accent_color: Option<String>,
    pub status: Option<SourceStatus>,
    pub enabled: bool,
    pub permissions: String,
    pub has_nav_pages: bool,
    pub has_secrets: bool,
    pub settings_count: usize,
    pub source_repo: Option<String>,
    pub can_check_update: bool,
    pub runtime_state: PluginRuntimeState,
}

impl PluginRow {
    pub(super) fn is_ready(&self) -> bool {
        self.enabled && matches!(self.runtime_state, PluginRuntimeState::Ready)
    }

    pub(super) fn supports_auth(&self) -> bool {
        self.status
            .as_ref()
            .is_some_and(|status| status.supports_auth)
            || (self.has_nav_pages && self.has_secrets)
    }

    pub(super) fn status_summary(&self) -> String {
        if let Some(status) = &self.status
            && !status.summary.trim().is_empty()
        {
            return status.summary.clone();
        }
        match &self.runtime_state {
            PluginRuntimeState::Ready => "已就绪".to_owned(),
            PluginRuntimeState::Disabled => "已停用".to_owned(),
            PluginRuntimeState::SafeModeDisabled => "安全模式暂停".to_owned(),
            PluginRuntimeState::Tripped { failures, .. } => {
                format!("已熔断（连续异常 {failures} 次）")
            }
            PluginRuntimeState::LoadError(_) => "加载异常".to_owned(),
        }
    }
}

pub(super) struct PluginDraft {
    pub id: String,
    pub has_account_ui: bool,
    pub account_loading: bool,
    pub account_blocks: Vec<Block>,
    pub account_error: Option<String>,
    pub account_qr_cache: Option<(String, Arc<RenderImage>)>,
    pub schemas: Vec<SettingSchema>,
    pub config: PluginConfig,
    pub inputs: Vec<(String, Entity<InputState>)>,
}

pub struct PluginCenterView {
    pub(super) host: Option<Arc<PluginHostManager>>,
    pub(super) shell: Entity<ShellEntity>,
    pub(super) library: Entity<LibraryEntity>,
    pub(super) settings: Entity<SettingsEntity>,
    pub(super) toast: Entity<ToastEntity>,
    pub(super) install_input: Entity<InputState>,
    pub(super) rows: Vec<PluginRow>,
    pub(super) pending: Option<PendingPluginInstall>,
    pub(super) busy: bool,
    pub(super) status: Option<String>,
    pub(super) draft: Option<PluginDraft>,
    pub(super) draft_dirty: bool,
    pub(super) plugin_task: Option<Task<()>>,
    pub(super) account_task: Option<Task<()>>,
    pub(super) account_poll: Option<Task<()>>,
    pub(super) scroll: ScrollHandle,
    pub(super) drop_active: bool,
    pub(super) _subs: Vec<Subscription>,
}

impl EventEmitter<PluginCenterEvent> for PluginCenterView {}

impl PluginCenterView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        host: Option<Arc<PluginHostManager>>,
        shell: Entity<ShellEntity>,
        library: Entity<LibraryEntity>,
        settings: Entity<SettingsEntity>,
        toast: Entity<ToastEntity>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let install_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("粘贴独立插件仓库链接（GitHub / GitLab），或本地 .capstan-pkg / 目录")
        });
        let rows = load_rows(host.as_deref());
        let shell_sub = cx.observe(&shell, |this, shell, cx| {
            let nav = shell.read(cx).nav_section();
            let target = shell.read(cx).plugin_center_target().map(str::to_owned);
            if nav != NavSection::Plugins {
                this.stop_account_poll();
            } else if target.is_none() {
                this.stop_account_poll();
                this.take_draft_checked(cx);
                this.draft_dirty = false;
            }
            cx.notify();
        });
        // 曲库自身不再 `notify`；本地曲目/专辑计数依赖目录、队列与浏览子实体的通知。
        let change_subs = LibraryEntity::change_subscriptions(&library, cx);
        Self {
            host,
            shell,
            library,
            settings,
            toast,
            install_input,
            rows,
            pending: None,
            busy: false,
            status: None,
            draft: None,
            draft_dirty: false,
            plugin_task: None,
            account_task: None,
            account_poll: None,
            scroll: ScrollHandle::new(),
            drop_active: false,
            _subs: {
                let mut subs = vec![shell_sub];
                subs.extend(change_subs);
                subs
            },
        }
    }

    /// 根视图完成后台 `refresh_ui_pages` 后调用，刷新插件摘要与实时账号状态。
    pub fn refresh_rows(&mut self, cx: &mut Context<Self>) {
        self.rows = load_rows(self.host.as_deref());
        cx.notify();
    }

    pub(super) fn switch_source(&self, source: MusicSource, cx: &mut App) {
        self.settings.update(cx, |settings, cx| {
            settings.set_active_source(source.clone(), cx);
        });
        self.shell.update(cx, |shell, cx| {
            shell.select_source(source, cx);
        });
    }

    fn render_overview(&self, cx: &mut Context<Self>) -> Div {
        let active_source = self.shell.read(cx).active_source().clone();
        let album_count = self.library.read(cx).album_count();
        let track_count = self.library.read(cx).len();
        let entity = cx.entity();

        let source_rows: Vec<&PluginRow> =
            self.rows.iter().filter(|row| row.is_music_source).collect();
        let extension_rows: Vec<&PluginRow> = self
            .rows
            .iter()
            .filter(|row| !row.is_music_source)
            .collect();

        let mut body = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(theme::GAP_XL))
            .px(px(theme::PAGE_PAD))
            .pb(px(theme::GAP_XL + theme::GAP_MD));

        if let Some(host) = self.host.as_deref()
            && host.safe_mode().enabled
        {
            let reason = host
                .safe_mode()
                .reason
                .as_deref()
                .unwrap_or("已启用安全模式");
            body = body.child(
                div()
                    .w_full()
                    .p(px(theme::GAP_MD))
                    .rounded(px(theme::radius_md()))
                    .border_1()
                    .border_color(theme::trace())
                    .bg(theme::elevated())
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text())
                    .child(format!(
                        "安全模式已开启（{reason}）：全部第三方插件已暂停，仍可卸载或调整设置。"
                    )),
            );
        }

        body = body.child(self.render_install_card(&entity));

        if let Some(pending) = self.pending.as_ref() {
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

        let mut sources_section = section_header(
            "Music Sources",
            "音乐来源",
            "切换音乐来源会联动顶栏分页、左侧音乐库与全局搜索，且不打断当前播放。",
        );
        sources_section = sources_section.child(self.render_local_source_card(
            active_source.is_local(),
            track_count,
            album_count,
            &entity,
        ));
        for row in source_rows {
            let is_active = active_source.plugin_id() == Some(row.id.as_str());
            sources_section =
                sources_section.child(self.render_plugin_card(row, is_active, &entity));
        }
        body = body.child(sources_section);

        let mut ext_section = section_header(
            "Extensions",
            "功能扩展",
            "歌词源、信息补充与事件监听插件会与当前音乐来源协同工作。",
        );
        if extension_rows.is_empty() {
            ext_section = ext_section.child(
                div()
                    .w_full()
                    .p(px(theme::GAP_MD))
                    .rounded(px(theme::radius_md()))
                    .border_1()
                    .border_color(theme::border())
                    .bg(theme::panel())
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_muted())
                    .child(
                        "尚未安装功能扩展插件。可使用上方安装栏导入 .capstan-pkg 或插件仓库链接。",
                    ),
            );
        } else {
            for row in extension_rows {
                ext_section = ext_section.child(self.render_plugin_card(row, false, &entity));
            }
        }
        body = body.child(ext_section);

        body
    }

    fn render_overview_header(&self, cx: &mut Context<Self>) -> Div {
        let entity = cx.entity();
        let enabled_count = self.rows.iter().filter(|row| row.is_ready()).count();
        let source_count = self.rows.iter().filter(|row| row.is_music_source).count() + 1;
        div()
            .flex_none()
            .w_full()
            .max_w(px(CONTENT_MAX_W))
            .mx_auto()
            .flex()
            .flex_col()
            .pt(px(if theme::is_plain() {
                theme::GAP_LG
            } else {
                theme::GAP_XL
            }))
            .pb(px(theme::GAP_LG))
            .px(px(theme::PAGE_PAD))
            .child(
                div()
                    .h(px(theme::GAP_LG))
                    .flex()
                    .items_center()
                    .child(crate::common::section::eyebrow("Extensions & Sources")),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_end()
                    .justify_between()
                    .gap(px(theme::GAP_MD))
                    .child(crate::common::section::page_title("插件中心"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(theme::GAP_SM))
                            .child(crate::common::section::field(format!(
                                "{source_count} 个来源 · {enabled_count}/{} 已启用",
                                self.rows.len()
                            )))
                            .child(
                                button_shell("plugin-center-refresh", ButtonKind::Ghost)
                                    .on_click(move |_, _, cx| {
                                        entity.update(cx, PluginCenterView::reload_catalog);
                                    })
                                    .child(icon_inherit(Glyph::Refresh, 14.))
                                    .child("刷新"),
                            ),
                    ),
            )
    }

    fn render_install_card(&self, entity: &Entity<Self>) -> Div {
        let install_view = entity.clone();
        let pick_file_view = entity.clone();
        let pick_dir_view = entity.clone();
        let busy = self.busy;

        div()
            .w_full()
            .p(px(theme::GAP_MD))
            .rounded(px(theme::radius_md()))
            .bg(theme::panel())
            .border_1()
            .border_color(theme::border())
            .flex()
            .flex_col()
            .gap(px(theme::GAP_SM))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(theme::GAP_SM))
                    .child(
                        div()
                            .text_size(px(theme::FONT_BODY))
                            .font_weight(theme::WEIGHT_SUBTITLE)
                            .text_color(theme::text())
                            .child("安装插件"),
                    )
                    .child(
                        div()
                            .text_size(px(theme::FONT_MICRO))
                            .text_color(theme::text_faint())
                            .child("支持拖入 .capstan-pkg 压缩包或插件目录"),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(theme::GAP_SM))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(240.))
                            .h(px(crate::common::button::BTN_H))
                            .px(px(theme::GAP_SM))
                            .flex()
                            .items_center()
                            .bg(theme::bg())
                            .border_1()
                            .border_color(theme::border())
                            .rounded(px(theme::radius_sm()))
                            .child(
                                Input::new(&self.install_input)
                                    .appearance(false)
                                    .cleanable(false),
                            ),
                    )
                    .child(
                        button_shell("pc-install-link", ButtonKind::Primary)
                            .when(busy, |button| button.opacity(0.55))
                            .on_click(move |_, _, cx| {
                                install_view.update(cx, PluginCenterView::install_plugin);
                            })
                            .child(if busy { "解析中…" } else { "解析安装" }),
                    )
                    .child(
                        button_shell("pc-pick-file", ButtonKind::Ghost)
                            .when(busy, |button| button.opacity(0.55))
                            .on_click(move |_, _, cx| {
                                pick_file_view.update(cx, PluginCenterView::pick_local_plugin_file);
                            })
                            .child("选择包文件"),
                    )
                    .child(
                        button_shell("pc-pick-dir", ButtonKind::Ghost)
                            .when(busy, |button| button.opacity(0.55))
                            .on_click(move |_, _, cx| {
                                pick_dir_view.update(cx, PluginCenterView::pick_local_plugin_dir);
                            })
                            .child("选择目录"),
                    ),
            )
            .child(
                div()
                    .text_size(px(theme::FONT_MICRO))
                    .text_color(theme::text_muted())
                    .child("第三方插件运行在 WASM 沙箱中，按清单最小权限门控；安装与权限升级前都会展示完整确认卡。"),
            )
    }

    fn render_local_source_card(
        &self,
        is_active: bool,
        track_count: usize,
        album_count: usize,
        entity: &Entity<Self>,
    ) -> Div {
        let switch_view = entity.clone();
        let settings_shell = self.shell.clone();
        let summary = format!(
            "{} 首曲目 · {} 张专辑",
            thousands(track_count),
            thousands(album_count)
        );
        div()
            .w_full()
            .p(px(theme::GAP_MD))
            .rounded(px(theme::radius_md()))
            .bg(theme::panel())
            .border_1()
            .border_color(if is_active {
                theme::trace()
            } else {
                theme::border()
            })
            .flex()
            .items_center()
            .justify_between()
            .gap(px(theme::GAP_MD))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(theme::GAP_MD))
                    .child(local_source_icon(44.0, 11.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(3.))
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
                                            .child("本地音乐"),
                                    )
                                    .child(status_pill("内置来源", BadgeTone::Neutral))
                                    .when(is_active, |row| {
                                        row.child(status_pill("当前来源", BadgeTone::Active))
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(theme::FONT_CAPTION))
                                    .text_color(theme::text_muted())
                                    .truncate()
                                    .child(format!("{summary} · 离线无损播放与本地标签管理")),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(theme::GAP_XS))
                    .child(
                        button_shell(
                            "pc-local-switch",
                            if is_active {
                                ButtonKind::Ghost
                            } else {
                                ButtonKind::Secondary
                            },
                        )
                        .when(is_active, |button| button.opacity(0.6))
                        .on_click(move |_, _, cx| {
                            if !is_active {
                                switch_view.update(cx, |this, cx| {
                                    this.switch_source(MusicSource::Local, cx);
                                });
                            }
                        })
                        .child(if is_active {
                            "当前来源"
                        } else {
                            "切换到此来源"
                        }),
                    )
                    .child(
                        button_shell("pc-local-settings", ButtonKind::Ghost)
                            .on_click(move |_, _, cx| {
                                settings_shell.update(cx, |shell, cx| {
                                    shell.set_nav(NavSection::Settings, cx);
                                });
                            })
                            .child("曲库与导入设置"),
                    ),
            )
    }

    fn render_plugin_card(
        &self,
        row: &PluginRow,
        is_active_source: bool,
        entity: &Entity<Self>,
    ) -> Div {
        let busy = self.busy;
        let ready = row.is_ready();
        let is_load_error = matches!(row.runtime_state, PluginRuntimeState::LoadError(_));
        let is_safe_mode = matches!(row.runtime_state, PluginRuntimeState::SafeModeDisabled);

        let (state_label, state_tone, detail_error) = runtime_state_badge(&row.runtime_state);

        let switch_view = entity.clone();
        let switch_id = row.id.clone();
        let customize_shell = self.shell.clone();
        let customize_id = row.id.clone();
        let update_view = entity.clone();
        let update_id = row.id.clone();
        let toggle_view = entity.clone();
        let toggle_id = row.id.clone();
        let toggle_target = !row.enabled;
        let remove_view = entity.clone();
        let remove_id = row.id.clone();

        let customize_label = if row.supports_auth() {
            "客制化与账号"
        } else {
            "配置与详情"
        };

        let mut actions = div()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_end()
            .gap(px(theme::GAP_XS));

        if row.is_music_source && ready {
            actions = actions.child(
                button_shell(
                    format!("pc-switch-{}", row.id),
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
                    "当前来源"
                } else {
                    "设为当前来源"
                }),
            );
        }

        if !is_load_error {
            actions = actions.child(
                button_shell(format!("pc-customize-{}", row.id), ButtonKind::Secondary)
                    .on_click(move |_, _, cx| {
                        customize_shell.update(cx, |shell, cx| {
                            shell.set_plugin_center_target(Some(customize_id.clone()), cx);
                        });
                    })
                    .child(customize_label),
            );
        }

        if row.can_check_update {
            actions = actions.child(
                button_shell(format!("pc-update-{}", row.id), ButtonKind::Ghost)
                    .when(busy, |button| button.opacity(0.55))
                    .on_click(move |_, _, cx| {
                        update_view.update(cx, |this, cx| this.check_plugin_update(&update_id, cx));
                    })
                    .child("检查更新"),
            );
        }

        if !is_load_error {
            actions = actions.child(
                button_shell(
                    format!("pc-toggle-{}", row.id),
                    if row.enabled {
                        ButtonKind::Ghost
                    } else {
                        ButtonKind::Secondary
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
            );
        }

        actions = actions.child(
            button_shell(format!("pc-remove-{}", row.id), ButtonKind::Ghost)
                .on_click(move |_, _, cx| {
                    remove_view.update(cx, |this, cx| this.uninstall_plugin(&remove_id, cx));
                })
                .child("卸载"),
        );

        let mut subtitle_parts = Vec::new();
        if row.is_music_source {
            subtitle_parts.push(row.status_summary());
        }
        if let Some(desc) = row.description.as_deref()
            && !desc.trim().is_empty()
        {
            subtitle_parts.push(desc.to_owned());
        }
        if subtitle_parts.is_empty() {
            subtitle_parts.push(format!("{} 项可配置设置", row.settings_count));
        }

        let mut card = div()
            .w_full()
            .p(px(theme::GAP_MD))
            .rounded(px(theme::radius_md()))
            .bg(theme::panel())
            .border_1()
            .border_color(if is_active_source {
                theme::trace()
            } else {
                theme::border()
            })
            .flex()
            .flex_col()
            .gap(px(theme::GAP_SM))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(theme::GAP_MD))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(theme::GAP_MD))
                            .child(plugin_brand_icon(
                                row.icon_path.as_deref(),
                                row.accent_color.as_deref(),
                                44.0,
                                11.0,
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(3.))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_wrap()
                                            .items_center()
                                            .gap(px(theme::GAP_XS))
                                            .child(
                                                div()
                                                    .text_size(px(theme::FONT_BODY))
                                                    .font_weight(theme::WEIGHT_SUBTITLE)
                                                    .text_color(theme::text())
                                                    .child(row.name.clone()),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(theme::FONT_MICRO))
                                                    .text_color(theme::text_faint())
                                                    .child(format!("v{}", row.version)),
                                            )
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
                                            .truncate()
                                            .child(subtitle_parts.join(" · ")),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(theme::FONT_MICRO))
                                            .text_color(theme::text_faint())
                                            .truncate()
                                            .child(format!(
                                                "{} · 权限：{}",
                                                row.id,
                                                if row.permissions.is_empty() {
                                                    "无特殊权限"
                                                } else {
                                                    &row.permissions
                                                }
                                            )),
                                    ),
                            ),
                    )
                    .child(actions),
            );

        if let Some(error) = detail_error {
            card = card.child(
                div()
                    .text_size(px(theme::FONT_MICRO))
                    .text_color(theme::danger())
                    .child(error),
            );
        }
        card
    }
}

impl Render for PluginCenterView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_draft_for_target(window, cx);
        let target = self
            .shell
            .read(cx)
            .plugin_center_target()
            .map(str::to_owned);

        let (header, content) = if let Some(plugin_id) = target {
            (
                self.render_detail_header(&plugin_id),
                self.render_detail_body(&plugin_id, cx),
            )
        } else {
            (self.render_overview_header(cx), self.render_overview(cx))
        };

        let scroll_area = div()
            .id("plugin-center-scroll")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(
                div()
                    .w_full()
                    .max_w(px(CONTENT_MAX_W))
                    .mx_auto()
                    .child(content),
            );

        let drop_overlay = self.drop_active.then(|| {
            div()
                .absolute()
                .inset(px(theme::GAP_MD))
                .rounded(px(theme::radius_lg()))
                .border_2()
                .border_color(theme::trace())
                .bg(theme::panel().opacity(0.92))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(theme::GAP_SM))
                        .child(icon(Glyph::Plugins, 28., theme::trace()))
                        .child(
                            div()
                                .text_size(px(theme::FONT_SUBTITLE))
                                .font_weight(theme::WEIGHT_TITLE)
                                .text_color(theme::text())
                                .child("松开以解析并安装插件"),
                        )
                        .child(
                            div()
                                .text_size(px(theme::FONT_CAPTION))
                                .text_color(theme::text_muted())
                                .child("支持 .capstan-pkg 压缩包或本地插件目录"),
                        ),
                )
        });

        div()
            .flex_1()
            .min_w_0()
            .w_full()
            .h_full()
            .relative()
            .flex()
            .flex_col()
            .on_drag_move::<ExternalPaths>(cx.listener(
                |this, _: &DragMoveEvent<ExternalPaths>, _window, cx| {
                    cx.stop_propagation();
                    if !this.drop_active {
                        this.drop_active = true;
                        cx.notify();
                    }
                },
            ))
            .on_file_drop_exit(cx.listener(|this, _event: &FileDropEvent, _window, cx| {
                if this.drop_active {
                    this.drop_active = false;
                    cx.notify();
                }
            }))
            .on_drop::<ExternalPaths>(cx.listener(|this, paths: &ExternalPaths, _window, cx| {
                cx.stop_propagation();
                this.drop_active = false;
                if let Some(path) = paths.paths().first() {
                    this.install_plugin_from_local_path(path, cx);
                }
                cx.notify();
            }))
            .child(header)
            .child(scroll_area)
            .child(crate::common::scroll::scrollbar(
                &self.scroll,
                "plugin-center-scrollbar",
            ))
            .children(drop_overlay)
    }
}

pub(super) fn section_header(english: &str, title: &str, subtitle: &str) -> Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(theme::GAP_SM))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .pb(px(theme::GAP_XS))
                .child(crate::common::section::eyebrow(english))
                .child(
                    div()
                        .text_size(px(theme::FONT_SUBTITLE))
                        .font_weight(theme::WEIGHT_SUBTITLE)
                        .text_color(theme::text())
                        .child(title.to_owned()),
                )
                .child(
                    div()
                        .text_size(px(theme::FONT_CAPTION))
                        .text_color(theme::text_muted())
                        .child(subtitle.to_owned()),
                ),
        )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BadgeTone {
    Active,
    Ready,
    Neutral,
    Muted,
    Danger,
}

pub(super) fn status_pill(label: &str, tone: BadgeTone) -> Div {
    let (bg, fg, border) = match tone {
        BadgeTone::Active => {
            if theme::is_industrial() {
                (theme::accent(), theme::text_on_accent(), None)
            } else {
                (theme::active_row_bg(), theme::active_row_fg(), None)
            }
        }
        BadgeTone::Ready => (
            theme::tag_bg(),
            theme::tag_fg(),
            theme::is_industrial().then(theme::border_strong),
        ),
        BadgeTone::Neutral => (theme::elevated(), theme::text_muted(), None),
        BadgeTone::Muted => (theme::elevated(), theme::text_faint(), None),
        BadgeTone::Danger => {
            if theme::is_industrial() {
                (theme::danger(), theme::text_on_danger(), None)
            } else {
                (theme::danger().opacity(0.14), theme::danger(), None)
            }
        }
    };
    let mut pill = div()
        .px(px(7.))
        .py(px(1.))
        .rounded(px(theme::radius_sm()))
        .bg(bg)
        .text_size(px(theme::FONT_MICRO))
        .font_weight(theme::WEIGHT_BUTTON)
        .text_color(fg)
        .child(label.to_owned());
    if let Some(border_color) = border {
        pill = pill.border_1().border_color(border_color);
    }
    pill
}

pub(super) fn runtime_state_badge(
    state: &PluginRuntimeState,
) -> (&'static str, BadgeTone, Option<String>) {
    match state {
        PluginRuntimeState::Ready => ("已启用", BadgeTone::Ready, None),
        PluginRuntimeState::Disabled => ("已停用", BadgeTone::Muted, None),
        PluginRuntimeState::SafeModeDisabled => ("安全模式暂停", BadgeTone::Neutral, None),
        PluginRuntimeState::Tripped { reason, failures } => (
            "已熔断",
            BadgeTone::Danger,
            Some(format!("连续异常 {failures} 次：{reason}")),
        ),
        PluginRuntimeState::LoadError(error) => {
            ("加载异常", BadgeTone::Danger, Some(error.clone()))
        }
    }
}

pub(super) fn pending_confirm_card(
    pending: &PendingPluginInstall,
    entity: &Entity<PluginCenterView>,
) -> Div {
    let confirm_view = entity.clone();
    let cancel_view = entity.clone();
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
        .rounded(px(theme::radius_md()))
        .bg(theme::panel())
        .border_1()
        .border_color(theme::trace())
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
                .text_color(theme::danger())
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
                button_shell("pc-confirm-commit", ButtonKind::Primary)
                    .on_click(move |_, _, cx| {
                        confirm_view.update(cx, PluginCenterView::confirm_pending_plugin);
                    })
                    .child(confirm_label),
            )
            .child(
                button_shell("pc-confirm-cancel", ButtonKind::Ghost)
                    .on_click(move |_, _, cx| {
                        cancel_view.update(cx, PluginCenterView::cancel_pending_plugin);
                    })
                    .child("取消"),
            ),
    )
}

pub(super) fn row_from_summary(summary: PluginSummary) -> PluginRow {
    let has_nav_pages = summary.permissions.contains("ui.nav");
    let has_secrets = summary.permissions.contains("secrets");
    PluginRow {
        id: summary.id,
        name: summary.name,
        version: summary.version,
        is_music_source: summary.is_music_source,
        description: summary.description,
        author: summary.author,
        icon_path: summary.icon_path,
        accent_color: summary.accent_color,
        status: summary.status,
        enabled: summary.enabled,
        permissions: summary.permissions,
        has_nav_pages,
        has_secrets,
        settings_count: summary.settings_count,
        source_repo: summary.source_repo,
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

pub(super) fn log_path_for(host: Option<&PluginHostManager>, id: &str) -> Option<PathBuf> {
    if let Some(host) = host {
        return Some(host.log_path_for(id));
    }
    capstan_store::persist::data_dir().map(|dir| dir.join("logs").join(format!("{id}.log")))
}
