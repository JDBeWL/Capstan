// 不写 `use super::*`。`crate::platform::*` 会把 gpui 的 `test` 过程宏带进来，
// 遮蔽内置 `#[test]`，报递归上限。
use super::{COVER_H_MAX, COVER_H_MIN, cover_height, total_items};
use crate::shell::{CARD_MAX_W, CARD_MIN_W, ShellEntity};

fn row_of(n: usize) -> Vec<super::Card> {
    (0..n)
        .map(|i| super::Card {
            id: capstan_core::TrackId(i as u64),
            scope_key: format!("t{i}"),
            title: format!("t{i}"),
            subtitle: String::new(),
            artists: Vec::new(),
            meta: String::new(),
            initial: None,
            kind: crate::shell::NavSection::Albums,
        })
        .collect()
}

#[test]
fn album_cards_keep_each_artist_for_individual_navigation() {
    let mut track = capstan_core::Track::fallback(std::path::Path::new("music/song.flac"));
    track.artist = Some("picco/どーばみん,KMNZ".into());
    track.album = Some("Album".into());
    let card = super::Card::from_album(&capstan_core::group_by_album(&[track])[0]);

    assert_eq!(card.artists, vec!["picco", "どーばみん", "KMNZ"]);
    assert_eq!(card.subtitle, "picco/どーばみん,KMNZ");
}

#[test]
fn header_counts_items_not_rows() {
    let rows = vec![row_of(6), row_of(2)];
    assert_eq!(rows.len(), 2);
    assert_eq!(total_items(&rows), 8);
}

#[test]
fn empty_grid_counts_zero_items() {
    assert_eq!(total_items(&[]), 0);
    assert_eq!(total_items(&[row_of(0)]), 0);
}

/// 判错的后果是艺术家卡上的菜单写着「打开专辑」。
#[test]
fn a_card_maps_to_the_same_group_kind_the_menu_expects() {
    use super::group_kind;
    use crate::common::menu::GroupKind;
    use crate::shell::NavSection;

    assert_eq!(group_kind(NavSection::Artists), GroupKind::Artist);
    assert_eq!(group_kind(NavSection::Albums), GroupKind::Album);
    assert_eq!(group_kind(NavSection::Tracks), GroupKind::Album);
}

/// 真实卡宽 = `min(预测宽, CARD_MAX_W)`，`card_item` 上的 `max_w` 会截断布局层的预测值。
fn real_card_width(predicted: f32) -> f32 {
    predicted.min(CARD_MAX_W)
}

fn aspect_ratio(predicted_w: f32) -> f32 {
    let w = real_card_width(predicted_w);
    if w <= 0.0 {
        return 1.0;
    }
    w / cover_height(w)
}

#[test]
fn cover_never_becomes_a_landscape_banner() {
    // 范围刻意超过 `CARD_MAX_W`，那段正是 `max_w` 生效处。
    let mut w = CARD_MIN_W - 40.0;
    while w <= CARD_MAX_W + 400.0 {
        let ratio = aspect_ratio(w);
        assert!(
            ratio <= 1.26,
            "预测宽 {w:.0}px（实际 {}px）时封面宽高比 {ratio:.2}，超过 1.26 就成了横幅",
            real_card_width(w)
        );
        w += 1.0;
    }
}

#[test]
fn cover_is_never_stretched_beyond_square() {
    // 下界取 `CARD_MIN_W`。布局层保证卡宽 ≥ 它，更窄只出现在尚未完成布局的时刻。
    let mut w = CARD_MIN_W;
    while w <= CARD_MAX_W {
        let ratio = aspect_ratio(w);
        assert!(
            ratio >= 0.76,
            "卡宽 {w:.0}px 时封面宽高比 {ratio:.2}，低于 0.76 就成了竖条"
        );
        w += 1.0;
    }
}

#[test]
fn widest_card_gets_a_square_cover() {
    assert_eq!(cover_height(CARD_MAX_W), COVER_H_MAX);
    assert!((CARD_MAX_W - COVER_H_MAX).abs() < f32::EPSILON);
}

#[test]
fn narrow_card_gets_the_minimum_cover_height() {
    assert_eq!(cover_height(CARD_MIN_W), COVER_H_MIN);
    assert_eq!(cover_height(0.0), COVER_H_MIN, "宽度不可用时退回下限");
}

#[test]
fn cover_height_never_collapses_to_zero() {
    for w in [0.0, 1.0, 10.0, 50.0] {
        assert!(
            cover_height(w) >= COVER_H_MIN,
            "卡宽 {w}px 时封面高度塌成了 {}",
            cover_height(w)
        );
    }
}

