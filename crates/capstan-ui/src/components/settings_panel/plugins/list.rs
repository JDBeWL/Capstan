//! 设置页里的统一插件列表、安装弹窗与权限确认卡。
//! 所有插件按单一平铺列表展示，不按音源或扩展类型分组，也不混入内置「本地音乐」。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use capstan_pkg::PendingPluginInstall;
use capstan_plugin_api::Permission;
use capstan_plugin_host::{PluginHostManager, PluginRuntimeState};

use super::{PluginRow, inspect_dir_for, runtime_state_badge, status_pill};
use crate::common::button::{ButtonKind, TAB_STOP, button_shell, button_shell_on};
use crate::components::settings_panel::appearance::{
    block_row, open_theme_dir, section, sub_title,
};
use crate::components::settings_panel::{SettingsPanel, SettingsPanelEvent};
use crate::components::source_switcher::plugin_brand_icon;
use crate::icon::{Glyph, icon, icon_inherit};
use crate::platform::*;
use crate::theme;

/// 「打开目录」目标的重校验间隔。插件数据目录在会话内很少出现，
/// 首次算过之后 render 每帧只读内存，隔一段时间再补一次存在性检查。
const DIR_TARGET_RECHECK: Duration = Duration::from_secs(30);

struct CachedDirTarget {
    path: Option<PathBuf>,
    checked: Instant,
}

#[derive(Default)]
struct DirTargetCache {
    /// 宿主指针。宿主更换（测试或重装）时整张表作废。
    host: Option<usize>,
    targets: HashMap<String, CachedDirTarget>,
}

static DIR_TARGET_CACHE: OnceLock<Mutex<DirTargetCache>> = OnceLock::new();

fn dir_target_fresh(checked: Instant, now: Instant) -> bool {
    now.saturating_duration_since(checked) < DIR_TARGET_RECHECK
}

/// 取插件「打开目录」的目标。命中缓存时是纯内存读取，只有首次或过期才查一次磁盘。
fn dir_target_for(host: Option<&PluginHostManager>, id: &str) -> Option<PathBuf> {
    let host_key = host.map(|host| std::ptr::from_ref(host) as usize);
    let cache = DIR_TARGET_CACHE.get_or_init(|| Mutex::new(DirTargetCache::default()));
    let now = Instant::now();
    {
        let guard = cache.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.host == host_key
            && let Some(entry) = guard.targets.get(id)
            && dir_target_fresh(entry.checked, now)
        {
            return entry.path.clone();
        }
    }
    // 首次见到这一行或缓存过期时补算一次，写回缓存后 render 只读内存。
    let path = inspect_dir_for(host, id);
    let mut guard = cache.lock().unwrap_or_else(PoisonError::into_inner);
    if guard.host != host_key {
        guard.targets.clear();
        guard.host = host_key;
    }
    guard.targets.insert(
        id.to_owned(),
        CachedDirTarget {
            path: path.clone(),
            checked: Instant::now(),
        },
    );
    path
}

