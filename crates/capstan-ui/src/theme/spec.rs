//! 内置三套风格的规格表。
//!
//! 这些函数是「从现版调色板生成语义令牌」的唯一出处：导出主题包的测试与
//! 运行时兜底都调用同一份，避免生成器与运行时各写一套后漂移。
//! 主题包安装后不再走这里，只有内置 `Default` 与尚未安装官方主题包时兜底使用。

use capstan_theme::{
    AvatarShape, CardShadow, Corner, CornerCut, Durations, Easing, FontFallbacks, Geometry,
    HoverEffect, Motion, Radius, SpinnerStyle, ThemeTokens, Typography,
};

use super::{Appearance, Flavor, Palette, ShittimSchool, palette_for_flavor, shittim};

pub(crate) fn rgb(value: u32) -> capstan_theme::Rgba8 {
    capstan_theme::Rgba8::from_rgb24(value)
}

pub(crate) fn rgba(value: u32) -> capstan_theme::Rgba8 {
    capstan_theme::Rgba8::new(
        ((value >> 24) & 0xff) as u8,
        ((value >> 16) & 0xff) as u8,
        ((value >> 8) & 0xff) as u8,
        (value & 0xff) as u8,
    )
}

fn alpha(value: f32) -> u8 {
    (value * 255.0).round().clamp(0.0, 255.0) as u8
}

/// 把现版 `Palette` 展开成统一令牌，再补上各风格独有的语义色位。
pub(crate) fn tokens_for(style: Flavor, mode: Appearance, school: ShittimSchool) -> ThemeTokens {
    let palette = palette_for_flavor(style, mode, school);
    let mut tokens = from_palette(palette);
    match style {
        Flavor::Plain => {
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
        }
        Flavor::Industrial => {
            tokens.tactical = tokens.signal;
            tokens.tactical_bright = tokens.accent_hover;
            tokens.tactical_deep = tokens.accent_hover;
            tokens.on_tactical = tokens.on_signal;
            tokens.cyan = tokens.signal;
            tokens.cyan_bright = tokens.accent_hover;
            tokens.cyan_soft = tokens.chip;
            tokens.secondary_accent = tokens.cyan;
            tokens.border_strong = tokens.rule;
            tokens.topbar_bg = tokens.paper;
            tokens.stripe = tokens.ink.with_alpha(13);
            tokens.shadow = capstan_theme::Rgba8::TRANSPARENT;
            tokens.dialogue_bg = tokens.control;
            tokens.dialogue_fg = tokens.on_control;
            tokens.like_accent = tokens.ink;
            tokens.accent_press = tokens.accent_hover;
            tokens.button_top = tokens.control;
            tokens.button_bevel = tokens.accent_hover;
            tokens.active_row_bg = capstan_theme::Rgba8::TRANSPARENT;
            tokens.active_row_fg = tokens.ink;
            tokens.bond_bg = tokens.signal;
            tokens.bond_border = tokens.signal;
            tokens.bond_fg = tokens.on_signal;
            tokens.soft_tint = tokens.chip;
        }
        Flavor::Textured => {
            let extras = shittim::extras(mode, school);
            let school_tokens = school.tokens();
            tokens.tactical = rgb(extras.tactical);
            tokens.tactical_bright = rgb(extras.tactical_bright);
            tokens.tactical_deep = rgb(extras.tactical_deep);
            tokens.on_tactical = rgb(extras.on_tactical);
            tokens.cyan = rgb(extras.cyan);
            tokens.cyan_bright = rgb(extras.cyan_bright);
            tokens.cyan_soft = rgb(extras.cyan_soft);
            tokens.secondary_accent = tokens.cyan;
            tokens.border_strong = rgb(extras.border_strong);
            tokens.topbar_bg = rgb(extras.topbar);
            tokens.stripe = rgba(extras.stripe_rgba);
            tokens.shadow = rgba(extras.shadow_rgba);
            tokens.dialogue_bg = rgba(extras.dialogue_bg_rgba);
            tokens.dialogue_fg = rgb(extras.dialogue_fg);
            tokens.like_accent = rgb(extras.momo_like);
            tokens.bond_bg = rgb(extras.momo_bond_bg);
            tokens.bond_border = rgb(extras.momo_bond_border);
            tokens.bond_fg = rgb(extras.momo_bond_fg);
            tokens.button_top = rgb(extras.btn_top);
            tokens.button_bevel = rgb(extras.btn_bevel);
            tokens.soft_tint = rgb(extras.school_soft);
            tokens.accent_press = if mode.is_dark() {
                rgb(school_tokens.plana_bevel)
            } else {
                rgb(school_tokens.deep)
            };
            tokens.active_row_bg = tokens.signal.with_alpha(36).composite_over(tokens.panel);
            tokens.active_row_fg = tokens.signal;
        }
    }
    tokens
}

