//! 悬停进度。鼠标进出一行或一个按钮时，逐帧返回 0→1 或 1→0。
//! 用窗口的 keyed state 存进度，切换目标时只通知两个目标所属的视图。

use std::time::Duration;

use crate::platform::*;
use crate::theme;

#[derive(Default)]
struct Active(Option<(EntityId, ElementId)>);

impl Global for Active {}

/// 让旧目标和新目标重新采样，各自完成退出和进入动画。
pub fn bind(
    id: impl Into<ElementId>,
    owner: EntityId,
) -> impl Fn(&bool, &mut Window, &mut App) + 'static {
    let id = id.into();
    move |hovered, _, cx| {
        let active = &mut cx.default_global::<Active>().0;
        let was_active = active
            .as_ref()
            .is_some_and(|(previous_owner, previous_id)| {
                *previous_owner == owner && previous_id == &id
            });
        if *hovered == was_active {
            return;
        }
        let previous = std::mem::replace(active, hovered.then(|| (owner, id.clone())));
        if let Some((previous_owner, _)) = previous
            && previous_owner != owner
        {
            cx.notify(previous_owner);
        }
        cx.notify(owner);
    }
}

fn is_active(id: &ElementId, window: &Window, cx: &App) -> bool {
    cx.try_global::<Active>()
        .and_then(|active| active.0.as_ref())
        .is_some_and(|(owner, active_id)| *owner == window.current_view() && active_id == id)
}

/// 按钮类悬停进度。
pub fn progress(id: impl Into<ElementId>, window: &mut Window, cx: &mut App) -> f32 {
    let id = id.into();
    if theme::hover_is_instant() {
        return if is_active(&id, window, cx) { 1.0 } else { 0.0 };
    }
    sample(id, theme::motion_hover_ms(), theme::ease_ui(), window, cx)
}

/// 列表行悬停进度。
pub fn row_progress(id: impl Into<ElementId>, window: &mut Window, cx: &mut App) -> f32 {
    let id = id.into();
    if theme::hover_is_instant() {
        return if is_active(&id, window, cx) { 1.0 } else { 0.0 };
    }
    sample(
        id,
        theme::motion_hover_row_ms(),
        theme::ease_ui_snap(),
        window,
        cx,
    )
}

/// 按主题的悬停档位生成填充层，`wipe_horizontal` 从左向右擦入，其余做淡入。
/// `radius` 为 0 时保持直角，供方形行使用。
pub fn fill(progress: f32, color: Rgba, radius: f32) -> AnyElement {
    let radius = if radius.is_finite() {
        radius.max(0.0)
    } else {
        0.0
    };
    if theme::wipes_on_hover() {
        div()
            .absolute()
            .left_0()
            .top_0()
            .bottom_0()
            .w(relative(progress))
            .when(radius > 0.0, |el| el.rounded(px(radius)))
            .bg(color)
            .into_any_element()
    } else {
        div()
            .absolute()
            .inset_0()
            .when(radius > 0.0, |el| el.rounded(px(radius)))
            .bg(color)
            .opacity(progress)
            .into_any_element()
    }
}

fn sample(
    id: ElementId,
    duration_ms: u64,
    easing: impl Fn(f32) -> f32 + 'static,
    window: &mut Window,
    cx: &mut App,
) -> f32 {
    let target = if is_active(&id, window, cx) { 1.0 } else { 0.0 };
    motion::transition(
        (id, SharedString::from("hover")),
        target,
        motion::Transition::new(Duration::from_millis(duration_ms)).ease(easing),
        window,
        cx,
    )
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use crate::platform::{
        App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render,
        StyleRefinement, Styled as _, TestAppContext, Window, div, px, test as ui_test,
    };

    struct Probe(Rc<Cell<usize>>);

    impl Render for Probe {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.0.set(self.0.get() + 1);
            div().size_full()
        }
    }

    struct Host([Entity<Probe>; 3]);

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().flex().children(self.0.iter().map(|view| {
                view.clone()
                    .cached(StyleRefinement::default().size(px(40.0)))
            }))
        }
    }

    #[ui_test]
    fn switching_hover_keeps_unrelated_view_cached(cx: &mut TestAppContext) {
        let counts = [(); 3].map(|()| Rc::new(Cell::new(0)));
        let (host, visual) = cx.add_window_view(|_, cx| {
            Host(
                counts
                    .each_ref()
                    .map(|count| cx.new(|_| Probe(Rc::clone(count)))),
            )
        });
        let draw = |window: &mut Window, cx: &mut App| window.draw(cx).clear(cx);
        visual.update(draw);
        let baseline = counts.each_ref().map(|count| count.get());
        assert!(baseline.iter().all(|&count| count > 0));

        visual.update(|window, cx| {
            let first = host.read(cx).0[0].entity_id();
            super::bind("first", first)(&true, window, cx);
        });
        visual.update(draw);
        let entered = counts.each_ref().map(|count| count.get());
        assert!(entered[0] > baseline[0]);
        assert_eq!(entered[1..], baseline[1..]);

        visual.update(|window, cx| {
            let second = host.read(cx).0[1].entity_id();
            super::bind("second", second)(&true, window, cx);
        });
        visual.update(draw);
        assert!(counts[0].get() > entered[0]);
        assert!(counts[1].get() > entered[1]);
        assert_eq!(counts[2].get(), baseline[2]);
    }
}
