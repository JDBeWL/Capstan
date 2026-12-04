//! 设置页里的插件概览入口。完整安装、启停与单插件客制化全部收纳在独立插件中心页。

use std::fmt::Write as _;

use capstan_plugin_host::PluginHostManager;

use super::appearance::{block_row, section};
use super::*;

pub(super) fn plugin_summary_section(
    host: Option<&PluginHostManager>,
    panel: &Entity<SettingsPanel>,
) -> Div {
    let open_panel = panel.clone();
    let mut block = section("Plugins", "插件与音乐来源");

    let (summary_text, safe_mode_banner) = if let Some(host) = host {
        let summaries = host.list_summaries();
        let total = summaries.len();
        let enabled = summaries
            .iter()
            .filter(|item| {
                item.enabled
                    && matches!(
                        item.runtime_state,
                        capstan_plugin_host::PluginRuntimeState::Ready
                    )
            })
            .count();
        let sources = summaries.iter().filter(|item| item.is_music_source).count();
        let overview = host.status_overview();
        let mut line =
            format!("已安装 {total} 个插件（{enabled} 个已启用，含 {sources} 个流媒体音乐来源）。");
        if overview.tripped > 0 || overview.load_errors > 0 {
            let _ = write!(
                line,
                " 当前有 {} 个熔断、{} 个加载异常。",
                overview.tripped, overview.load_errors
            );
        }
        let banner = host.safe_mode().enabled.then(|| {
            let reason = host
                .safe_mode()
                .reason
                .as_deref()
                .unwrap_or("已启用安全模式");
            format!("安全模式已开启（{reason}）：全部第三方插件已暂停。")
        });
        (line, banner)
    } else {
        ("插件运行时未启用。".to_owned(), None)
    };

    if let Some(banner) = safe_mode_banner {
        block = block.child(block_row(
            div()
                .w_full()
                .p(px(theme::GAP_SM))
                .rounded(px(theme::radius_sm()))
                .border_1()
                .border_color(theme::accent())
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text())
                .child(banner),
        ));
    }

    block.child(block_row(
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
                    .flex_col()
                    .gap(px(3.))
                    .child(
                        div()
                            .text_size(px(theme::FONT_BODY))
                            .font_weight(theme::WEIGHT_SUBTITLE)
                            .text_color(theme::text())
                            .child("在插件中心管理音源、账号与客制化"),
                    )
                    .child(
                        div()
                            .text_size(px(theme::FONT_CAPTION))
                            .text_color(theme::text_muted())
                            .child(summary_text),
                    ),
            )
            .child(
                button_shell("settings-open-plugin-center", ButtonKind::Secondary)
                    .on_click(move |_, _, cx| {
                        open_panel.update(cx, |_, cx| {
                            cx.emit(SettingsPanelEvent::OpenPluginCenter);
                        });
                    })
                    .child(icon(Glyph::Plugins, 14., theme::text()))
                    .child("打开插件中心"),
            ),
    ))
}
