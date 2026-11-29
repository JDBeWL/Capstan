//! 蔚蓝档案（Shittim Chest）风格调色板与 11 所基沃托斯学院令牌。
//! 全部色彩取自 `shittim-ui` 设计规范，浅色为 Arona、深色为 Plana，禁止使用纯黑。

use serde::{Deserialize, Serialize};

use super::{Appearance, Palette};

/// 基沃托斯 11 所学院配色主题。存档中按变体名序列化。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ShittimSchool {
    #[default]
    Schale,
    Abydos,
    Gehenna,
    Millennium,
    Trinity,
    Hyakkiyako,
    Shanhaijing,
    RedWinter,
    Valkyrie,
    Srt,
    Arius,
}

/// 单个学院的色彩配置。浅色直接取 `primary` 与 `deep`，深色取高明度 `plana_*` 以保持可读性。
#[derive(Clone, Copy, Debug)]
pub struct SchoolTokens {
    pub primary: u32,
    pub deep: u32,
    pub bright: u32,
    pub soft: u32,
    pub plana_primary: u32,
    pub plana_hover: u32,
    pub plana_bevel: u32,
}

/// Shittim 风格独有的战术黄、冰青、投影、斜纹与 `MomoTalk` 语义色位。
/// `stripe`、`shadow` 与 `dialogue_bg` 为 `RRGGBBAA`，其余为 `RRGGBB`。
#[derive(Clone, Copy, Debug)]
pub struct ShittimExtras {
    pub tactical: u32,
    pub tactical_bright: u32,
    pub tactical_deep: u32,
    pub on_tactical: u32,
    pub cyan: u32,
    pub cyan_bright: u32,
    pub cyan_soft: u32,
    pub border_strong: u32,
    pub topbar: u32,
    pub stripe_rgba: u32,
    pub shadow_rgba: u32,
    pub dialogue_bg_rgba: u32,
    pub dialogue_fg: u32,
    pub momo_like: u32,
    pub momo_bond_bg: u32,
    pub momo_bond_border: u32,
    pub momo_bond_fg: u32,
    pub btn_top: u32,
    pub btn_bevel: u32,
    pub school_soft: u32,
}

