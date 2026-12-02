// 不写 `use super::*`，`platform::*` 里的 gpui `test` 过程宏会遮蔽内置 `#[test]`。
use super::{browse_columns, group_columns, results_side_by_side};
use crate::entities::searching;

#[test]
fn a_typed_query_puts_the_page_in_result_mode() {
    assert!(searching("城市"));
}

#[test]
fn an_untouched_box_is_not_searching() {
    assert!(!searching(""));
    assert!(!searching("   "));
}

#[test]
fn browse_list_drops_to_one_column_when_narrow() {
    assert_eq!(browse_columns(0.0), 1, "窄屏一栏，专辑名才有整行宽度");
    assert_eq!(browse_columns(440.0), 1, "560px 窗口下的搜索页主区");
    assert_eq!(browse_columns(560.0), 2);
    assert_eq!(browse_columns(4000.0), 2, "再宽也不再增加栏数");
}

#[test]
fn result_groups_go_single_column_when_three_would_be_cramped() {
    assert_eq!(
        group_columns(440.0, 3),
        1,
        "窄屏三栏每栏只剩约 130px，读不了"
    );
    assert_eq!(group_columns(520.0, 3), 3);
    assert_eq!(group_columns(520.0, 2), 2, "只命中两组就排两组，不硬凑三栏");
}

#[test]
fn side_by_side_only_when_every_remaining_group_fits() {
    assert!(!results_side_by_side(440.0, 3));
    assert!(!results_side_by_side(440.0, 1), "320 + 间距 + 150 仍放不下");
    assert!(results_side_by_side(500.0, 1));
    assert!(results_side_by_side(850.0, 3));
    assert!(
        !results_side_by_side(850.0, 0),
        "没有分组可并排时不能让最佳结果被挤成半宽"
    );
}
