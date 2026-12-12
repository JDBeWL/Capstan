//! 设置页内的插件管理模块，统一承载所有已安装插件的平铺列表、安装升级确认与单插件二级配置页。
//! 插件列表不按功能类型分组，展示与交互完全由各插件实际声明的能力与运行状态驱动。

mod detail;
mod list;
mod ops;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use capstan_pkg::PendingPluginInstall;
use capstan_plugin_api::ui::Block;
use capstan_plugin_api::{Permission, SettingSchema, SourceStatus};
use capstan_plugin_host::{PluginConfig, PluginHostManager, PluginRuntimeState, PluginSummary};

use crate::common::button::{ButtonKind, button_shell_on};
use crate::platform::*;
use crate::theme;

pub(super) use list::plugins_section;

pub(super) const HOST_VERSION: &str = env!("CAPSTAN_PRODUCT_VERSION");

fn card_button(id: impl Into<ElementId>, kind: ButtonKind) -> Stateful<Div> {
    let backdrop = theme::sunken();
    if !theme::is_industrial() {
        return button_shell_on(id, kind, backdrop);
    }

    match kind {
        ButtonKind::Secondary => {
            button_shell_on(id, kind, backdrop).bg(backdrop.blend(theme::text().opacity(0.22)))
        }
        ButtonKind::Ghost => {
            button_shell_on(id, ButtonKind::Outline, backdrop).border_color(theme::text_faint())
        }
        ButtonKind::Primary | ButtonKind::Outline => button_shell_on(id, kind, backdrop),
    }
}

/// 拖入设置页的本地路径分类。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DroppedPackageKind {
    Theme,
    Plugin,
}

/// 按扩展名或目录内清单文件判断拖入路径属于主题包还是插件包；无法识别时默认按主题包处理。
pub(super) fn classify_dropped_package(path: &Path) -> DroppedPackageKind {
    if let Some(ext) = path.extension().and_then(|ext| ext.to_str()) {
        if ext.eq_ignore_ascii_case("capstan-pkg") {
            return DroppedPackageKind::Plugin;
        }
        if ext.eq_ignore_ascii_case("capstan-theme") {
            return DroppedPackageKind::Theme;
        }
    }
    if path.is_dir() {
        if path.join("theme.toml").is_file() {
            return DroppedPackageKind::Theme;
        }
        if path.join("manifest.toml").is_file()
            || path
                .join("dist")
                .join("unpacked")
                .join("manifest.toml")
                .is_file()
        {
            return DroppedPackageKind::Plugin;
        }
    }
    DroppedPackageKind::Theme
}

#[derive(Clone, Debug)]
pub(super) struct PluginRow {
    pub id: String,
    pub name: String,
    pub version: String,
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

    pub(super) fn is_load_error(&self) -> bool {
        matches!(self.runtime_state, PluginRuntimeState::LoadError(_))
    }

    pub(super) fn supports_auth(&self) -> bool {
        self.status
            .as_ref()
            .is_some_and(|status| status.supports_auth)
            || (self.has_secrets && (self.has_nav_pages || self.settings_count > 0))
    }

    /// 插件上报的实时连接或账号摘要；未声明鉴权的默认「已就绪」文案不重复显示在启用徽章下。
    pub(super) fn live_status_summary(&self) -> Option<&str> {
        if !self.is_ready() {
            return None;
        }
        let status = self.status.as_ref()?;
        let text = status.summary.trim();
        if text.is_empty() || (!status.supports_auth && text == "已就绪") {
            None
        } else {
            Some(text)
        }
    }

