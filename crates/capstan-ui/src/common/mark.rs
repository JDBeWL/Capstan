//! 选中标记。
//!
//! 整套界面用「左侧一根细竖条」表示已选中或当前项——歌词的当前行、侧栏里选中的
//! 歌单都是这个语言。勾号在细字重的小字号界面上更像数学符号，所以菜单项、来源
//! 标签、学院胶囊一律改用竖条。

use crate::platform::*;
use crate::theme;

/// 竖条宽度，与歌词当前行那根保持一致。
const BAR_W: f32 = 2.0;

/// 贴在容器左内缘的选中竖条。绝对定位，不参与布局，选中前后标签不会跳位。
pub fn edge(inset_x: f32, inset_y: f32) -> impl IntoElement {
    div()
        .absolute()
        .left(px(inset_x))
        .top(px(inset_y))
        .bottom(px(inset_y))
        .w(px(BAR_W))
        .rounded(px(theme::radius_pill()))
        .bg(theme::accent())
}

/// 菜单项里的竖条。菜单项内容区自带 8px 内边距，竖条挂在内容左缘外侧那一圈里，
/// 因此带标记和不带标记的标签左缘仍然是一条直线。
pub fn menu() -> impl IntoElement {
    div()
        .absolute()
        // 悬停底的左缘就在内容的 8px 内边距上，再往里收 1px 让竖条浮在底色之内。
        .left(px(-7.))
        .top(px(1.))
        .bottom(px(1.))
        .w(px(BAR_W))
        .rounded(px(theme::radius_pill()))
        .bg(theme::accent())
}
