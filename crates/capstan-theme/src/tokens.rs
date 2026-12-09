//! 统一语义令牌。主题包只需要配置基础色位，其余按规则派生；
//! 内置 `Default` 把全部字段写死，保证抽离前后像素级一致。

use serde::{Deserialize, Serialize};

use crate::color::Rgba8;

/// 明暗。与存档里的 `appearance` 同名。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Appearance {
    #[default]
    Light,
    Dark,
}

impl Appearance {
    #[must_use]
    pub const fn is_dark(self) -> bool {
        matches!(self, Self::Dark)
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }
}

macro_rules! token_fields {
    ($($name:ident),* $(,)?) => {
        /// 主题包可覆写的令牌。未写的字段为 `None`，由基线或派生规则补齐。
        #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
        #[serde(default)]
        pub struct TokenOverrides {
            $(#[serde(skip_serializing_if = "Option::is_none")] pub $name: Option<Rgba8>,)*
        }

        /// 解析后的完整令牌，UI 只读这一份。
        #[derive(Clone, Copy, Debug, PartialEq)]
        pub struct ThemeTokens {
            $(pub $name: Rgba8,)*
        }

        impl TokenOverrides {
            /// 把一套完整令牌全部展开成显式覆写，用于导出主题包。
            #[must_use]
            pub fn from_tokens(tokens: &ThemeTokens) -> Self {
                Self {
                    $($name: Some(tokens.$name),)*
                }
            }

            /// 只写入显式给出的字段。
            pub fn apply_to(&self, base: &mut ThemeTokens) {
                $(if let Some(value) = self.$name { base.$name = value; })*
            }

            #[must_use]
            pub fn is_empty(&self) -> bool {
                $(self.$name.is_none() &&)* true
            }

            /// 用 `other` 里显式给出的字段覆盖自身，用于「基础 → 变体」叠加。
            #[must_use]
            pub fn merged(&self, other: &Self) -> Self {
                let mut out = self.clone();
                $(if other.$name.is_some() { out.$name = other.$name; })*
                out
            }

            #[must_use]
            pub fn get(&self, name: &str) -> Option<Rgba8> {
                match name {
                    $(stringify!($name) => self.$name,)*
                    _ => None,
                }
            }
        }

        impl ThemeTokens {
            #[must_use]
            pub fn get(&self, name: &str) -> Option<Rgba8> {
                match name {
                    $(stringify!($name) => Some(self.$name),)*
                    _ => None,
                }
            }
        }
    };
}

token_fields!(
    paper,
    panel,
    ink,
    ink2,
    faint,
    rule,
    rule_soft,
    chip,
    signal,
    on_signal,
    accent_hover,
    mark,
    hover,
    cursor,
    tag_bg,
    tag_fg,
    scrim,
    danger,
    on_danger,
    control,
    on_control,
    control_hover,
    on_control_hover,
    trace,
    accent_press,
    active_row_bg,
    active_row_fg,
    like_accent,
    bond_bg,
    bond_border,
    bond_fg,
    tactical,
    on_tactical,
    secondary_accent,
    tactical_bright,
    tactical_deep,
    cyan,
    cyan_bright,
    cyan_soft,
    button_top,
    button_bevel,
    border_strong,
    topbar_bg,
    dialogue_bg,
    dialogue_fg,
    soft_tint,
    stripe,
    shadow,
);

/// 全部语义令牌名。设置页的「高级令牌」折叠面板与打包 CLI 用它枚举可覆写字段。
#[must_use]
pub const fn token_names() -> &'static [&'static str] {
    &[
        "paper",
        "panel",
        "ink",
        "ink2",
        "faint",
        "rule",
        "rule_soft",
        "chip",
        "signal",
        "on_signal",
        "accent_hover",
        "mark",
        "hover",
        "cursor",
        "tag_bg",
        "tag_fg",
        "scrim",
        "danger",
        "on_danger",
        "control",
        "on_control",
        "control_hover",
        "on_control_hover",
        "trace",
        "accent_press",
        "active_row_bg",
        "active_row_fg",
        "like_accent",
        "bond_bg",
        "bond_border",
        "bond_fg",
        "tactical",
        "on_tactical",
        "secondary_accent",
        "tactical_bright",
        "tactical_deep",
        "cyan",
        "cyan_bright",
        "cyan_soft",
        "button_top",
        "button_bevel",
        "border_strong",
        "topbar_bg",
        "dialogue_bg",
        "dialogue_fg",
        "soft_tint",
        "stripe",
        "shadow",
    ]
}

const fn c(rgb: u32, alpha: u8) -> Rgba8 {
    Rgba8::from_rgb24(rgb).with_alpha(alpha)
}