impl ShittimSchool {
    pub const ALL: &'static [Self] = &[
        Self::Schale,
        Self::Abydos,
        Self::Gehenna,
        Self::Millennium,
        Self::Trinity,
        Self::Hyakkiyako,
        Self::Shanhaijing,
        Self::RedWinter,
        Self::Valkyrie,
        Self::Srt,
        Self::Arius,
    ];

    pub const fn as_u8(self) -> u8 {
        match self {
            Self::Schale => 0,
            Self::Abydos => 1,
            Self::Gehenna => 2,
            Self::Millennium => 3,
            Self::Trinity => 4,
            Self::Hyakkiyako => 5,
            Self::Shanhaijing => 6,
            Self::RedWinter => 7,
            Self::Valkyrie => 8,
            Self::Srt => 9,
            Self::Arius => 10,
        }
    }

    pub const fn from_u8(raw: u8) -> Self {
        match raw {
            1 => Self::Abydos,
            2 => Self::Gehenna,
            3 => Self::Millennium,
            4 => Self::Trinity,
            5 => Self::Hyakkiyako,
            6 => Self::Shanhaijing,
            7 => Self::RedWinter,
            8 => Self::Valkyrie,
            9 => Self::Srt,
            10 => Self::Arius,
            _ => Self::Schale,
        }
    }

    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::Schale => "夏莱",
            Self::Abydos => "阿拜多斯",
            Self::Gehenna => "格黑娜",
            Self::Millennium => "千年",
            Self::Trinity => "圣三一",
            Self::Hyakkiyako => "百鬼夜行",
            Self::Shanhaijing => "山海经",
            Self::RedWinter => "赤冬",
            Self::Valkyrie => "瓦尔基里",
            Self::Srt => "SRT 特殊学院",
            Self::Arius => "阿里乌斯",
        }
    }

    pub const fn label_en(self) -> &'static str {
        match self {
            Self::Schale => "SCHALE",
            Self::Abydos => "Abydos",
            Self::Gehenna => "Gehenna",
            Self::Millennium => "Millennium",
            Self::Trinity => "Trinity",
            Self::Hyakkiyako => "Hyakkiyako",
            Self::Shanhaijing => "Shanhaijing",
            Self::RedWinter => "Red Winter",
            Self::Valkyrie => "Valkyrie",
            Self::Srt => "SRT",
            Self::Arius => "Arius",
        }
    }

    pub const fn label_ja(self) -> &'static str {
        match self {
            Self::Schale => "シャーレ",
            Self::Abydos => "アビドス",
            Self::Gehenna => "ゲヘナ",
            Self::Millennium => "ミレニアム",
            Self::Trinity => "トリニティ",
            Self::Hyakkiyako => "百鬼夜行",
            Self::Shanhaijing => "山海経",
            Self::RedWinter => "レッドウィンター",
            Self::Valkyrie => "ヴァルキューレ",
            Self::Srt => "SRT特殊学園",
            Self::Arius => "アリウス",
        }
    }

    pub const fn tokens(self) -> SchoolTokens {
        match self {
            Self::Schale => SchoolTokens {
                primary: 0x00_76_DC,
                deep: 0x00_5B_B2,
                bright: 0x38_B6_FF,
                soft: 0xE4_F4_FF,
                plana_primary: 0xF2_8B_B2,
                plana_hover: 0xFF_AF_CC,
                plana_bevel: 0xBD_54_7C,
            },
            Self::Abydos => SchoolTokens {
                primary: 0x03_7F_A8,
                deep: 0x02_61_82,
                bright: 0x3C_C6_F4,
                soft: 0xDC_F5_FD,
                plana_primary: 0x3C_C6_F4,
                plana_hover: 0x70_D8_FA,
                plana_bevel: 0x1A_8C_B5,
            },
            Self::Gehenna => SchoolTokens {
                primary: 0xC9_35_31,
                deep: 0x9E_26_23,
                bright: 0xE8_5E_5A,
                soft: 0xFD_E6_E5,
                plana_primary: 0xEF_6A_66,
                plana_hover: 0xF6_92_8F,
                plana_bevel: 0xA8_32_2E,
            },
            Self::Millennium => SchoolTokens {
                primary: 0x2E_61_D8,
                deep: 0x21_48_A8,
                bright: 0x67_95_FF,
                soft: 0xE5_EC_FF,
                plana_primary: 0x73_9E_FF,
                plana_hover: 0x9B_B9_FF,
                plana_bevel: 0x38_61_C2,
            },
            Self::Trinity => SchoolTokens {
                primary: 0xA3_5E_00,
                deep: 0x7D_47_00,
                bright: 0xF2_B0_43,
                soft: 0xFF_F2_DC,
                plana_primary: 0xF2_B0_43,
                plana_hover: 0xF7_C7_72,
                plana_bevel: 0xB8_7A_14,
            },
            Self::Hyakkiyako => SchoolTokens {
                primary: 0xBE_32_6A,
                deep: 0x94_23_50,
                bright: 0xF0_6E_A1,
                soft: 0xFC_E4_EE,
                plana_primary: 0xF0_74_A4,
                plana_hover: 0xF6_9B_BE,
                plana_bevel: 0xB0_3E_6C,
            },
            Self::Shanhaijing => SchoolTokens {
                primary: 0x0C_82_39,
                deep: 0x08_63_2B,
                bright: 0x28_C7_6F,
                soft: 0xE0_F8_EA,
                plana_primary: 0x38_CC_7A,
                plana_hover: 0x66_DC_9B,
                plana_bevel: 0x16_8C_4B,
            },
            Self::RedWinter => SchoolTokens {
                primary: 0xA6_32_4E,
                deep: 0x80_23_3A,
                bright: 0xD6_5A_78,
                soft: 0xFA_E5_EA,
                plana_primary: 0xE6_74_90,
                plana_hover: 0xF0_9B_B0,
                plana_bevel: 0x96_2F_48,
            },
            Self::Valkyrie => SchoolTokens {
                primary: 0x4A_56_A6,
                deep: 0x37_41_82,
                bright: 0x8F_99_DE,
                soft: 0xEA_EC_FA,
                plana_primary: 0x94_9E_E3,
                plana_hover: 0xB3_BB_EF,
                plana_bevel: 0x5A_64_A8,
            },
            Self::Srt => SchoolTokens {
                primary: 0x46_65_87,
                deep: 0x33_4C_69,
                bright: 0x8A_A8_C7,
                soft: 0xE6_EE_F5,
                plana_primary: 0x8E_AA_CC,
                plana_hover: 0xAF_C6_E0,
                plana_bevel: 0x53_70_8F,
            },
            Self::Arius => SchoolTokens {
                primary: 0x3F_49_59,
                deep: 0x2C_34_40,
                bright: 0x7A_86_99,
                soft: 0xE9_EC_EF,
                plana_primary: 0x98_A2_B3,
                plana_hover: 0xB4_BC_C9,
                plana_bevel: 0x4C_56_66,
            },
        }
    }
}

