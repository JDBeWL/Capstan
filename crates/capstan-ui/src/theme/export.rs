//! 官方主题包导出与逐令牌 parity 校验。
//!
//! 这里只在测试中编译：`#[ignore]` 的导出用例把终末地与蔚蓝档案写成
//! `packages/themes/{endfield,shittim}/theme.toml` 并复制贴图；
//! 非忽略用例在 CI 中加载这两个包，逐令牌比对现版调色板。
//! 这样「抽离成包」与「像素不变」由同一份数据保证，而不是靠人工抄色值。

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use capstan_theme::{
    AppearanceLabels, BakeMode, ColorRef, LeadingIndicator, Palettes, Slot, SlotLayer, ThemeId,
    ThemeManifest, ThemePackage, ThemeVariant, TokenOverrides,
};

use super::spec::{geometry, motion, tokens_for, typography};
use super::{Appearance, Flavor, ShittimSchool};

const ENDFIELD_ID: &str = "official.endfield";
const SHITTIM_ID: &str = "official.shittim";

fn endfield_slots(mode: Appearance) -> BTreeMap<String, Slot> {
    let tokens = tokens_for(Flavor::Industrial, mode, ShittimSchool::Schale);
    BTreeMap::from([
        (
            "window.top_strip".to_owned(),
            Slot::TriColorStrip {
                colors: vec![
                    capstan_theme::Rgba8::rgb(0xff, 0x00, 0xf0),
                    tokens.signal,
                    capstan_theme::Rgba8::rgb(0x00, 0xff, 0xa2),
                ],
                height: 3.0,
                sweep_on_start: true,
            },
        ),
        (
            "page.backdrop".to_owned(),
            Slot::ContourTerrain {
                color: Some(ColorRef::new("text")),
                density: 1.0,
                inset: 0.0,
            },
        ),
        (
            "section.eyebrow".to_owned(),
            Slot::StripePattern {
                color: ColorRef::new("accent"),
                angle: 45.0,
                width: 1.5,
                gap: 9.2,
            },
        ),
    ])
}

fn shittim_slots() -> BTreeMap<String, Slot> {
    let slice3 = |asset: &str, borders: [u32; 4]| Slot::Slice3 {
        asset: asset.to_owned(),
        borders,
        bake: BakeMode::CrystalTintAccent,
        leading_indicator: None,
        tint: None,
    };
    let slice9 = |asset: &str, borders: [u32; 4]| Slot::Slice9 {
        asset: asset.to_owned(),
        borders,
        bake: BakeMode::SurfaceAdaptive,
    };
    let mut slots = BTreeMap::new();
    slots.insert(
        "page.backdrop".to_owned(),
        Slot::Stack {
            layers: vec![
                SlotLayer::TiledImage {
                    asset: "assets/bg_mosaic.png".to_owned(),
                    bake: BakeMode::MosaicAdaptive,
                    tile_w: 242.0,
                    tile_h: 138.67,
                    opacity: None,
                },
                SlotLayer::TopGradient {
                    color: ColorRef::new("accent"),
                    alpha_light: 0.045,
                    alpha_dark: 0.06,
                    height: 220.0,
                },
                SlotLayer::CornerWatermark {
                    asset: "assets/schale_crest.png".to_owned(),
                    bake: BakeMode::TintAccent,
                    size: 176.0,
                    top: 24.0,
                    right: 32.0,
                },
            ],
        },
    );
    slots.insert(
        "nav.active_plate".to_owned(),
        Slot::Slice3 {
            asset: "assets/navigator_bg.png".to_owned(),
            borders: [28, 0, 230, 0],
            bake: BakeMode::CrystalTintAccent,
            leading_indicator: Some(LeadingIndicator {
                width: 3.0,
                inset_y: 9.0,
                color: ColorRef::new("on_accent"),
            }),
            tint: None,
        },
    );
    slots.insert(
        "nav.tab".to_owned(),
        slice3("assets/tab_bg.png", [50, 0, 170, 0]),
    );
    slots.insert(
        "nav.tab_selected".to_owned(),
        slice3("assets/tab_selected_bg.png", [50, 0, 170, 0]),
    );
    slots.insert(
        "dialog".to_owned(),
        slice9("assets/dialog_bg.png", [81, 47, 118, 83]),
    );
    slots.insert(
        "dialog.plain".to_owned(),
        slice9("assets/dialog_plain_bg.png", [74, 88, 128, 112]),
    );
    slots.insert(
        "dialog.ok_button".to_owned(),
        slice3("assets/ok_btn.png", [122, 0, 122, 0]),
    );
    slots.insert(
        "button.primary".to_owned(),
        slice3("assets/btn_primary_yellow.png", [117, 0, 132, 0]),
    );
    slots.insert(
        "toast".to_owned(),
        slice3("assets/toast_bg.png", [147, 0, 145, 0]),
    );
    slots.insert(
        "search.field".to_owned(),
        slice9("assets/search_field.png", [13, 13, 13, 13]),
    );
    slots.insert(
        "section.divider".to_owned(),
        slice3("assets/title_divider.png", [24, 0, 24, 0]),
    );
    slots
}

fn variant(school: ShittimSchool) -> ThemeVariant {
    let light = tokens_for(Flavor::Textured, Appearance::Light, school);
    let dark = tokens_for(Flavor::Textured, Appearance::Dark, school);
    ThemeVariant {
        id: school_slug(school).to_owned(),
        label: capstan_theme::VariantLabel {
            zh: Some(school.label_zh().to_owned()),
            en: Some(school.label_en().to_owned()),
            ja: Some(school.label_ja().to_owned()),
        },
        swatch_light: Some(light.signal),
        swatch_dark: Some(dark.signal),
        tokens: TokenOverrides::default(),
        light: TokenOverrides::from_tokens(&light),
        dark: TokenOverrides::from_tokens(&dark),
    }
}