/// 内置 `Default` 浅色。数值来自 `capstan-ui` 的 `DEFAULT_LIGHT`，抽离主题包后不得漂移。
pub const BUILTIN_LIGHT: ThemeTokens = ThemeTokens {
    paper: c(0x00ff_ffff, 255),
    panel: c(0x00ff_ffff, 255),
    ink: c(0x0016_1616, 255),
    ink2: c(0x0059_595c, 255),
    faint: c(0x005c_5c62, 255),
    rule: c(0x00e8_e8ed, 255),
    rule_soft: c(0x00f0_f0f4, 255),
    chip: c(0x00f5_f5f7, 255),
    signal: c(0x0033_5eea, 255),
    on_signal: c(0x00ff_ffff, 255),
    accent_hover: c(0x0028_4fd4, 255),
    mark: c(0x0033_5eea, 46),
    hover: c(0x00f5_f5f7, 255),
    cursor: c(0x00d6_ddf6, 255),
    tag_bg: c(0x00ee_f0f4, 255),
    tag_fg: c(0x002b_2d38, 255),
    scrim: c(0x0000_0000, 115),
    danger: c(0x00d9_3025, 255),
    on_danger: c(0x00ff_ffff, 255),
    control: c(0x0033_5eea, 255),
    on_control: c(0x00ff_ffff, 255),
    control_hover: c(0x0028_4fd4, 255),
    on_control_hover: c(0x00ff_ffff, 255),
    trace: c(0x0033_5eea, 255),
    accent_press: c(0x0028_4fd4, 255),
    active_row_bg: c(0x00ea_effd, 255),
    active_row_fg: c(0x0033_5eea, 255),
    like_accent: c(0x0033_5eea, 255),
    bond_bg: c(0x00ea_effd, 255),
    bond_border: c(0x00c7_d3f5, 255),
    bond_fg: c(0x0033_5eea, 255),
    tactical: c(0x0033_5eea, 255),
    on_tactical: c(0x00ff_ffff, 255),
    secondary_accent: c(0x0033_5eea, 255),
    tactical_bright: c(0x0028_4fd4, 255),
    tactical_deep: c(0x0028_4fd4, 255),
    cyan: c(0x0033_5eea, 255),
    cyan_bright: c(0x0028_4fd4, 255),
    cyan_soft: c(0x00ee_f2ff, 255),
    button_top: c(0x0033_5eea, 255),
    button_bevel: c(0x0028_4fd4, 255),
    border_strong: c(0x00dc_dce4, 255),
    topbar_bg: c(0x00ff_ffff, 255),
    dialogue_bg: c(0x00ff_ffff, 255),
    dialogue_fg: c(0x0016_1616, 255),
    soft_tint: c(0x00ee_f2ff, 255),
    stripe: c(0x0033_5eea, 89),
    shadow: c(0x0000_0000, 22),
};

/// 内置 `Default` 深色，数值来自 `DEFAULT_DARK`。
pub const BUILTIN_DARK: ThemeTokens = ThemeTokens {
    paper: c(0x0022_2222, 255),
    panel: c(0x0022_2222, 255),
    ink: c(0x00ff_ffff, 255),
    ink2: c(0x00c8_c8ce, 255),
    faint: c(0x00b2_b2ba, 255),
    rule: c(0x0035_3538, 255),
    rule_soft: c(0x002c_2c2f, 255),
    chip: c(0x0032_3234, 255),
    signal: c(0x0033_5eea, 255),
    on_signal: c(0x00ff_ffff, 255),
    accent_hover: c(0x0028_4fd4, 255),
    mark: c(0x0055_7aff, 66),
    hover: c(0x002a_2a2d, 255),
    cursor: c(0x003b_4257, 255),
    tag_bg: c(0x0038_383c, 255),
    tag_fg: c(0x00f4_f4f6, 255),
    scrim: c(0x0000_0000, 158),
    danger: c(0x00ff_6b6b, 255),
    on_danger: c(0x0016_1616, 255),
    control: c(0x0033_5eea, 255),
    on_control: c(0x00ff_ffff, 255),
    control_hover: c(0x0028_4fd4, 255),
    on_control_hover: c(0x00ff_ffff, 255),
    trace: c(0x0082_a8ff, 255),
    accent_press: c(0x0028_4fd4, 255),
    active_row_bg: c(0x0026_314c, 255),
    active_row_fg: c(0x0082_a8ff, 255),
    like_accent: c(0x0082_a8ff, 255),
    bond_bg: c(0x0026_314c, 255),
    bond_border: c(0x003e_4e75, 255),
    bond_fg: c(0x0082_a8ff, 255),
    tactical: c(0x0033_5eea, 255),
    on_tactical: c(0x00ff_ffff, 255),
    secondary_accent: c(0x0033_5eea, 255),
    tactical_bright: c(0x0028_4fd4, 255),
    tactical_deep: c(0x0028_4fd4, 255),
    cyan: c(0x0033_5eea, 255),
    cyan_bright: c(0x0028_4fd4, 255),
    cyan_soft: c(0x0026_314c, 255),
    button_top: c(0x0033_5eea, 255),
    button_bevel: c(0x0028_4fd4, 255),
    border_strong: c(0x0046_464b, 255),
    topbar_bg: c(0x0022_2222, 255),
    dialogue_bg: c(0x0022_2222, 255),
    dialogue_fg: c(0x00ed_eded, 255),
    soft_tint: c(0x0026_314c, 255),
    stripe: c(0x0033_5eea, 89),
    shadow: c(0x0000_0000, 64),
};

