use super::{
    Removal, TWO_LINE_MIN, anim, column_fit, row_motion, shared_album_width, stagger_enter,
};
use crate::settings::TrackColumns;
use crate::shell::Density;

#[test]
fn album_thumbnails_require_a_distinct_or_unknown_source() {
    use super::{Track, same_artwork};
    let mut a = Track::fallback(std::path::Path::new("01.flac"));
    let mut b = Track::fallback(std::path::Path::new("02.flac"));
    a.external_cover = Some("cover.png".into());
    b.external_cover = a.external_cover.clone();
    assert!(same_artwork(&a, &b));
    b.has_cover = true;
    assert!(!same_artwork(&a, &b));
    b.has_cover = false;
    b.external_cover = Some("other.png".into());
    assert!(!same_artwork(&a, &b));

    let first = Track::remote("a", "first", false).with_cover_url("album");
    let second = Track::remote("b", "second", false).with_cover_url("album");
    assert!(same_artwork(&first, &second));
    assert!(!same_artwork(&first, &second.with_cover_url("other")));
}

fn columns(index: f32, gap: f32, album: f32) -> TrackColumns {
    TrackColumns { index, gap, album }
}

#[test]
fn the_title_fills_the_window_by_default() {
    // 内容 720、固定 36+88+60=184 → 剩余 536，专辑 220 → 标题 316。
    let fit = column_fit(columns(36.0, 0.0, 220.0), 720.0, true);
    assert_eq!(fit.title, 316.0);
    assert_eq!(fit.album, Some(220.0));
    assert_eq!(fit.gap, 0.0);
}

#[test]
fn a_wider_window_widens_the_title_not_the_gap() {
    let narrow = column_fit(columns(36.0, 0.0, 220.0), 720.0, true);
    let wide = column_fit(columns(36.0, 0.0, 220.0), 900.0, true);
    assert_eq!(wide.gap, 0.0, "窗口多出来的宽度不该落到空白里");
    assert_eq!(wide.title - narrow.title, 180.0, "宽出来多少，标题就宽多少");
}

#[test]
fn the_gap_from_compressing_a_column_holds_the_title_still() {
    // 专辑缩到 100，空出 120，标题仍拿剩余宽度 316。
    let fit = column_fit(columns(36.0, 120.0, 100.0), 720.0, true);
    assert_eq!(fit.title, 316.0);
    assert_eq!(fit.album, Some(100.0));
    assert_eq!(fit.gap, 120.0);
}

#[test]
fn a_narrow_window_eats_the_gap_before_the_album() {
    // 标题不够地板。先扣 120 的空白，还差 84 → 专辑让到 396。
    let fit = column_fit(columns(36.0, 120.0, 480.0), 720.0, true);
    assert_eq!(fit.gap, 0.0, "先扣空白");
    assert_eq!(fit.album, Some(396.0), "再压专辑给标题留地板");
    assert_eq!(fit.title, 140.0);
}

#[test]
fn too_narrow_drops_the_album_column() {
    let fit = column_fit(columns(36.0, 0.0, 220.0), 300.0, true);
    assert_eq!(fit.album, None, "标题地板与专辑下限都放不下时收起整列");
    assert_eq!(fit.title, 116.0, "专辑收起后标题拿回全部剩余宽度");

    let fit = column_fit(columns(36.0, 0.0, 220.0), 200.0, true);
    assert_eq!(fit.album, None);
    assert_eq!(fit.title, 16.0, "连标题地板都放不下时只守剩余宽度");
}

#[test]
fn an_album_detail_gives_the_whole_remainder_to_the_title() {
    let fit = column_fit(columns(36.0, 0.0, 220.0), 900.0, false);
    assert_eq!(fit.album, None);
    assert_eq!(fit.title, 900.0 - 36.0 - 88.0 - 60.0);
}

#[test]
fn window_resize_shares_the_delta_between_title_and_album() {
    let mut ratio = None;
    // 可用区 1000、专辑 250 → 占比 0.25。
    assert_eq!(shared_album_width(1000.0, 250.0, &mut ratio), 250.0);
    // 窗口拉宽，专辑跟着标题一起变宽。
    assert_eq!(shared_album_width(1200.0, 250.0, &mut ratio), 300.0);
    // 再缩窄，两列一起变窄。
    assert_eq!(shared_album_width(800.0, 300.0, &mut ratio), 200.0);
}

#[test]
fn dragging_a_divider_resamples_the_ratio() {
    // 拖动分隔线后调用方会把占比置空，下一次布局按新宽度重新取样。
    let mut ratio = None;
    assert_eq!(shared_album_width(800.0, 300.0, &mut ratio), 300.0);
    assert_eq!(shared_album_width(1200.0, 300.0, &mut ratio), 450.0);
}

#[test]
fn the_two_line_threshold_separates_the_two_densities() {
    assert!(
        Density::Comfortable.row_height() >= TWO_LINE_MIN,
        "舒适档（{}px）应当画两行（阈值 {TWO_LINE_MIN}px）",
        Density::Comfortable.row_height()
    );
    assert!(
        Density::Compact.row_height() < TWO_LINE_MIN,
        "紧凑档（{}px）应当只有一行",
        Density::Compact.row_height()
    );
}

#[test]
fn stagger_covers_only_the_first_screen_rows() {
    assert_eq!(stagger_enter(7, 0), Some((7, 0)));
    assert_eq!(stagger_enter(7, 3), Some((7, 3 * anim::STAGGER_ROW_MS)));
    assert_eq!(
        stagger_enter(7, 6),
        Some((7, 6 * anim::STAGGER_ROW_MS)),
        "第 6 行开始延迟封顶"
    );
    assert_eq!(
        stagger_enter(7, anim::STAGGER_ROWS - 1),
        Some((7, 6 * anim::STAGGER_ROW_MS))
    );
    assert_eq!(stagger_enter(7, anim::STAGGER_ROWS), None);
}

#[test]
fn removal_fades_the_row_and_pulls_the_rows_below_up() {
    let removal = Removal {
        visible_index: 3,
        generation: 1,
    };
    let target = row_motion(3, Some(removal), 0.5, 52.0);
    assert_eq!(target.remove, 0.5);
    assert_eq!(target.shift, 0.0);

    let below = row_motion(4, Some(removal), 0.5, 52.0);
    assert_eq!(below.remove, 0.0);
    assert_eq!(below.shift, -26.0);

    let above = row_motion(2, Some(removal), 0.5, 52.0);
    assert_eq!(above.remove, 0.0);
    assert_eq!(above.shift, 0.0);
}