const fn make_arona(school: ShittimSchool) -> Palette {
    let t = school.tokens();
    Palette {
        paper: 0xF2_F8_FE,
        panel: 0xFF_FF_FF,
        ink: 0x22_38_50,
        ink2: 0x40_56_6E,
        faint: 0x4B_60_76,
        rule: 0xD4_E6_F6,
        rule_soft: 0xE6_F2_FC,
        chip: 0xE8_F4_FE,
        signal: t.primary,
        on_signal: 0xFF_FF_FF,
        accent_hover: t.deep,
        mark_color: 0x38_B6_FF,
        mark_alpha: 0.28,
        hover: 0xF0_F7_FE,
        cursor: 0xD2_E8_FA,
        tag_bg: 0xE4_F2_FE,
        tag_fg: 0x22_38_50,
        scrim: 0x16_29_3E,
        scrim_alpha: 0.50,
        danger: 0xCC_33_3B,
        on_danger: 0xFF_FF_FF,
        control: t.primary,
        on_control: 0xFF_FF_FF,
        control_hover: t.deep,
        on_control_hover: 0xFF_FF_FF,
        trace: t.primary,
    }
}

const fn make_plana(school: ShittimSchool) -> Palette {
    let t = school.tokens();
    Palette {
        paper: 0x16_16_1B,
        panel: 0x1E_1F_26,
        ink: 0xF4_F2_F7,
        ink2: 0xC8_C5_D2,
        faint: 0xA6_A3_B3,
        rule: 0x33_33_40,
        rule_soft: 0x272732,
        chip: 0x282832,
        signal: t.plana_primary,
        on_signal: 0x18_13_1B,
        accent_hover: t.plana_hover,
        mark_color: 0xF2_8B_B2,
        mark_alpha: 0.24,
        hover: 0x16_16_1B,
        cursor: 0x33_32_3F,
        tag_bg: 0x2D_26_33,
        tag_fg: 0xF6_F2_F9,
        scrim: 0x0C_0C_10,
        scrim_alpha: 0.65,
        danger: 0xFF_72_7A,
        on_danger: 0x18_13_1B,
        control: t.plana_primary,
        on_control: 0x18_13_1B,
        control_hover: t.plana_hover,
        on_control_hover: 0x18_13_1B,
        trace: t.plana_primary,
    }
}

