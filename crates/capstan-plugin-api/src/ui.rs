//! 宿主原生声明式 UI 模型。插件只描述「有什么」，不接触 GPUI 类型；
//! `capstan-ui` 用当前主题包的槽位与组件渲染这些模型，自然继承皮肤、焦点环与快捷键。

use serde::{Deserialize, Serialize};

use crate::media::MediaItem;

/// 侧栏或顶栏插件导航页。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NavPage {
    pub id: String,
    pub title: String,
    /// 内置图标名，不允许插件传任意 SVG，避免主题包之外的绘制入口。
    #[serde(default)]
    pub icon: Option<String>,
}

/// 插件连接与账号状态摘要，用于「音乐来源」切换器与插件中心。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceStatus {
    #[serde(default)]
    pub connected: bool,
    #[serde(default)]
    pub supports_auth: bool,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub account_name: Option<String>,
    #[serde(default)]
    pub avatar_url: Option<String>,
}

/// 插件页面的一次渲染请求。宿主只传页面标识、游标与查询词。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageRequest {
    pub page_id: String,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub query: Option<String>,
}

/// 一个插件页面的顶层模型。四种形态复用宿主既有组件。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PageModel {
    TrackTable(TrackTable),
    CardGrid(CardGrid),
    Detail(DetailView),
    Blocks(CompositeBlocks),
}

/// 虚拟化曲目表。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TrackTable {
    #[serde(default)]
    pub title: Option<String>,
    pub items: Vec<MediaItem>,
    #[serde(default)]
    pub empty_text: Option<String>,
}

/// 响应式卡片网格。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CardGrid {
    #[serde(default)]
    pub title: Option<String>,
    pub cards: Vec<Card>,
}

/// 网格卡片。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Card {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub subtitle: Option<String>,
    #[serde(default)]
    pub cover_url: Option<String>,
    #[serde(default)]
    pub action_id: Option<String>,
}

/// 详情页头部。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DetailHero {
    pub title: String,
    #[serde(default)]
    pub subtitle: Option<String>,
    #[serde(default)]
    pub cover_url: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub actions: Vec<CardAction>,
}

/// 详情页按钮。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardAction {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub primary: bool,
}

/// 详情页 = 头部 + 曲目表。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DetailView {
    pub hero: DetailHero,
    pub tracks: Vec<MediaItem>,
}

/// 组合块页面，用于搜索页、登录页与设置引导。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CompositeBlocks {
    pub blocks: Vec<Block>,
    /// 页面级可选轮询间隔（毫秒），用于扫码登录等待确认等场景。
    #[serde(default)]
    pub poll_interval_ms: Option<u32>,
}

/// 组合块。只允许宿主已知的原语，插件无法注入任意布局。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Block {
    Heading {
        text: String,
        #[serde(default = "default_heading_level")]
        level: u8,
    },
    Paragraph {
        text: String,
    },
    SearchBar {
        placeholder: String,
        action_id: String,
    },
    Tabs {
        tabs: Vec<Tab>,
    },
    Shelf {
        title: String,
        cards: Vec<Card>,
    },
    /// 顶部双列精选大卡，带直接播放药丸按钮。
    HeroRow {
        cards: Vec<Card>,
    },
    /// 快捷横卡行，用于常用歌单与收藏入口。
    QuickGrid {
        cards: Vec<Card>,
    },
    Banner {
        text: String,
        #[serde(default)]
        tone: BannerTone,
    },
    Button {
        label: String,
        action_id: String,
        #[serde(default)]
        primary: bool,
    },
    TrackTable {
        items: Vec<MediaItem>,
    },
    CardGrid {
        cards: Vec<Card>,
    },
    /// 二维码区块：插件仅给出二维码内容文本，宿主原生绘制并按需定时轮询状态。
    QrCode {
        data: String,
        #[serde(default)]
        caption: Option<String>,
        #[serde(default)]
        poll_interval_ms: Option<u32>,
    },
    /// 图像区块：用于展示平台返回的验证码或二维码图片字节流。
    Image {
        bytes: Vec<u8>,
        mime: String,
        #[serde(default)]
        alt: Option<String>,
        #[serde(default)]
        poll_interval_ms: Option<u32>,
    },
}

const fn default_heading_level() -> u8 {
    2
}

/// 分段标签。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tab {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub selected: bool,
}

/// 状态横幅语气。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BannerTone {
    #[default]
    Info,
    Success,
    Warning,
    Error,
}

#[cfg(test)]
mod tests {
    use super::{Block, PageModel, TrackTable};

    #[test]
    fn page_models_are_tagged_for_the_host_renderer() {
        let page = PageModel::TrackTable(TrackTable {
            title: Some("最近添加".to_owned()),
            items: Vec::new(),
            empty_text: None,
        });
        let json = serde_json::to_value(&page).expect("序列化");
        assert_eq!(json["type"], "track_table");

        let block = Block::Banner {
            text: "已登录".to_owned(),
            tone: super::BannerTone::Success,
        };
        let json = serde_json::to_value(&block).expect("序列化");
        assert_eq!(json["type"], "banner");
        assert_eq!(json["tone"], "success");

        let qr = Block::QrCode {
            data: "https://music.example.com/qr?key=abc".to_owned(),
            caption: Some("请扫码登录".to_owned()),
            poll_interval_ms: Some(2000),
        };
        let qr_json = serde_json::to_value(&qr).expect("序列化二维码");
        assert_eq!(qr_json["type"], "qr_code");
        assert_eq!(qr_json["poll_interval_ms"], 2000);
    }
}