/// 设置总览里的「插件」区块包含标题栏、安全模式提示、待确认安装卡与统一平铺列表。
pub(in crate::components::settings_panel) fn plugins_section(
    panel: &SettingsPanel,
    entity: &Entity<SettingsPanel>,
) -> Div {
    let mut block = section("Plugins", "插件");
    let total = panel.plugins.rows.len();
    let enabled = panel
        .plugins
        .rows
        .iter()
        .filter(|row| row.is_ready())
        .count();
    let busy = panel.plugins.busy;

    let count_text = if panel.plugin_host.is_none() {
        "运行时未启用".to_owned()
    } else if total == 0 {
        "尚未安装".to_owned()
    } else {
        format!("已启用 {enabled} / {total}")
    };

    let refresh_panel = entity.clone();
    let install_panel = entity.clone();
    let header_bar = div()
        .w_full()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(theme::GAP_MD))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(theme::GAP_SM))
                .child(sub_title("已安装插件"))
                .child(
                    div()
                        .text_size(px(theme::FONT_CAPTION))
                        .text_color(theme::text_muted())
                        .child(count_text),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(theme::GAP_XS))
                .child(
                    button_shell("settings-plugins-refresh", ButtonKind::Ghost)
                        .when(busy, |button| button.opacity(0.55))
                        .on_click(move |_, _, cx| {
                            refresh_panel.update(cx, SettingsPanel::reload_plugin_catalog);
                        })
                        .child(icon_inherit(Glyph::Refresh, 13.))
                        .child("刷新"),
                )
                .child(
                    button_shell("settings-plugins-install", ButtonKind::Ghost)
                        .when(busy, |button| button.opacity(0.55))
                        .on_click(move |_, window, cx| {
                            open_install_plugin_dialog(&install_panel, window, cx);
                        })
                        .child(icon(Glyph::Plus, 13., theme::text_muted()))
                        .child("安装插件"),
                ),
        );

    let mut content = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(theme::GAP_MD))
        .child(header_bar);

    if let Some(host) = panel.plugin_host.as_deref()
        && host.safe_mode().enabled
    {
        let reason = host
            .safe_mode()
            .reason
            .as_deref()
            .unwrap_or("已启用安全模式");
        content = content.child(
            div()
                .w_full()
                .p(px(theme::GAP_SM))
                .rounded(px(theme::radius_sm()))
                .border_1()
                .border_color(theme::accent())
                .bg(theme::elevated())
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text())
                .child(format!(
                    "安全模式已开启（{reason}）：全部第三方插件已暂停，仍可卸载或调整配置。"
                )),
        );
    }

    if let Some(pending) = panel.plugins.pending.as_ref() {
        content = content.child(pending_confirm_card(pending, entity));
    }

    if let Some(status) = panel.plugins.status.as_deref() {
        content = content.child(
            div()
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_muted())
                .child(status.to_owned()),
        );
    }

    if panel.plugin_host.is_none() {
        content = content.child(
            div()
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_muted())
                .child("插件运行时未启用。"),
        );
    } else if panel.plugins.rows.is_empty() {
        content = content.child(
            div()
                .w_full()
                .px(px(theme::GAP_MD))
                .py(px(theme::GAP_MD))
                .rounded(px(theme::radius_md()))
                .bg(theme::sunken())
                .border_1()
                .border_color(theme::border())
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_muted())
                .child(
                    "尚未安装第三方插件。点击右上角「安装插件」，或将 .capstan-pkg 压缩包与插件目录拖入设置页。",
                ),
        );
    } else {
        let mut list = div()
            .w_full()
            .rounded(px(theme::radius_md()))
            .bg(theme::sunken())
            .border_1()
            .border_color(theme::border())
            .flex()
            .flex_col();

        let count = panel.plugins.rows.len();
        for (idx, row) in panel.plugins.rows.iter().enumerate() {
            list = list.child(render_plugin_row(panel, row, idx + 1 < count, entity));
        }
        content = content.child(list);
    }

    block = block.child(block_row(content));
    block
}