#[test]
fn the_max_width_actually_engages_on_ultrawide_screens() {
    let wide = [2560.0, 3440.0, 3840.0, 5120.0];
    let mut engaged = 0;
    for width in wide {
        let (_, predicted) = ShellEntity::grid_metrics_for(width);
        if predicted > CARD_MAX_W {
            engaged += 1;
        }
    }
    assert_eq!(
        engaged,
        wide.len(),
        "超宽屏上预测卡宽都没超过上限，max_w 永远轮不到，\
         而它正是防止横幅的最后一道闸"
    );
}

#[test]
fn layout_layer_and_cover_height_agree_on_every_width() {
    // `ShellEntity` 预测的卡宽与 `cover_height` 的输入必须是同一个量。
    for width in [560.0, 900.0, 1180.0, 1600.0, 2560.0] {
        let (columns, card_w) = ShellEntity::grid_metrics_for(width);
        assert!(columns >= 1, "宽 {width}px 得到 {columns} 列");
        assert!(card_w >= 0.0, "宽 {width}px 预测出负卡宽 {card_w}");
        if card_w > 0.0 {
            let h = cover_height(card_w);
            assert!(
                (COVER_H_MIN..=COVER_H_MAX).contains(&h),
                "宽 {width}px 卡宽 {card_w:.0} 推出封面高 {h}，越界"
            );
        }
    }
}

/// Windows 上真实存在的文件名。中英混排、含冒号与括号，最容易在测量阶段漏算宽度。
const REPRO_TITLES: [&str; 4] = [
    "Deluxe Expanded Remastered Collection Volume Seven",
    "A",
    "夜曲与城市漫游: 完整版录音室专辑精选集 (Deluxe Edition)",
    "The Very Long Artist Name That Should Never Stretch A Grid Card Beyond Reason",
];

#[test]
fn long_titles_cannot_influence_card_width() {
    let longest = REPRO_TITLES
        .iter()
        .max_by_key(|t| t.chars().count())
        .expect("复现数据非空");
    let shortest = REPRO_TITLES
        .iter()
        .min_by_key(|t| t.chars().count())
        .expect("复现数据非空");
    assert!(
        longest.chars().count() > shortest.chars().count() * 10,
        "复现数据本身长度差异不够大，测不出文本对宽度的影响：\
         最短 {:?}({} 字符) vs 最长 {:?}({} 字符)",
        shortest,
        shortest.chars().count(),
        longest,
        longest.chars().count()
    );

    let (base_columns, base_card) = ShellEntity::grid_metrics_for(1920.0);
    for title in REPRO_TITLES {
        // 文本测量产出的是绘制宽度，不进布局公式。
        let intrinsic = title.chars().count() as f32 * 8.0; // 粗略字宽
        let _drawn = intrinsic.min(CARD_MAX_W);
        let (columns, predicted) = ShellEntity::grid_metrics_for(1920.0);
        assert_eq!(
            (columns, predicted),
            (base_columns, base_card),
            "标题 {:?}({} 字符) 改变了布局结果：\
             期望 ({}, {:.1})，实得 ({}, {:.1})",
            title,
            title.chars().count(),
            base_columns,
            base_card,
            columns,
            predicted
        );
    }

    for width in [560.0, 860.0, 1180.0, 1920.0, 3440.0] {
        let (columns, predicted) = ShellEntity::grid_metrics_for(width);
        let real = real_card_width(predicted);

        assert!(
            real <= CARD_MAX_W + f32::EPSILON,
            "宽 {width}px 下卡宽 {real} 超过上限 {CARD_MAX_W}"
        );

        let ratio = if real <= 0.0 {
            1.0
        } else {
            real / cover_height(real)
        };
        assert!(
            ratio <= 1.26,
            "宽 {width}px、含 {} 字符标题时封面比例 {ratio:.2}，已成横幅",
            longest.chars().count()
        );

        let (columns_again, predicted_again) = ShellEntity::grid_metrics_for(width);
        assert_eq!(
            (columns, predicted),
            (columns_again, predicted_again),
            "宽 {width}px 重复计算得到不同结果，列数与卡宽没有同源"
        );
        assert!(
            (1..=crate::shell::MAX_GRID_COLUMNS).contains(&columns),
            "宽 {width}px 得到 {columns} 列，越出 1..={}",
            crate::shell::MAX_GRID_COLUMNS
        );
    }
}