pub(crate) fn school_slug(school: ShittimSchool) -> &'static str {
    match school {
        ShittimSchool::Schale => "schale",
        ShittimSchool::Abydos => "abydos",
        ShittimSchool::Gehenna => "gehenna",
        ShittimSchool::Millennium => "millennium",
        ShittimSchool::Trinity => "trinity",
        ShittimSchool::Hyakkiyako => "hyakkiyako",
        ShittimSchool::Shanhaijing => "shanhaijing",
        ShittimSchool::RedWinter => "red-winter",
        ShittimSchool::Valkyrie => "valkyrie",
        ShittimSchool::Srt => "srt",
        ShittimSchool::Arius => "arius",
    }
}

fn endfield_manifest() -> ThemeManifest {
    ThemeManifest {
        schema_version: capstan_theme::THEME_SCHEMA_VERSION,
        id: ThemeId::parse(ENDFIELD_ID).expect("包 ID"),
        name: "终末地 · Endfield".to_owned(),
        version: "1.0.0".parse().expect("版本"),
        min_capstan_version: Some("0.9.0".parse().expect("版本")),
        author: Some("Capstan Official".to_owned()),
        description: Some("切角、等高线与三色条的工业风格主题包。".to_owned()),
        appearance_labels: AppearanceLabels::default(),
        geometry: geometry(Flavor::Industrial),
        motion: motion(Flavor::Industrial),
        typography: typography(Flavor::Industrial),
        palettes: Palettes {
            light: TokenOverrides::from_tokens(&tokens_for(
                Flavor::Industrial,
                Appearance::Light,
                ShittimSchool::Schale,
            )),
            dark: TokenOverrides::from_tokens(&tokens_for(
                Flavor::Industrial,
                Appearance::Dark,
                ShittimSchool::Schale,
            )),
        },
        variants: Vec::new(),
        slots: endfield_slots(Appearance::Light),
        preview: None,
    }
}

fn shittim_manifest() -> ThemeManifest {
    ThemeManifest {
        schema_version: capstan_theme::THEME_SCHEMA_VERSION,
        id: ThemeId::parse(SHITTIM_ID).expect("包 ID"),
        name: "蔚蓝档案 · Shittim Chest".to_owned(),
        version: "1.0.0".parse().expect("版本"),
        min_capstan_version: Some("0.9.0".parse().expect("版本")),
        author: Some("Capstan Official".to_owned()),
        description: Some("11 所基沃托斯学院配色、3-slice 贴图与光环加载器。".to_owned()),
        appearance_labels: AppearanceLabels {
            light: Some("阿罗娜 · 浅".to_owned()),
            dark: Some("普拉娜 · 深".to_owned()),
        },
        geometry: geometry(Flavor::Textured),
        motion: motion(Flavor::Textured),
        typography: typography(Flavor::Textured),
        palettes: Palettes {
            light: TokenOverrides::from_tokens(&tokens_for(
                Flavor::Textured,
                Appearance::Light,
                ShittimSchool::Schale,
            )),
            dark: TokenOverrides::from_tokens(&tokens_for(
                Flavor::Textured,
                Appearance::Dark,
                ShittimSchool::Schale,
            )),
        },
        variants: ShittimSchool::ALL.iter().copied().map(variant).collect(),
        slots: shittim_slots(),
        preview: None,
    }
}

fn packages_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/themes")
}

fn write_package(manifest: &ThemeManifest, dir: &Path, _copy_assets: bool) {
    fs::create_dir_all(dir.join("assets")).expect("建包目录");
    let toml = toml::to_string_pretty(manifest).expect("序列化主题清单");
    fs::write(dir.join("theme.toml"), toml).expect("写清单");
    // 贴图以 packages/themes/shittim/assets 为唯一源；生成器不再持有内嵌副本。
}

#[test]
fn exported_packages_match_the_current_palettes() {
    let root = packages_root();
    let endfield = ThemePackage::load_dir(&root.join("endfield")).expect("加载终末地主题包");
    for mode in [Appearance::Light, Appearance::Dark] {
        let theme = endfield
            .theme(theme_appearance(mode), None)
            .expect("解析终末地");
        assert_eq!(
            theme.tokens,
            tokens_for(Flavor::Industrial, mode, ShittimSchool::Schale),
            "终末地 {mode:?} 的包数据与现版调色板不一致"
        );
    }

    let shittim = ThemePackage::load_dir(&root.join("shittim")).expect("加载蔚蓝档案主题包");
    assert_eq!(shittim.manifest.variants.len(), 11, "11 所学院都要有变体");
    for school in ShittimSchool::ALL {
        for mode in [Appearance::Light, Appearance::Dark] {
            let theme = shittim
                .theme(theme_appearance(mode), Some(school_slug(*school)))
                .expect("解析学院变体");
            assert_eq!(
                theme.tokens,
                tokens_for(Flavor::Textured, mode, *school),
                "{} {mode:?} 的包数据与现版调色板不一致",
                school.label_zh()
            );
        }
    }
}

fn theme_appearance(mode: Appearance) -> capstan_theme::Appearance {
    if mode.is_dark() {
        capstan_theme::Appearance::Dark
    } else {
        capstan_theme::Appearance::Light
    }
}

#[test]
#[ignore = "只在需要重新生成 packages/themes 时手动运行"]
fn export_official_theme_packages() {
    let root = packages_root();
    write_package(&endfield_manifest(), &root.join("endfield"), false);
    write_package(&shittim_manifest(), &root.join("shittim"), true);
}