fn render_plugin_row(
    panel: &SettingsPanel,
    row: &PluginRow,
    draw_divider: bool,
    entity: &Entity<SettingsPanel>,
) -> Stateful<Div> {
    let busy = panel.plugins.busy;
    let is_load_error = row.is_load_error();
    let is_safe_mode = matches!(row.runtime_state, PluginRuntimeState::SafeModeDisabled);
    let (state_label, state_tone, detail_error) = runtime_state_badge(&row.runtime_state);

    let open_panel = entity.clone();
    let open_id = row.id.clone();
    let configure_panel = entity.clone();
    let configure_id = row.id.clone();
    let toggle_panel = entity.clone();
    let toggle_id = row.id.clone();
    let toggle_target = !row.enabled;
    let update_panel = entity.clone();
    let update_id = row.id.clone();
    let remove_panel = entity.clone();
    let remove_id = row.id.clone();
    let menu_open_panel = entity.clone();
    let menu_open_id = row.id.clone();
    let can_check_update = row.can_check_update;
    let dir_target = dir_target_for(panel.plugin_host.as_deref(), &row.id);

    let mut actions = div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(theme::GAP_XS));

    if !is_load_error {
        actions = actions
            .child(
                button_shell_on(
                    format!("settings-plugin-toggle-{}", row.id),
                    if row.enabled {
                        ButtonKind::Ghost
                    } else {
                        ButtonKind::Secondary
                    },
                    theme::sunken(),
                )
                .when(busy || is_safe_mode, |button| button.opacity(0.55))
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    if !is_safe_mode {
                        toggle_panel.update(cx, |this, cx| {
                            this.set_plugin_enabled(&toggle_id, toggle_target, cx);
                        });
                    }
                })
                .child(if row.enabled { "停用" } else { "启用" }),
            )
            .child(
                button_shell_on(
                    format!("settings-plugin-config-{}", row.id),
                    ButtonKind::Secondary,
                    theme::sunken(),
                )
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    configure_panel.update(cx, |_, cx| {
                        cx.emit(SettingsPanelEvent::SelectPlugin(Some(configure_id.clone())));
                    });
                })
                .child("配置"),
            );
    }

    let more_trigger = div()
        .id(SharedString::from(format!(
            "settings-plugin-more-{}",
            row.id
        )))
        .size(px(28.))
        .rounded(px(theme::radius_sm()))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_color(theme::text_muted())
        .hover(|style| style.bg(theme::hover()).text_color(theme::text()))
        .on_click(|_, _, cx| cx.stop_propagation())
        .tooltip(crate::common::tooltip::builder("管理插件"))
        .child(icon_inherit(Glyph::More, 14.));

    actions = actions.child(crate::common::menu::dropdown(
        more_trigger,
        Anchor::TopRight,
        move |mut menu, _window, _cx| {
            if !is_load_error {
                let panel = menu_open_panel.clone();
                let id = menu_open_id.clone();
                menu = menu.item(PopupMenuItem::new("配置与详情").on_click(move |_, _, cx| {
                    let target = id.clone();
                    panel.update(cx, |_, cx| {
                        cx.emit(SettingsPanelEvent::SelectPlugin(Some(target)));
                    });
                }));
            }
            if can_check_update {
                let panel = update_panel.clone();
                let id = update_id.clone();
                menu = menu.item(PopupMenuItem::new("检查更新").on_click(move |_, _, cx| {
                    let target = id.clone();
                    panel.update(cx, |this, cx| this.check_plugin_update(&target, cx));
                }));
            }
            if let Some(dir) = dir_target.clone() {
                menu = menu.item(PopupMenuItem::new("打开目录").on_click(move |_, _, _| {
                    open_theme_dir(&dir);
                }));
            }
            let panel = remove_panel.clone();
            let id = remove_id.clone();
            menu.separator()
                .item(PopupMenuItem::new("卸载").on_click(move |_, _, cx| {
                    let target = id.clone();
                    panel.update(cx, |this, cx| this.uninstall_plugin(&target, cx));
                }))
        },
    ));

    let mut info = div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(2.))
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
                .child(status_pill(state_label, state_tone)),
        )
        .child(
            div()
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_muted())
                .truncate()
                .child(row.subtitle()),
        );

    if let Some(error) = detail_error {
        info = info.child(
            div()
                .text_size(px(theme::FONT_MICRO))
                .text_color(theme::danger())
                .truncate()
                .child(error),
        );
    }

    let mut item = div()
        .id(SharedString::from(format!(
            "settings-plugin-row-{}",
            row.id
        )))
        .w_full()
        .px(px(theme::GAP_MD))
        .py(px(theme::GAP_MD))
        .when(draw_divider, |el| {
            el.border_b_1().border_color(theme::border())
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
                .child(plugin_brand_icon(
                    row.icon_path.as_deref(),
                    row.accent_color.as_deref(),
                    38.0,
                    10.0,
                ))
                .child(info),
        )
        .child(actions);

    if !is_load_error {
        item = item
            .cursor_pointer()
            .tab_index(TAB_STOP)
            .focus_visible(theme::focus_ring)
            .role(Role::Button)
            .hover(|style| style.bg(theme::hover()))
            .on_click(move |_, _, cx| {
                open_panel.update(cx, |_, cx| {
                    cx.emit(SettingsPanelEvent::SelectPlugin(Some(open_id.clone())));
                });
            });
    }

    item
}

