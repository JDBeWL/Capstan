//! 插件返回数据的脱敏与状态规范化辅助函数。

use capstan_plugin_api::{Block, MediaItem, Permission, SourceStatus};

use crate::gate::PermissionGate;
use crate::plugin::LoadedPlugin;

pub(super) fn sanitize_status_avatar(gate: &PermissionGate, status: &mut SourceStatus) {
    if let Some(url) = status.avatar_url.as_deref()
        && gate.authorize_media_url(url).is_err()
    {
        status.avatar_url = None;
    }
}

pub(super) fn normalize_source_status(status: &mut SourceStatus) {
    if status.summary.trim().is_empty() {
        status.summary = if status.connected {
            if let Some(name) = &status.account_name {
                format!("已登录 {name}")
            } else {
                "已连接".to_owned()
            }
        } else if status.supports_auth {
            "未登录".to_owned()
        } else {
            "已就绪".to_owned()
        };
    }
}

pub(super) fn default_source_status(plugin: &LoadedPlugin) -> SourceStatus {
    let supports_auth = plugin.permissions.contains(Permission::Secrets);
    SourceStatus {
        connected: !supports_auth,
        supports_auth,
        summary: if supports_auth {
            "未登录".to_owned()
        } else {
            "已就绪".to_owned()
        },
        account_name: None,
        avatar_url: None,
    }
}

pub(super) fn sanitize_item_cover(gate: &PermissionGate, item: &mut MediaItem) {
    if let Some(url) = item.cover_url.as_deref()
        && gate.authorize_media_url(url).is_err()
    {
        item.cover_url = None;
    }
}

pub(super) fn sanitize_block_covers(gate: &PermissionGate, block: &mut Block) {
    match block {
        Block::TrackTable { items } => {
            for item in items {
                sanitize_item_cover(gate, item);
            }
        }
        Block::Shelf { cards, .. }
        | Block::HeroRow { cards }
        | Block::QuickGrid { cards }
        | Block::CardGrid { cards } => {
            for card in cards {
                if let Some(url) = card.cover_url.as_deref()
                    && gate.authorize_media_url(url).is_err()
                {
                    card.cover_url = None;
                }
            }
        }
        Block::Heading { .. }
        | Block::Paragraph { .. }
        | Block::SearchBar { .. }
        | Block::Tabs { .. }
        | Block::Banner { .. }
        | Block::Button { .. }
        | Block::QrCode { .. }
        | Block::Image { .. } => {}
    }
}