fn token_soft_tint(mode: Appearance) -> capstan_theme::Rgba8 {
    if mode.is_dark() {
        rgb(0x26_31_4c)
    } else {
        rgb(0xee_f2_ff)
    }
}

fn from_palette(palette: &Palette) -> ThemeTokens {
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

pub(crate) fn geometry(style: Flavor) -> Geometry {
    match style {
        Flavor::Plain => Geometry {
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
                corners: Vec::new(),
            },
            artist_avatar_shape: AvatarShape::Circle,
            card_shadow: CardShadow {
                enabled: true,
                blur: 20.0,
                offset_y: 8.0,
                spread: 0.0,
            },
        },
        Flavor::Industrial => Geometry {
            radius: Radius {
                sm: 0.0,
                controls: 0.0,
                md: 0.0,
                lg: 0.0,
                pill: 0.0,
            },
            corner_cut: CornerCut {
                enabled: true,
                size: 8.0,
                corners: vec![Corner::Tl, Corner::Br],
            },
            artist_avatar_shape: AvatarShape::Square,
            card_shadow: CardShadow {
                enabled: false,
                blur: 0.0,
                offset_y: 0.0,
                spread: 0.0,
            },
        },
        Flavor::Textured => Geometry {
            radius: Radius {
                sm: 6.0,
                controls: 8.0,
                md: 10.0,
                lg: 14.0,
                pill: 999.0,
            },
            corner_cut: CornerCut {
                enabled: false,
                size: 0.0,
                corners: Vec::new(),
            },
            artist_avatar_shape: AvatarShape::Circle,
            card_shadow: CardShadow {
                enabled: true,
                blur: 12.0,
                offset_y: 4.0,
                spread: 0.0,
            },
        },
    }
}

pub(crate) fn motion(style: Flavor) -> Motion {
    let durations = match style {
        Flavor::Industrial => Durations {
            hover: 280,
            hover_row: 250,
            panel_in: 280,
            panel_out: 240,
            page: 360,
            seg: 280,
            nav: 360,
            toast_in: 280,
            toast_out: 160,
        },
        Flavor::Textured => Durations {
            hover: 120,
            hover_row: 120,
            panel_in: 180,
            panel_out: 150,
            page: 180,
            seg: 160,
            nav: 180,
            toast_in: 180,
            toast_out: 140,
        },
        Flavor::Plain => Durations {
            hover: 150,
            hover_row: 140,
            panel_in: 180,
            panel_out: 150,
            page: 180,
            seg: 160,
            nav: 180,
            toast_in: 180,
            toast_out: 140,
        },
    };
    let easing = match style {
        Flavor::Industrial => Easing {
            standard: [0.2, 0.7, 0.1, 1.0],
            mechanical: [0.7, 0.0, 0.2, 1.0],
            snap: [0.16, 1.0, 0.3, 1.0],
        },
        Flavor::Plain | Flavor::Textured => Easing::default(),
    };
    Motion {
        hover_effect: match style {
            Flavor::Industrial => HoverEffect::WipeHorizontal,
            Flavor::Textured => HoverEffect::Instant,
            Flavor::Plain => HoverEffect::Fade,
        },
        spinner_style: match style {
            Flavor::Textured => SpinnerStyle::ConcentricHalo,
            Flavor::Industrial | Flavor::Plain => SpinnerStyle::Standard,
        },
        durations_ms: durations,
        easing,
    }
}

pub(crate) fn typography(style: Flavor) -> Typography {
    let mut fallbacks = FontFallbacks {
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
    };
    if style == Flavor::Textured {
        fallbacks
            .windows
            .insert(0, "Resource Han Rounded CN".to_owned());
        fallbacks
            .macos
            .insert(0, "Resource Han Rounded CN".to_owned());
        fallbacks
            .linux
            .insert(0, "Resource Han Rounded CN".to_owned());
    }
    Typography {
        ui_font: Some("Saira".to_owned()),
        field_font: Some("Saira Field".to_owned()),
        label_font: Some("Saira Label".to_owned()),
        fonts: Vec::new(),
        fallbacks,
    }
}