static ARONA_PALETTES: [Palette; 11] = [
    make_arona(ShittimSchool::Schale),
    make_arona(ShittimSchool::Abydos),
    make_arona(ShittimSchool::Gehenna),
    make_arona(ShittimSchool::Millennium),
    make_arona(ShittimSchool::Trinity),
    make_arona(ShittimSchool::Hyakkiyako),
    make_arona(ShittimSchool::Shanhaijing),
    make_arona(ShittimSchool::RedWinter),
    make_arona(ShittimSchool::Valkyrie),
    make_arona(ShittimSchool::Srt),
    make_arona(ShittimSchool::Arius),
];

static PLANA_PALETTES: [Palette; 11] = [
    make_plana(ShittimSchool::Schale),
    make_plana(ShittimSchool::Abydos),
    make_plana(ShittimSchool::Gehenna),
    make_plana(ShittimSchool::Millennium),
    make_plana(ShittimSchool::Trinity),
    make_plana(ShittimSchool::Hyakkiyako),
    make_plana(ShittimSchool::Shanhaijing),
    make_plana(ShittimSchool::RedWinter),
    make_plana(ShittimSchool::Valkyrie),
    make_plana(ShittimSchool::Srt),
    make_plana(ShittimSchool::Arius),
];

pub(crate) fn palette(mode: Appearance, school: ShittimSchool) -> &'static Palette {
    let idx = usize::from(school.as_u8());
    if mode.is_dark() {
        &PLANA_PALETTES[idx]
    } else {
        &ARONA_PALETTES[idx]
    }
}

pub(crate) const fn extras(mode: Appearance, school: ShittimSchool) -> ShittimExtras {
    let t = school.tokens();
    if matches!(mode, Appearance::Dark) {
        let (cyan, cyan_bright) = if matches!(school, ShittimSchool::Schale) {
            (0xFF_AD_CA, 0xFF_CC_DF)
        } else {
            (t.plana_hover, t.plana_hover)
        };
        ShittimExtras {
            tactical: 0xE8_C9_4F,
            tactical_bright: 0xFF_E8_75,
            tactical_deep: 0xAD8B16,
            on_tactical: 0x1C1A16,
            cyan,
            cyan_bright,
            cyan_soft: 0x2D_22_2C,
            border_strong: 0x4A_4A_5C,
            topbar: 0x1A_1A_21,
            stripe_rgba: 0xF2_8B_B2_1A,
            shadow_rgba: 0x0A_0A_0E_8C,
            dialogue_bg_rgba: 0x16_16_1C_F0,
            dialogue_fg: 0xF4_F2_F7,
            momo_like: 0xFF_9E_BC,
            momo_bond_bg: 0x31_20_2A,
            momo_bond_border: 0xA6_4D_6C,
            momo_bond_fg: 0xFF_9E_BC,
            btn_top: t.plana_hover,
            btn_bevel: t.plana_bevel,
            school_soft: 0x2A_26_30,
        }
    } else {
        let (cyan, cyan_bright) = if matches!(school, ShittimSchool::Schale) {
            (0x38_B6_FF, 0x8A_D8_FF)
        } else {
            (t.bright, t.bright)
        };
        ShittimExtras {
            tactical: 0xF7_D6_48,
            tactical_bright: 0xFF_E8_75,
            tactical_deep: 0xC4_9E_14,
            on_tactical: 0x1E_32_4A,
            cyan,
            cyan_bright,
            cyan_soft: 0xE6_F6_FF,
            border_strong: 0xA6_C8_E8,
            topbar: 0xF5_FA_FF,
            stripe_rgba: 0x12_8A_FA_18,
            shadow_rgba: 0x22_38_50_24,
            dialogue_bg_rgba: 0x21_34_4D_EB,
            dialogue_fg: 0xF4_F8_FC,
            momo_like: 0xB9_31_52,
            momo_bond_bg: 0xFF_EF_F2,
            momo_bond_border: 0xF2_9C_B0,
            momo_bond_fg: 0xB9_31_52,
            btn_top: t.bright,
            btn_bevel: t.deep,
            school_soft: t.soft,
        }
    }
}
