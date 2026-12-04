use super::*;

pub(super) fn render_meta_bar(
    an_a: &TrackAnalysis,
    an_b: &TrackAnalysis,
    plan: &MixPlan,
    drift_ms: Option<f32>,
    has_override: bool,
) -> AnyElement {
    let overlap_s = plan.overlap_duration().as_secs_f32();
    let bars = (overlap_s / an_a.bar_period()).round();
    let key_a = an_a
        .key
        .map_or_else(|| "未知调性".to_owned(), |k| k.camelot_code());
    let key_b = an_b
        .key
        .map_or_else(|| "未知调性".to_owned(), |k| k.camelot_code());

    let mut row = div()
        .w_full()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(theme::GAP_SM))
        .child(info_chip(
            &format!("{} · {}", plan.kind.label(), plan.style.label()),
            true,
        ))
        .child(info_chip(
            &format!("{:.1} → {:.1} BPM", an_a.bpm, an_b.bpm),
            false,
        ))
        .child(info_chip(&format!("{key_a} → {key_b}"), false))
        .child(info_chip(
            &format!("重叠 {overlap_s:.1}s（约 {bars:.0} 小节）"),
            false,
        ));

    if plan.tempo_mode != TempoMode::Off {
        let ratio = plan.effective_tempo_ratio();
        row = row.child(info_chip(
            &format!("{} ×{ratio:.3}", plan.tempo_mode.label()),
            false,
        ));
    }

    if let Some(ms) = drift_ms
        && ms > 40.0
    {
        row = row.child(
            div()
                .px(px(theme::GAP_SM))
                .py(px(2.))
                .bg(theme::danger())
                .text_color(theme::text_on_danger())
                .text_size(px(theme::FONT_CAPTION))
                .child(format!("节拍漂移 ±{ms:.0} ms（超出建议预算）")),
        );
    }

    if has_override {
        row = row.child(info_chip("已自定义", false));
    }

    row.into_any_element()
}

pub(super) fn info_chip(label: &str, accented: bool) -> AnyElement {
    div()
        .px(px(theme::GAP_SM))
        .py(px(2.))
        .bg(if accented {
            theme::accent()
        } else {
            theme::elevated()
        })
        .text_color(if accented {
            theme::text_on_accent()
        } else {
            theme::text()
        })
        .font(theme::field_font())
        .text_size(px(theme::FONT_CAPTION))
        .child(label.to_owned())
        .into_any_element()
}

pub(super) fn legend_dot(hex: u32, label: &'static str) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap(px(4.))
        .text_size(px(theme::FONT_MICRO))
        .text_color(theme::text_muted())
        .child(
            div()
                .size(px(7.))
                .rounded(px(theme::radius_sm()))
                .bg(rgb(hex)),
        )
        .child(label)
}

pub(super) fn tab_chip(id: impl Into<ElementId>, label: &str, active: bool) -> Stateful<Div> {
    div()
        .id(id)
        .px(px(theme::GAP_SM))
        .py(px(3.))
        .bg(if active {
            theme::control()
        } else {
            theme::elevated()
        })
        .text_color(if active {
            theme::text_on_control()
        } else {
            theme::text_muted()
        })
        .text_size(px(theme::FONT_CAPTION))
        .font_weight(theme::WEIGHT_BUTTON)
        .cursor_pointer()
        .child(label.to_owned())
}

pub(super) fn action_btn(id: &'static str, label: &str, primary: bool) -> Stateful<Div> {
    div()
        .id(id)
        .px(px(theme::GAP_MD))
        .py(px(6.))
        .bg(if primary {
            theme::control()
        } else {
            theme::elevated()
        })
        .text_color(if primary {
            theme::text_on_control()
        } else {
            theme::text()
        })
        .text_size(px(theme::FONT_CAPTION))
        .font_weight(theme::WEIGHT_BUTTON)
        .cursor_pointer()
        .hover(move |s| {
            if primary {
                s.bg(theme::accent()).text_color(theme::text_on_accent())
            } else {
                s.bg(theme::border())
            }
        })
        .child(label.to_owned())
}
