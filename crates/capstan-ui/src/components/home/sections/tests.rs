// 不写 `use super::*`，`platform::*` 里的 gpui `test` 过程宏会遮蔽内置 `#[test]`。
use super::RowEdges;

/// 首帧放行。布局还没跑过时读到的 `bounds` / `max_offset` 都是 0，据此断言「到底」会让两枚箭头同时隐藏。
#[test]
fn the_first_frame_claims_nothing() {
    let unmeasured = RowEdges::of(0.0, 0.0, 0.0);
    assert!(unmeasured.can_go(false), "未测量时左箭头要可用");
    assert!(unmeasured.can_go(true), "未测量时右箭头要可用");
}

#[test]
fn a_row_that_fits_disables_both_arrows() {
    let edges = RowEdges::of(600.0, 0.0, 0.0);
    assert!(!edges.can_go(false) && !edges.can_go(true));
}

#[test]
fn each_arrow_dies_only_at_its_own_end() {
    let at_left = RowEdges::of(600.0, 0.0, 900.0);
    assert!(!at_left.can_go(false), "在最左边，左箭头该灰");
    assert!(at_left.can_go(true), "在最左边，右箭头该亮");

    let at_right = RowEdges::of(600.0, -900.0, 900.0);
    assert!(at_right.can_go(false), "在最右边，左箭头该亮");
    assert!(!at_right.can_go(true), "在最右边，右箭头该灰");
}

#[test]
fn the_end_tolerance_is_half_a_pixel() {
    assert!(!RowEdges::of(600.0, -899.7, 900.0).can_go(true));
    assert!(RowEdges::of(600.0, -880.0, 900.0).can_go(true));
    assert!(!RowEdges::of(600.0, -0.3, 900.0).can_go(false));
    assert!(RowEdges::of(600.0, -8.0, 900.0).can_go(false));
}