impl ThemeTokens {
    /// 内置默认主题的完整令牌。
    #[must_use]
    pub const fn builtin(appearance: Appearance) -> Self {
        match appearance {
            Appearance::Light => BUILTIN_LIGHT,
            Appearance::Dark => BUILTIN_DARK,
        }
    }

    /// 表面是否纯黑。纯黑在 OLED 上会与主题包的柔和阴影脱节，作为体检警告。
    #[must_use]
    pub fn is_pure_black_surface(&self) -> bool {
        self.paper.is_pure_black() || self.panel.is_pure_black()
    }
}

/// 由内置基线与派生规则解析出的默认令牌。内置 `Default` 与主题包共用这一份，
/// 避免同一主题在「内置」和「打包后」两种形态下出现不同颜色。
#[must_use]
pub fn default_tokens(appearance: Appearance) -> ThemeTokens {
    TokenOverrides::default().resolve(&ThemeTokens::builtin(appearance))
}

impl TokenOverrides {
    /// 给一个默认前景，黑或白，选对比度更高的那个。
    /// 社区主题只改强调色时，按钮与色块上的字不会突然读不出来。
    fn readable_on(background: Rgba8) -> Rgba8 {
        let dark = Rgba8::rgb(0x16, 0x16, 0x16);
        if dark.contrast_ratio(background) >= Rgba8::WHITE.contrast_ratio(background) {
            dark
        } else {
            Rgba8::WHITE
        }
    }

