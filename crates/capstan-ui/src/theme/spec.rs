//! 内置 `Default` 主题规格。
//!
//! 主程序只编译进 `Default`；Endfield、Shittim 等主题全部由主题包提供。
//! 这里保留一套最小的派生逻辑，供主题包缺失时兜底。

use capstan_theme::{
    CardShadow, Corner, CornerCut, FontFallbacks, Geometry, Motion, Radius, ThemeTokens, Typography,
};

use super::{Appearance, palette};

pub(crate) fn rgb(value: u32) -> capstan_theme::Rgba8 {
    capstan_theme::Rgba8::from_rgb24(value)
}

fn alpha(value: f32) -> u8 {
    (value * 255.0).round().clamp(0.0, 255.0) as u8
}

/// 内置浅色/深色的完整令牌。
pub(crate) fn tokens(mode: Appearance) -> ThemeTokens {
    let mut tokens = from_palette(palette::default_palette(mode));
    tokens.tactical = tokens.signal;
    tokens.tactical_bright = tokens.accent_hover;
    tokens.tactical_deep = tokens.accent_hover;
    tokens.on_tactical = tokens.on_signal;
    tokens.cyan = tokens.signal;
    tokens.cyan_bright = tokens.accent_hover;
    tokens.cyan_soft = token_soft_tint(mode);
    tokens.secondary_accent = tokens.cyan;
    tokens.border_strong = tokens.rule;
    tokens.topbar_bg = tokens.paper;
    tokens.stripe = tokens.ink.with_alpha(13);
    tokens.shadow = capstan_theme::Rgba8::TRANSPARENT;
    tokens.dialogue_bg = tokens.control;
    tokens.dialogue_fg = tokens.on_control;
    tokens.like_accent = tokens.trace;
    tokens.accent_press = tokens.accent_hover;
    tokens.button_top = tokens.control;
    tokens.button_bevel = tokens.accent_hover;
    tokens.active_row_bg = if mode.is_dark() {
        rgb(0x26_31_4c)
    } else {
        rgb(0xea_ef_fd)
    };
    tokens.active_row_fg = if mode.is_dark() {
        rgb(0x82_a8_ff)
    } else {
        rgb(0x33_5e_ea)
    };
    tokens.bond_bg = tokens.active_row_bg;
    tokens.bond_border = tokens.active_row_bg;
    tokens.bond_fg = tokens.active_row_fg;
    tokens.soft_tint = token_soft_tint(mode);
    tokens
}

fn token_soft_tint(mode: Appearance) -> capstan_theme::Rgba8 {
    if mode.is_dark() {
        rgb(0x26_31_4c)
    } else {
        rgb(0xee_f2_ff)
    }
}

fn from_palette(palette: &palette::Palette) -> ThemeTokens {
    let mut tokens = ThemeTokens::builtin(capstan_theme::Appearance::Light);
    tokens.paper = rgb(palette.paper);
    tokens.panel = rgb(palette.panel);
    tokens.ink = rgb(palette.ink);
    tokens.ink2 = rgb(palette.ink2);
    tokens.faint = rgb(palette.faint);
    tokens.rule = rgb(palette.rule);
    tokens.rule_soft = rgb(palette.rule_soft);
    tokens.chip = rgb(palette.chip);
    tokens.signal = rgb(palette.signal);
    tokens.on_signal = rgb(palette.on_signal);
    tokens.accent_hover = rgb(palette.accent_hover);
    tokens.mark = rgb(palette.mark_color).with_alpha(alpha(palette.mark_alpha));
    tokens.hover = rgb(palette.hover);
    tokens.cursor = rgb(palette.cursor);
    tokens.tag_bg = rgb(palette.tag_bg);
    tokens.tag_fg = rgb(palette.tag_fg);
    tokens.scrim = rgb(palette.scrim).with_alpha(alpha(palette.scrim_alpha));
    tokens.danger = rgb(palette.danger);
    tokens.on_danger = rgb(palette.on_danger);
    tokens.control = rgb(palette.control);
    tokens.on_control = rgb(palette.on_control);
    tokens.control_hover = rgb(palette.control_hover);
    tokens.on_control_hover = rgb(palette.on_control_hover);
    tokens.trace = rgb(palette.trace);
    tokens
}

pub(crate) fn geometry() -> Geometry {
    Geometry {
        radius: Radius {
            sm: 8.0,
            controls: 8.0,
            md: 12.0,
            lg: 16.0,
            pill: 999.0,
        },
        corner_cut: CornerCut {
            enabled: false,
            size: 8.0,
            corners: vec![Corner::Tl, Corner::Br],
        },
        artist_avatar_shape: capstan_theme::AvatarShape::Circle,
        card_shadow: CardShadow {
            enabled: true,
            blur: 20.0,
            offset_y: 8.0,
            spread: 0.0,
        },
    }
}

pub(crate) fn motion() -> Motion {
    Motion::default()
}

pub(crate) fn typography() -> Typography {
    Typography {
        ui_font: Some("Saira".to_owned()),
        field_font: Some("Saira Field".to_owned()),
        label_font: Some("Saira Label".to_owned()),
        fonts: Vec::new(),
        fallbacks: FontFallbacks {
            windows: vec![
                "Microsoft YaHei UI".to_owned(),
                "Microsoft YaHei".to_owned(),
            ],
            macos: vec!["PingFang SC".to_owned(), "Hiragino Sans GB".to_owned()],
            linux: vec![
                "Noto Sans CJK SC".to_owned(),
                "Noto Sans SC".to_owned(),
                "WenQuanYi Micro Hei".to_owned(),
            ],
        },
    }
}
