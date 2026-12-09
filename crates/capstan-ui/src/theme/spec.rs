//! 内置 `Default` 主题规格。主程序只编译进 `Default`，Endfield、Shittim 等主题全部
//! 由主题包提供；这里保留一套最小的派生逻辑，供主题包缺失时兜底。

use capstan_theme::{
    CardShadow, Corner, CornerCut, FontFallbacks, Geometry, Motion, Radius, ThemeTokens, Typography,
};

use super::Appearance;

/// 内置浅色与深色的完整令牌。与主题包共用 `TokenOverrides::resolve()`，不再单独维护
/// 一套写死的派生值；主题包只覆写 `signal` 时，内置主题与包内默认表现一致。
pub(crate) fn tokens(mode: Appearance) -> ThemeTokens {
    capstan_theme::default_tokens(theme_appearance(mode))
}

fn theme_appearance(mode: Appearance) -> capstan_theme::Appearance {
    if mode.is_dark() {
        capstan_theme::Appearance::Dark
    } else {
        capstan_theme::Appearance::Light
    }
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

#[cfg(test)]
mod tests {
    use super::{Appearance, tokens};
    use capstan_theme::{Appearance as ThemeAppearance, ThemeTokens, TokenOverrides};

    #[test]
    fn builtin_tokens_match_the_theme_pack_default() {
        for (mode, appearance) in [
            (Appearance::Light, ThemeAppearance::Light),
            (Appearance::Dark, ThemeAppearance::Dark),
        ] {
            let tokens = tokens(mode);
            assert_eq!(
                tokens,
                TokenOverrides::default().resolve(&ThemeTokens::builtin(appearance))
            );

            // 这三条原先正是内置 Default 与主题包分叉的地方。
            assert_eq!(tokens.border_strong, tokens.rule.mix(tokens.ink, 0.30));
            assert_eq!(tokens.active_row_fg, tokens.ink);
            assert_eq!(tokens.dialogue_bg, tokens.panel);
            assert_eq!(tokens.bond_bg, tokens.chip);
            assert_eq!(tokens.bond_border, tokens.border_strong);
            assert_eq!(tokens.bond_fg, tokens.ink2);
            assert_eq!(tokens.stripe, tokens.signal.with_alpha(89));
            assert_ne!(tokens.shadow, capstan_theme::Rgba8::TRANSPARENT);
        }
    }
}