/// 打开「安装插件」轻量弹窗，拆分「本地导入」与「从仓库链接安装」两条路径；
/// 解析暂存完成后回到设置页展示完整权限确认卡。
pub(super) fn open_install_plugin_dialog(
    panel: &Entity<SettingsPanel>,
    window: &mut Window,
    cx: &mut App,
) {
    let panel = panel.clone();
    let input = panel.read(cx).plugins.install_input.clone();

    window.open_dialog(cx, move |dialog, _window, cx| {
        let busy = panel.read(cx).plugins.busy;
        let pick_file_panel = panel.clone();
        let pick_dir_panel = panel.clone();
        let url_panel = panel.clone();
        let enter_panel = panel.clone();

        let pick_file_btn = button_shell("plugin-dialog-pick-file", ButtonKind::Ghost)
            .when(busy, |button| button.opacity(0.55))
            .on_click(move |_, window, cx| {
                if !pick_file_panel.read(cx).plugins.busy {
                    pick_file_panel.update(cx, SettingsPanel::pick_local_plugin_file);
                    window.close_dialog(cx);
                }
            })
            .child(icon(Glyph::Folder, 14., theme::text_muted()))
            .child("选择 .capstan-pkg 文件");

        let pick_dir_btn = button_shell("plugin-dialog-pick-dir", ButtonKind::Ghost)
            .when(busy, |button| button.opacity(0.55))
            .on_click(move |_, window, cx| {
                if !pick_dir_panel.read(cx).plugins.busy {
                    pick_dir_panel.update(cx, SettingsPanel::pick_local_plugin_dir);
                    window.close_dialog(cx);
                }
            })
            .child(icon(Glyph::Folder, 14., theme::text_muted()))
            .child("选择插件目录");

        let install_btn = button_shell("plugin-dialog-install-remote", ButtonKind::Primary)
            .when(busy, |button| button.opacity(0.55))
            .on_click(move |_, window, cx| {
                let started = url_panel.update(cx, SettingsPanel::install_plugin);
                if started {
                    window.close_dialog(cx);
                }
            })
            .child(if busy { "解析中…" } else { "解析安装" });

        let body = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(theme::GAP_MD))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(theme::GAP_SM))
                    .child(sub_title("本地导入"))
                    .child(
                        div()
                            .text_size(px(theme::FONT_CAPTION))
                            .text_color(theme::text_muted())
                            .child(
                                "选择 .capstan-pkg 压缩包或插件目录，也可直接拖入设置页任意位置。",
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(theme::GAP_SM))
                            .child(pick_file_btn)
                            .child(pick_dir_btn),
                    ),
            )
            .child(div().w_full().h(px(1.)).bg(theme::border()))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(theme::GAP_SM))
                    .child(sub_title("从仓库链接安装"))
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
                                    .child(Input::new(&input).appearance(false).cleanable(false)),
                            )
                            .child(install_btn),
                    ),
            )
            .child(
                div()
                    .text_size(px(theme::FONT_MICRO))
                    .text_color(theme::text_muted())
                    .child(
                        "第三方插件运行在 WASM 沙箱中，按清单最小权限门控；安装与权限升级前都会展示完整确认卡。",
                    ),
            );

        dialog
            .title("安装插件")
            .child(body)
            .on_ok(move |_, _window, cx| enter_panel.update(cx, SettingsPanel::install_plugin))
    });
}

/// 插件安装与权限升级的二次确认卡，在设置总览与单插件详情页共用。
pub(super) fn pending_confirm_card(
    pending: &PendingPluginInstall,
    entity: &Entity<SettingsPanel>,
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
                button_shell("settings-plugin-confirm-commit", ButtonKind::Primary)
                    .on_click(move |_, _, cx| {
                        confirm_view.update(cx, SettingsPanel::confirm_pending_plugin);
                    })
                    .child(confirm_label),
            )
            .child(
                button_shell("settings-plugin-confirm-cancel", ButtonKind::Ghost)
                    .on_click(move |_, _, cx| {
                        cancel_view.update(cx, SettingsPanel::cancel_pending_plugin);
                    })
                    .child("取消"),
            ),
    )
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{DIR_TARGET_RECHECK, dir_target_fresh};

    #[test]
    fn dir_target_cache_expires_after_recheck_window() {
        let now = Instant::now();
        assert!(dir_target_fresh(now, now));
        let just_inside = now
            .checked_add(DIR_TARGET_RECHECK)
            .and_then(|time| time.checked_sub(Duration::from_secs(1)));
        if let Some(inside) = just_inside {
            assert!(dir_target_fresh(now, inside));
        }
        if let Some(at_limit) = now.checked_add(DIR_TARGET_RECHECK) {
            assert!(!dir_target_fresh(now, at_limit));
        }
    }
}