    /// 先把显式值压到基线，再按规则补齐未显式给出的派生色。派生只读取最终的基础色，
    /// 因此社区主题只改一个 `signal`，选中行、条纹与战术高亮就会一起变化，不必逐条配置。
    #[must_use]
    pub fn resolve(&self, base: &ThemeTokens) -> ThemeTokens {
        let mut out = *base;
        self.apply_to(&mut out);

        if self.border_strong.is_none() {
            out.border_strong = out.rule.mix(out.ink, 0.30);
        }
        if self.accent_press.is_none() {
            out.accent_press = out.accent_hover;
        }
        if self.on_signal.is_none() {
            out.on_signal = Self::readable_on(out.signal);
        }
        if self.on_control.is_none() {
            out.on_control = Self::readable_on(out.control);
        }
        if self.on_control_hover.is_none() {
            out.on_control_hover = Self::readable_on(out.control_hover);
        }
        if self.on_danger.is_none() {
            out.on_danger = Self::readable_on(out.danger);
        }
        if self.trace.is_none() {
            // 深色外壳上的焦点环需要提亮，纯强调色对深底往往不到 3:1。
            out.trace = if out.paper.relative_luminance() < 0.5 {
                out.signal.mix(Rgba8::WHITE, 0.45)
            } else {
                out.signal
            };
        }
        if self.active_row_bg.is_none() {
            out.active_row_bg = out.signal.with_alpha(36).composite_over(out.panel);
        }
        if self.active_row_fg.is_none() {
            // 选中行底色已被强调色提亮，前景用正文墨色才能稳定过 AA。
            out.active_row_fg = out.ink;
        }
        if self.like_accent.is_none() {
            out.like_accent = out.trace;
        }
        if self.bond_bg.is_none() {
            out.bond_bg = out.chip;
        }
        if self.bond_border.is_none() {
            out.bond_border = out.border_strong;
        }
        if self.bond_fg.is_none() {
            out.bond_fg = out.ink2;
        }
        if self.tactical.is_none() {
            out.tactical = out.signal;
        }
        if self.on_tactical.is_none() {
            out.on_tactical = Self::readable_on(out.tactical);
        }
        if self.secondary_accent.is_none() {
            out.secondary_accent = out.signal;
        }
        if self.tactical_bright.is_none() {
            out.tactical_bright = out.accent_hover;
        }
        if self.tactical_deep.is_none() {
            out.tactical_deep = out.accent_hover;
        }
        if self.cyan.is_none() {
            out.cyan = out.signal;
        }
        if self.cyan_bright.is_none() {
            out.cyan_bright = out.accent_hover;
        }
        if self.button_top.is_none() {
            out.button_top = out.control;
        }
        if self.button_bevel.is_none() {
            out.button_bevel = out.accent_hover;
        }
        if self.topbar_bg.is_none() {
            out.topbar_bg = out.paper;
        }
        if self.dialogue_bg.is_none() {
            out.dialogue_bg = out.panel;
        }
        if self.dialogue_fg.is_none() {
            out.dialogue_fg = out.ink;
        }
        if self.soft_tint.is_none() {
            out.soft_tint = out.hover;
        }
        if self.cyan_soft.is_none() {
            out.cyan_soft = out.soft_tint;
        }
        if self.stripe.is_none() {
            out.stripe = out.signal.with_alpha(89);
        }
        if self.shadow.is_none() {
            let alpha = if out.paper.relative_luminance() < 0.5 {
                64
            } else {
                22
            };
            out.shadow = Rgba8::BLACK.with_alpha(alpha);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::{Appearance, BUILTIN_DARK, BUILTIN_LIGHT, ThemeTokens, TokenOverrides};
    use crate::color::Rgba8;

    #[test]
    fn builtin_values_match_the_ui_palette() {
        assert_eq!(BUILTIN_LIGHT.panel, Rgba8::WHITE);
        assert_eq!(BUILTIN_LIGHT.signal, Rgba8::rgb(0x33, 0x5e, 0xea));
        assert_eq!(BUILTIN_LIGHT.ink, Rgba8::rgb(0x16, 0x16, 0x16));
        assert_eq!(BUILTIN_LIGHT.active_row_bg, Rgba8::rgb(0xea, 0xef, 0xfd));
        assert_eq!(BUILTIN_DARK.panel, Rgba8::rgb(0x22, 0x22, 0x22));
        assert_eq!(BUILTIN_DARK.ink, Rgba8::WHITE);
        assert_eq!(BUILTIN_DARK.trace, Rgba8::rgb(0x82, 0xa8, 0xff));
        assert_eq!(BUILTIN_DARK.active_row_bg, Rgba8::rgb(0x26, 0x31, 0x4c));
        assert_eq!(BUILTIN_LIGHT, ThemeTokens::builtin(Appearance::Light));
    }

    #[test]
    fn partial_theme_derives_the_rest_from_its_accent() {
        let red = Rgba8::rgb(0xc0, 0x20, 0x20);
        let overrides = TokenOverrides {
            signal: Some(red),
            ..TokenOverrides::default()
        };
        let tokens = overrides.resolve(&ThemeTokens::builtin(Appearance::Light));
        assert_eq!(tokens.active_row_fg, tokens.ink);
        assert_eq!(tokens.tactical, red);
        assert_eq!(tokens.stripe.with_alpha(255), red);
        assert!(
            tokens.active_row_bg.r > tokens.active_row_bg.b,
            "派生选中行必须跟随强调色相"
        );
    }

    #[test]
    fn explicit_derived_fields_are_not_overwritten() {
        let custom = Rgba8::rgb(0x11, 0x22, 0x33);
        let overrides = TokenOverrides {
            signal: Some(Rgba8::rgb(0xc0, 0x20, 0x20)),
            active_row_bg: Some(custom),
            ..TokenOverrides::default()
        };
        let tokens = overrides.resolve(&ThemeTokens::builtin(Appearance::Dark));
        assert_eq!(tokens.active_row_bg, custom);
    }

    #[test]
    fn merged_prefers_the_later_override() {
        let base = TokenOverrides {
            signal: Some(Rgba8::rgb(1, 2, 3)),
            paper: Some(Rgba8::rgb(4, 5, 6)),
            ..TokenOverrides::default()
        };
        let variant = TokenOverrides {
            paper: Some(Rgba8::rgb(7, 8, 9)),
            ..TokenOverrides::default()
        };
        let merged = base.merged(&variant);
        assert_eq!(merged.signal, Some(Rgba8::rgb(1, 2, 3)));
        assert_eq!(merged.paper, Some(Rgba8::rgb(7, 8, 9)));
    }

    #[test]
    fn token_names_cover_every_field() {
        let tokens = ThemeTokens::builtin(Appearance::Light);
        for name in super::token_names() {
            assert!(tokens.get(name).is_some(), "缺少令牌 {name}");
        }
    }
}