    /// 列表次行摘要，按实时状态、插件简介与配置项数量依次回退。
    pub(super) fn subtitle(&self) -> String {
        let mut parts = Vec::new();
        if let Some(live) = self.live_status_summary() {
            parts.push(live.to_owned());
        }
        if let Some(desc) = self
            .description
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            parts.push(desc.to_owned());
        }
        if parts.is_empty() {
            if self.settings_count > 0 {
                parts.push(format!("{} 项可配置设置", self.settings_count));
            } else {
                parts.push(self.id.clone());
            }
        }
        parts.join(" · ")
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

/// 设置面板内承载插件列表、安装暂存与单插件二级详情页的状态集合。
pub(super) struct PluginsState {
    pub install_input: Entity<InputState>,
    pub rows: Vec<PluginRow>,
    pub pending: Option<PendingPluginInstall>,
    pub busy: bool,
    pub status: Option<String>,
    pub draft: Option<PluginDraft>,
    pub draft_dirty: bool,
    pub plugin_task: Option<Task<()>>,
    pub account_task: Option<Task<()>>,
    pub account_poll: Option<Task<()>>,
    /// 单插件二级详情页的独立滚动句柄，返回设置总览时保留原滚动位置。
    pub detail_scroll: ScrollHandle,
}

impl PluginsState {
    pub(super) fn new(
        host: Option<&PluginHostManager>,
        window: &mut Window,
        cx: &mut Context<super::SettingsPanel>,
    ) -> Self {
        let install_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("https://github.com/user/repo 或 github:user/repo")
        });
        Self {
            install_input,
            rows: load_rows(host),
            pending: None,
            busy: false,
            status: None,
            draft: None,
            draft_dirty: false,
            plugin_task: None,
            account_task: None,
            account_poll: None,
            detail_scroll: ScrollHandle::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BadgeTone {
    Ready,
    Neutral,
    Muted,
    Danger,
}

pub(super) fn status_pill(label: &str, tone: BadgeTone) -> Div {
    let (bg, fg, border) = match tone {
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

pub(super) fn row_from_summary(summary: PluginSummary) -> PluginRow {
    // 用结构化权限集判断，避免展示字符串的子串匹配被相似权限名误伤。
    let has_nav_pages = summary
        .permission_set
        .as_ref()
        .is_some_and(|set| set.contains(Permission::UiNav));
    let has_secrets = summary
        .permission_set
        .as_ref()
        .is_some_and(|set| set.contains(Permission::Secrets));
    PluginRow {
        id: summary.id,
        name: summary.name,
        version: summary.version,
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
    capstan_store::persist::data_dir()
        .map(|dir| dir.join("logs").join("plugins").join(format!("{id}.log")))
}

/// 定位用于「打开目录」的目标目录，优先打开已存在的数据目录，否则退回插件安装目录。
pub(super) fn inspect_dir_for(host: Option<&PluginHostManager>, id: &str) -> Option<PathBuf> {
    if let Some(config) = config_path_for(host, id)
        && let Some(data_dir) = config.parent()
        && data_dir.is_dir()
    {
        return Some(data_dir.to_path_buf());
    }
    plugins_dir(host).map(|dir| dir.join(id))
}

#[cfg(test)]
mod tests {
    use super::{DroppedPackageKind, PluginRow, classify_dropped_package};
    use capstan_plugin_api::SourceStatus;
    use capstan_plugin_host::PluginRuntimeState;

    fn sample_row() -> PluginRow {
        PluginRow {
            id: "community.sample".to_owned(),
            name: "示例插件".to_owned(),
            version: "0.1.0".to_owned(),
            description: Some("提供通用能力".to_owned()),
            author: None,
            icon_path: None,
            accent_color: None,
            status: None,
            enabled: true,
            permissions: "ui.settings".to_owned(),
            has_nav_pages: false,
            has_secrets: false,
            settings_count: 2,
            source_repo: None,
            can_check_update: false,
            runtime_state: PluginRuntimeState::Ready,
        }
    }

    #[test]
    fn classifies_dropped_packages_by_extension_and_manifest() {
        let dir = tempfile::tempdir().expect("临时目录");
        let pkg_file = dir.path().join("demo.capstan-pkg");
        let theme_file = dir.path().join("demo.capstan-theme");
        assert_eq!(
            classify_dropped_package(&pkg_file),
            DroppedPackageKind::Plugin
        );
        assert_eq!(
            classify_dropped_package(&theme_file),
            DroppedPackageKind::Theme
        );

        let plugin_dir = dir.path().join("plugin-dir");
        std::fs::create_dir_all(&plugin_dir).expect("建插件目录");
        std::fs::write(plugin_dir.join("manifest.toml"), "id = \"a\"").expect("写插件清单");
        assert_eq!(
            classify_dropped_package(&plugin_dir),
            DroppedPackageKind::Plugin
        );

        let repo_dir = dir.path().join("plugin-repo");
        std::fs::create_dir_all(repo_dir.join("dist").join("unpacked")).expect("建解包目录");
        std::fs::write(
            repo_dir.join("dist").join("unpacked").join("manifest.toml"),
            "id = \"b\"",
        )
        .expect("写解包清单");
        assert_eq!(
            classify_dropped_package(&repo_dir),
            DroppedPackageKind::Plugin
        );

        let theme_dir = dir.path().join("theme-dir");
        std::fs::create_dir_all(&theme_dir).expect("建主题目录");
        std::fs::write(theme_dir.join("theme.toml"), "id = \"t\"").expect("写主题清单");
        assert_eq!(
            classify_dropped_package(&theme_dir),
            DroppedPackageKind::Theme
        );
    }

    #[test]
    fn subtitle_surfaces_live_status_without_repeating_default_ready() {
        let mut row = sample_row();
        row.status = Some(SourceStatus {
            connected: true,
            supports_auth: false,
            summary: "已就绪".to_owned(),
            account_name: None,
            avatar_url: None,
        });
        assert_eq!(row.live_status_summary(), None);
        assert_eq!(row.subtitle(), "提供通用能力");

        row.status = Some(SourceStatus {
            connected: true,
            supports_auth: true,
            summary: "已登录 测试用户".to_owned(),
            account_name: Some("测试用户".to_owned()),
            avatar_url: None,
        });
        assert_eq!(row.live_status_summary(), Some("已登录 测试用户"));
        assert_eq!(row.subtitle(), "已登录 测试用户 · 提供通用能力");

        row.enabled = false;
        row.runtime_state = PluginRuntimeState::Disabled;
        assert_eq!(row.live_status_summary(), None);
        assert_eq!(row.subtitle(), "提供通用能力");
    }
}
