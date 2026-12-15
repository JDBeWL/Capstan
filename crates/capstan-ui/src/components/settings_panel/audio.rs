use capstan_audio::capabilities::Capabilities;

use super::appearance::*;
use super::*;

const DOP_CARRIER_RATES: [u32; 4] = [176_400, 352_800, 705_600, 1_411_200];
const DOP_UNAVAILABLE_TIP: &str =
    "DoP 不可用：缺少 176.4 / 352.8 / 705.6 / 1411.2 kHz 的 24 或 32 位整数载波。";

pub(super) struct AudioStatusState<'a> {
    pub capabilities: Option<&'a Capabilities>,
    pub probing: bool,
    pub exclusive_output: bool,
    pub output_detail: &'a str,
    pub can_toggle_dop: bool,
    pub dop_enabled: bool,
}

fn format_khz(rate: u32) -> String {
    (f64::from(rate) / 1000.0).to_string()
}

pub(super) fn format_bit_depths(depths: &[&str]) -> String {
    let mut ints = Vec::new();
    let mut has_float = false;
    for &depth in depths {
        if depth == "Float32" {
            has_float = true;
        } else {
            ints.push(depth);
        }
    }
    match (ints.is_empty(), has_float) {
        (false, false) => format!("{} bit", ints.join("、")),
        (false, true) => format!("{} bit、Float32", ints.join("、")),
        (true, true) => "Float32".to_owned(),
        (true, false) => String::new(),
    }
}

pub(super) fn format_exclusive_groups(formats: &[(u32, Vec<&'static str>)]) -> Vec<String> {
    let mut groups: Vec<(&[&str], Vec<String>)> = Vec::new();
    for (rate, depths) in formats {
        let khz = format_khz(*rate);
        if let Some((_, rates)) = groups
            .iter_mut()
            .find(|(bits, _)| *bits == depths.as_slice())
        {
            rates.push(khz);
        } else {
            groups.push((depths, vec![khz]));
        }
    }
    let single = groups.len() == 1;
    groups
        .into_iter()
        .map(|(bits, rates)| {
            let rates = rates.join(" / ");
            let bits = format_bit_depths(bits);
            if single {
                format!("{rates} kHz · {bits}")
            } else {
                format!("{rates} kHz（{bits}）")
            }
        })
        .collect()
}

pub(super) fn dop_carriers(caps: &Capabilities) -> Vec<String> {
    DOP_CARRIER_RATES
        .into_iter()
        .filter(|&hz| caps.carrier(hz))
        .map(|hz| format!("DSD{}（{} kHz）", hz / 44_100 * 16, format_khz(hz)))
        .collect()
}

/// 当前指定且独占设备支持 `DoP` 载波时展示的 DSD 输出开关，安全提示收在同一行内。
pub(super) fn dop_choice_row(
    window: &mut Window,
    cx: &mut Context<SettingsPanel>,
    enabled: bool,
    on_pick: &Picker,
) -> Div {
    row()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(px(theme::GAP_SM))
                        .child(icon(Glyph::Devices, 15., theme::text_muted()))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(theme::FONT_BODY))
                                .text_color(theme::text())
                                .child("当前设备的 DSD 输出"),
                        ),
                )
                .child(
                    div()
                        .pl(px(15. + theme::GAP_SM))
                        .text_size(px(theme::FONT_CAPTION))
                        .text_color(theme::text_muted())
                        .child("驱动接受载波不代表 DAC 支持 DoP。请确认设备规格并调低硬件音量，直通时仅保留静音。"),
                ),
        )
        .child(
            div().flex_none().flex().child(segmented(
                window,
                cx,
                "当前设备的 DSD 输出",
                &[("PCM", !enabled), ("DoP", enabled)],
                on_pick,
            )),
        )
}

fn audio_card_shell() -> Div {
    div()
        .w_full()
        .rounded(px(theme::radius_md()))
        .bg(theme::sunken())
        .border_1()
        .border_color(theme::border())
        .px(px(theme::GAP_LG))
        .py(px(theme::GAP_MD))
        .flex()
        .flex_col()
        .gap(px(theme::GAP_SM))
}

fn audio_badge(
    id: &'static str,
    label: &'static str,
    active: bool,
    tooltip: Option<&'static str>,
) -> Stateful<Div> {
    let (bg, fg, border) = if active {
        (
            theme::tag_bg(),
            theme::tag_fg(),
            theme::is_industrial().then(theme::border_strong),
        )
    } else {
        (theme::raised(), theme::text_muted(), Some(theme::border()))
    };
    div()
        .id(id)
        .flex_none()
        .px(px(7.))
        .py(px(1.))
        .rounded(px(theme::radius_sm()))
        .bg(bg)
        .when_some(border, |el, color| el.border_1().border_color(color))
        .text_size(px(theme::FONT_MICRO))
        .font_weight(theme::WEIGHT_BUTTON)
        .text_color(fg)
        .when_some(tooltip, |el, tip| {
            el.tooltip(crate::common::tooltip::builder(tip))
        })
        .child(label)
}

fn exclusive_readout(exclusive_output: bool, output_detail: &str) -> Option<Div> {
    if !exclusive_output {
        return None;
    }
    if output_detail.is_empty() {
        return Some(
            div()
                .flex_none()
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_muted())
                .child("正在协商独占格式…"),
        );
    }
    Some(
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(theme::GAP_XS + 2.))
            .child(
                div()
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_faint())
                    .child("当前独占"),
            )
            .child(
                div()
                    .font(theme::field_font())
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text())
                    .child(output_detail.to_owned()),
            ),
    )
}

fn spec_row(label: &str, value: impl IntoElement) -> Div {
    div()
        .w_full()
        .flex()
        .items_start()
        .gap(px(theme::GAP_SM))
        .child(
            div()
                .flex_none()
                .w(px(68.))
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_faint())
                .child(label.to_owned()),
        )
        .child(div().flex_1().min_w_0().child(value))
}

/// 将设备独占能力、`DoP` 状态与当前协商格式收进一张紧凑状态卡，替代多条分隔线散落排布。
pub(super) fn audio_status_card(state: &AudioStatusState<'_>, carriers: &[String]) -> Option<Div> {
    let readout = exclusive_readout(state.exclusive_output, state.output_detail);
    if !cfg!(windows) {
        let readout = readout?;
        return Some(
            audio_card_shell().child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(theme::GAP_SM))
                    .child(icon(Glyph::VolumeHigh, 14., theme::text_muted()))
                    .child(readout),
            ),
        );
    }

    let Some(caps) = state.capabilities else {
        let status = if state.probing {
            "正在检测双声道独占格式…"
        } else {
            "未取得设备格式，请检查设备连接后重新进入设置。"
        };
        return Some(
            audio_card_shell().child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(theme::GAP_SM))
                    .child(
                        div()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(theme::GAP_SM))
                            .child(icon(Glyph::Devices, 14., theme::text_muted()))
                            .child(
                                div()
                                    .min_w_0()
                                    .text_size(px(theme::FONT_CAPTION))
                                    .text_color(theme::text_muted())
                                    .child(status),
                            ),
                    )
                    .children(readout),
            ),
        );
    };

    let dsd_badge = if carriers.is_empty() {
        audio_badge(
            "audio-dsd-status",
            "DSD · 仅 PCM",
            false,
            Some(DOP_UNAVAILABLE_TIP),
        )
    } else if !state.can_toggle_dop {
        audio_badge(
            "audio-dsd-status",
            "支持 DoP",
            true,
            Some("开启独占模式并在播放栏指定输出设备后可切换 DoP"),
        )
    } else if state.dop_enabled {
        audio_badge("audio-dsd-status", "DSD · DoP", true, None)
    } else {
        audio_badge("audio-dsd-status", "DSD · PCM", false, None)
    };

    let header_row = div()
        .w_full()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(theme::GAP_SM))
        .child(
            div()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(theme::GAP_SM))
                .child(icon(Glyph::Devices, 14., theme::text_muted()))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(theme::FONT_CAPTION))
                        .font_weight(theme::WEIGHT_SUBTITLE)
                        .text_color(theme::text())
                        .child(caps.name.clone()),
                )
                .child(dsd_badge),
        )
        .children(readout);

    let groups = format_exclusive_groups(&caps.formats);
    let mut specs = div().w_full().flex().flex_col().gap(px(theme::GAP_XS));
    if !groups.is_empty() {
        let mut formats_line = div()
            .w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(theme::GAP_SM));
        for (index, group) in groups.into_iter().enumerate() {
            if index > 0 {
                formats_line = formats_line.child(
                    div()
                        .flex_none()
                        .font(theme::field_font())
                        .text_size(px(theme::FONT_CAPTION))
                        .text_color(theme::border())
                        .child("│"),
                );
            }
            formats_line = formats_line.child(
                div()
                    .font(theme::field_font())
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_muted())
                    .child(group),
            );
        }
        specs = specs.child(spec_row("双声道独占", formats_line));
    }

    if !carriers.is_empty() {
        let mut dop_line = div()
            .w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(theme::GAP_SM))
            .child(
                div()
                    .font(theme::field_font())
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_muted())
                    .child(carriers.join("、")),
            );
        if !state.can_toggle_dop {
            dop_line = dop_line.child(
                div()
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_faint())
                    .child("· 开启独占并在播放栏指定输出设备后可切换"),
            );
        }
        specs = specs.child(spec_row("DoP 载波", dop_line));
    }

    Some(audio_card_shell().child(header_row).child(specs))
}

/// 一行「名字 + 长值」（数据目录那种路径）。与 [`info_row`] 相反。值必须能截断，
/// 否则一条 `/Users/…/Library/Application Support/…` 会把整张卡撑宽。
pub(super) fn path_row(label: &str, value: String) -> impl IntoElement {
    div()
        .flex()
        .items_start()
        .justify_between()
        .gap(px(theme::GAP_MD))
        .text_size(px(theme::FONT_CAPTION))
        .child(
            div()
                .flex_none()
                .text_color(theme::text_muted())
                .child(label.to_owned()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(theme::text())
                .text_right()
                .child(value),
        )
}

pub(super) fn stat_cell(label: &str, value: String) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(2.))
        .child(
            div()
                .text_size(px(theme::FONT_SUBTITLE))
                .font_weight(theme::WEIGHT_TITLE)
                .text_color(theme::text())
                .child(value),
        )
        .child(
            // 数字下面那行说明也用 `FONT_CAPTION` + `text_muted`，10px 的淡灰在纸色底上
            // 几乎不可见，无法辨认统计内容。
            div()
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_muted())
                .truncate()
                .child(label.to_owned()),
        )
}

pub(super) fn shortcuts_section(
    two_columns: bool,
    open: bool,
    cx: &mut Context<SettingsPanel>,
) -> Div {
    let chevron = if open {
        Glyph::ChevronDown
    } else {
        Glyph::ChevronRight
    };
    let total: usize = crate::shortcuts::GROUPS
        .iter()
        .map(|(_, entries)| entries.len())
        .sum();

    let head = div()
        .id("shortcuts-toggle")
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(theme::GAP_MD))
        .pb(px(theme::GAP_MD))
        .cursor_pointer()
        .tab_index(TAB_STOP)
        .focus_visible(theme::focus_ring)
        .role(Role::Button)
        .aria_selected(open)
        .on_click(cx.listener(|this, _, _, cx| {
            this.shortcuts_open = !this.shortcuts_open;
            cx.notify();
        }))
        .tooltip(crate::common::tooltip::builder(if open {
            "收起快捷键"
        } else {
            "展开快捷键"
        }))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(crate::common::section::eyebrow("Shortcuts"))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(theme::GAP_SM))
                        .child(icon(chevron, 14., theme::text_muted()))
                        .child(
                            div()
                                .text_size(px(theme::FONT_SUBTITLE))
                                .font_weight(theme::WEIGHT_SUBTITLE)
                                .text_color(theme::text())
                                .child("快捷键"),
                        ),
                ),
        )
        .child(crate::common::section::field(format!("{total} 条")));

    let mut block = div().w_full().flex().flex_col().child(head);

    if !open {
        return block;
    }

    let mut groups = div().w_full().flex().gap(px(theme::GAP_LG));
    if !two_columns {
        groups = groups.flex_col();
    }

    for (group, entries) in crate::shortcuts::GROUPS {
        let mut col = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(theme::GAP_XS));
        col = col.child(sub_title(group));
        for entry in *entries {
            col = col.child(info_row(entry.label, pretty_keys(entry.keys)));
        }
        groups = groups.child(col);
    }

    block = block.child(groups);
    block
}

const CACHE_SLIDER_HIT_H: f32 = 22.0;
const CACHE_SLIDER_TRACK_H: f32 = 4.0;
const CACHE_SLIDER_TRACK_H_ACTIVE: f32 = 6.0;
const CACHE_SLIDER_THUMB_R: f32 = 6.0;

pub(super) fn budget_from_track(x: f32, origin: f32, width: f32) -> CacheBudget {
    let usable = width - 2.0 * CACHE_SLIDER_THUMB_R;
    if usable <= 0.0 {
        return CacheBudget::from_gb(CacheBudget::MIN_GB);
    }
    let ratio = ((x - origin - CACHE_SLIDER_THUMB_R) / usable).clamp(0.0, 1.0);
    let span = (CacheBudget::MAX_GB - CacheBudget::MIN_GB) as f32;
    let gb = CacheBudget::MIN_GB + (ratio * span).round() as u32;
    CacheBudget::from_gb(gb)
}

pub(super) fn budget_ratio(budget: CacheBudget) -> f32 {
    let span = (CacheBudget::MAX_GB - CacheBudget::MIN_GB) as f32;
    (budget.gb().saturating_sub(CacheBudget::MIN_GB) as f32 / span).clamp(0.0, 1.0)
}

#[derive(Clone, Copy)]
pub(super) struct CacheSectionState<'a> {
    pub budget: CacheBudget,
    pub slider_active: bool,
    pub custom_dir: Option<&'a std::path::Path>,
    pub usage: Option<CacheUsage>,
    pub moving: bool,
    pub clearing: bool,
    pub status: Option<&'a str>,
}

pub(super) fn data_section(
    library: &LibrarySnapshot,
    cache: CacheSectionState<'_>,
    window: &mut Window,
    cx: &mut Context<SettingsPanel>,
) -> Div {
    let cache_budget = cache.budget;
    let cache_slider_active = cache.slider_active;
    let cache_dir = cache.custom_dir;
    let cache_busy = cache.moving || cache.clearing;
    let counts = [
        ("曲目", library.tracks),
        ("专辑", library.albums),
        ("艺术家", library.artists),
        ("已收藏", library.liked),
        ("已关注", library.followed),
        ("最近播放", library.recent),
        ("歌单", library.collections),
    ];

    // 七个数并成一行，每格等宽。不排成两列的大数字看板。
    let mut stats = div().w_full().flex().gap(px(theme::GAP_MD));
    for (label, count) in counts {
        stats = stats.child(stat_cell(label, thousands(count)));
    }

    let shittim = crate::common::shittim_assets::available(
        crate::common::shittim_assets::AssetId::DialogPlainBg,
    );
    let dark = theme::mode().is_dark();
    let stats_card = div()
        .relative()
        .w_full()
        .flex()
        .flex_col()
        .when(shittim, |el| {
            el.p(px(theme::GAP_LG))
                .child(crate::common::shittim_assets::slice9(
                    crate::common::shittim_assets::AssetId::DialogPlainBg,
                    crate::common::shittim_assets::BakeMode::SurfaceAdaptive { dark },
                    0.45,
                ))
        })
        .child(stats);

    let panel = cx.entity();
    let ratio = budget_ratio(cache_budget);
    let track_height = if cache_slider_active {
        CACHE_SLIDER_TRACK_H_ACTIVE
    } else {
        CACHE_SLIDER_TRACK_H
    };
    let weak = panel.downgrade();
    let capture = move |bounds: Bounds<Pixels>, _window: &mut Window, cx: &mut App| {
        weak.update(cx, |this, _| this.cache_slider_bounds = Some(bounds))
            .ok();
    };

    let cache_slider = div()
        .id("cache-budget-slider")
        .tab_index(TAB_STOP)
        .focus_visible(theme::focus_ring)
        .role(Role::Slider)
        .aria_label("缓存上限")
        .relative()
        .w_full()
        .h(px(CACHE_SLIDER_HIT_H))
        .flex()
        .items_center()
        .cursor_pointer()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, event: &MouseDownEvent, _window, cx| {
                this.cache_budget_drag = Some(this.cache_budget_at(event.position.x));
                cx.notify();
            }),
        )
        .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _window, cx| {
            if this.cache_budget_drag.is_some() {
                let next = this.cache_budget_at(event.position.x);
                if this.cache_budget_drag != Some(next) {
                    this.cache_budget_drag = Some(next);
                    cx.notify();
                }
            }
        }))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|this, _event: &MouseUpEvent, _window, cx| {
                this.commit_cache_budget_drag(cx);
            }),
        )
        .on_mouse_up_out(
            MouseButton::Left,
            cx.listener(|this, _event: &MouseUpEvent, _window, cx| {
                this.commit_cache_budget_drag(cx);
            }),
        )
        .on_hover(cx.listener(|this, hovered: &bool, _window, cx| {
            if this.cache_slider_hovered != *hovered {
                this.cache_slider_hovered = *hovered;
                cx.notify();
            }
        }))
        .child(
            div()
                .absolute()
                .left(px(CACHE_SLIDER_THUMB_R))
                .right(px(CACHE_SLIDER_THUMB_R))
                .top_0()
                .bottom_0()
                .flex()
                .items_center()
                .child(
                    div()
                        .relative()
                        .w_full()
                        .h(px(track_height))
                        .when(shittim, Styled::rounded_full)
                        .bg(theme::track())
                        .child(
                            div()
                                .absolute()
                                .left_0()
                                .top_0()
                                .h_full()
                                .w(relative(ratio))
                                .when(shittim, Styled::rounded_full)
                                .when(shittim, |el| {
                                    el.bg(linear_gradient(
                                        90.0,
                                        linear_color_stop(theme::accent(), 0.0),
                                        linear_color_stop(theme::cyan(), 1.0),
                                    ))
                                })
                                .when(!shittim, |el| el.bg(theme::control())),
                        )
                        .child(
                            div()
                                .absolute()
                                .top(relative(0.5))
                                .mt(px(-CACHE_SLIDER_THUMB_R))
                                .left(relative(ratio))
                                .ml(px(-CACHE_SLIDER_THUMB_R))
                                .size(px(CACHE_SLIDER_THUMB_R * 2.0))
                                .when(shittim, |el| {
                                    el.rounded_full()
                                        .bg(theme::cyan())
                                        .border_2()
                                        .border_color(theme::panel())
                                })
                                .when(!shittim, |el| {
                                    el.bg(if cache_slider_active {
                                        theme::accent()
                                    } else {
                                        theme::control()
                                    })
                                }),
                        ),
                ),
        )
        .child(
            canvas(
                capture,
                |_bounds: Bounds<Pixels>, _state: (), _window: &mut Window, _cx: &mut App| {},
            )
            .absolute()
            .size_full(),
        );

    let budget_block = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(theme::GAP_XS))
        .pt(px(theme::GAP_SM))
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(theme::GAP_MD))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(theme::GAP_SM))
                        .child(icon(Glyph::Folder, 14., theme::text_muted()))
                        .child(
                            div()
                                .text_size(px(theme::FONT_CAPTION))
                                .text_color(theme::text_muted())
                                .child("缓存上限（封面与流媒体）"),
                        ),
                )
                .child(
                    div()
                        .font(theme::field_font())
                        .text_size(px(theme::FONT_BODY))
                        .font_weight(theme::WEIGHT_TITLE)
                        .text_color(theme::text())
                        .child(cache_budget.label()),
                ),
        )
        .child(cache_slider)
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .font(theme::field_font())
                .text_size(px(theme::FONT_MICRO))
                .text_color(theme::text_faint())
                .child(format!("{} GB", CacheBudget::MIN_GB))
                .child(format!("{} GB", CacheBudget::MAX_GB)),
        );

    let mut paths_group = div().w_full().flex().flex_col().gap(px(theme::GAP_XS));
    if let Some(dir) = data_dir() {
        paths_group = paths_group.child(path_row("数据目录", dir.display().to_string()));
    }
    paths_group = paths_group
        .child(path_row(
            "缓存目录",
            crate::persist::cache_root()
                .map_or_else(|| "未确定".to_owned(), |dir| dir.display().to_string()),
        ))
        .child(info_row("当前缓存", format_cache_usage(cache.usage)));

    let dir_actions = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(theme::GAP_SM))
        .when(cache_busy, |row| row.opacity(0.55))
        .child(text_button_animated(
            "cache-dir-pick",
            if cache.moving {
                "正在迁移"
            } else {
                "更改缓存位置"
            },
            ButtonKind::Secondary,
            window,
            cx,
            {
                let panel = panel.clone();
                move |_, _, cx| panel.update(cx, SettingsPanel::pick_cache_dir)
            },
        ))
        // 只有自定义过位置才需要「恢复默认」，否则点了什么都不会发生。
        .when(cache_dir.is_some(), |row| {
            row.child(text_button_animated(
                "cache-dir-reset",
                "恢复默认",
                ButtonKind::Ghost,
                window,
                cx,
                {
                    let panel = panel.clone();
                    move |_, _, cx| {
                        panel.update(cx, |panel, cx| {
                            panel.start_cache_move(None, cx);
                        });
                    }
                },
            ))
        });

    let clear_actions = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(theme::GAP_SM))
        .when(cache_busy, |row| row.opacity(0.55))
        .child(text_button_animated(
            "cache-clear-all",
            if cache.clearing {
                "正在清理"
            } else {
                "清理全部缓存"
            },
            ButtonKind::Secondary,
            window,
            cx,
            {
                let panel = panel.clone();
                move |_, _, cx| {
                    panel.update(cx, |panel, cx| {
                        panel.request_clear_cache(CacheScope::All, cx);
                    });
                }
            },
        ))
        .child(text_button_animated(
            "cache-clear-covers",
            "仅清封面",
            ButtonKind::Ghost,
            window,
            cx,
            {
                let panel = panel.clone();
                move |_, _, cx| {
                    panel.update(cx, |panel, cx| {
                        panel.request_clear_cache(CacheScope::Covers, cx);
                    });
                }
            },
        ))
        .child(text_button_animated(
            "cache-clear-streams",
            "仅清流媒体",
            ButtonKind::Ghost,
            window,
            cx,
            {
                let panel = panel.clone();
                move |_, _, cx| {
                    panel.update(cx, |panel, cx| {
                        panel.request_clear_cache(CacheScope::Streams, cx);
                    });
                }
            },
        ));

    // 数据目录、缓存目录与缓存上限统一放在同一块，避免路径与缓存设置被统计卡片拆散。
    let mut storage_block = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(theme::GAP_SM))
        .child(sub_title("存储与缓存"))
        .child(paths_group)
        .child(
            div()
                .w_full()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(theme::GAP_SM))
                .child(dir_actions)
                .child(clear_actions),
        );
    if let Some(status) = cache.status {
        storage_block = storage_block.child(
            div()
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_muted())
                .child(status.to_owned()),
        );
    }
    storage_block = storage_block.child(budget_block);

    section("Data", "数据")
        .child(block_row(stats_card))
        .child(block_row(storage_block))
}

/// 音乐文件夹。列出「记住哪些目录」，并且能添加、重扫与移除。
/// 曲库只存曲目，不存「这首是从哪个目录扫来的」，所以这层关系只能显式记一份根。
pub(super) fn roots_block(
    library: &LibrarySnapshot,
    window: &mut Window,
    cx: &mut Context<SettingsPanel>,
) -> Div {
    let scanning = library.scanning;
    let has_tracks = library.has_tracks();
    let mut list = div().flex().flex_col().gap(px(theme::GAP_SM));
    let panel = cx.entity();
    if library.roots.is_empty() {
        list = list.child(
            div()
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_muted())
                .child("还没有音乐文件夹。添加之后，里面新加的歌下次启动会自动补进来。"),
        );
    }
    for (index, root) in library.roots.iter().enumerate() {
        let path = root.path.clone();
        let count = root.count;
        let remove = text_button_animated(
            ("root-remove", index),
            "移除",
            ButtonKind::Ghost,
            window,
            cx,
            {
                let panel = panel.clone();
                let path = path.clone();
                move |_, _, cx| {
                    panel.update(cx, |_, cx| {
                        cx.emit(SettingsPanelEvent::ForgetRoot(path.clone()));
                    });
                }
            },
        );

        list = list.child(
            div()
                .flex()
                .items_center()
                .gap(px(theme::GAP_MD))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(theme::FONT_CAPTION))
                                .text_color(theme::text())
                                .child(path.display().to_string()),
                        )
                        // 移动硬盘未连接或共享盘未挂载时目录不可用，此状态不视为错误。
                        .when(!path.is_dir(), |column| {
                            column.child(
                                div()
                                    .text_size(px(theme::FONT_MICRO))
                                    .text_color(theme::text_muted())
                                    .child("这个文件夹现在不在，接上之后重新扫描即可"),
                            )
                        }),
                )
                .child(
                    div()
                        .flex_none()
                        .font(theme::field_font())
                        .text_size(px(theme::FONT_FIELD_SIZE))
                        .text_color(theme::text_faint())
                        .child(format!("{} 首", thousands(count))),
                )
                .child(remove),
        );
    }

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(theme::GAP_MD))
        .child(sub_title("音乐文件夹"))
        .child(list)
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(theme::GAP_XS))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(theme::GAP_SM))
                        .child(text_button_animated(
                            "root-add",
                            "添加文件夹",
                            ButtonKind::Secondary,
                            window,
                            cx,
                            {
                                let panel = panel.clone();
                                move |_, _, cx| {
                                    panel.update(cx, |_, cx| {
                                        cx.emit(SettingsPanelEvent::ImportFolder);
                                    });
                                }
                            },
                        ))
                        .child(text_button_animated(
                            "root-rescan",
                            if scanning {
                                "正在扫描"
                            } else {
                                "重新扫描"
                            },
                            ButtonKind::Primary,
                            window,
                            cx,
                            {
                                let panel = panel.clone();
                                move |_, _, cx| {
                                    panel.update(cx, |_, cx| cx.emit(SettingsPanelEvent::Rescan));
                                }
                            },
                        ))
                        // 曲库空着时重读标签没有意义；有曲目时与扫描按钮排成一行。
                        .when(has_tracks, |row| {
                            row.child(text_button_animated(
                                "root-refresh-tags",
                                "重读全部标签",
                                ButtonKind::Secondary,
                                window,
                                cx,
                                {
                                    let panel = panel.clone();
                                    move |_, _, cx| {
                                        panel.update(cx, |_, cx| {
                                            cx.emit(SettingsPanelEvent::RefreshTags);
                                        });
                                    }
                                },
                            ))
                        }),
                )
                .when(has_tracks, |block| {
                    block.child(
                        div()
                            .text_size(px(theme::FONT_MICRO))
                            .text_color(theme::text_muted())
                            .child("标签如果修改了没有显示，可使用「重读全部标签」"),
                    )
                }),
        )
}

/// 把内部写法 `ctrl-up` 翻成界面上的 `Ctrl + ↑`，只翻展示层。
/// `keymap.rs` 绑定的仍是原始串，两边都从 `crate::shortcuts::keys` 取值。
pub(super) fn pretty_keys(raw: &str) -> String {
    raw.split('-')
        .map(|part| match part {
            "ctrl" => "Ctrl".to_owned(),
            "cmd" => "Cmd".to_owned(),
            "alt" => "Alt".to_owned(),
            "shift" => "Shift".to_owned(),
            "up" => "↑".to_owned(),
            "down" => "↓".to_owned(),
            "left" => "←".to_owned(),
            "right" => "→".to_owned(),
            "space" => "Space".to_owned(),
            "escape" => "Esc".to_owned(),
            "enter" => "Enter".to_owned(),
            "delete" => "Delete".to_owned(),
            "home" => "Home".to_owned(),
            "end" => "End".to_owned(),
            other if other.len() == 1 => other.to_uppercase(),
            other => other.to_owned(),
        })
        .collect::<Vec<_>>()
        .join(" + ")
}

#[cfg(test)]
mod tests {
    use super::{
        CACHE_SLIDER_THUMB_R, budget_from_track, budget_ratio, dop_carriers, format_bit_depths,
        format_exclusive_groups,
    };
    use crate::settings::CacheBudget;
    use capstan_audio::capabilities::Capabilities;

    #[test]
    fn format_bit_depths_handles_int_packed_and_float_variants() {
        assert_eq!(format_bit_depths(&["16", "24", "32"]), "16、24、32 bit");
        assert_eq!(
            format_bit_depths(&["16", "24", "24/32", "Float32"]),
            "16、24、24/32 bit、Float32"
        );
        assert_eq!(format_bit_depths(&["Float32"]), "Float32");
    }

    #[test]
    fn format_exclusive_groups_merges_rates_sharing_depths() {
        let single = format_exclusive_groups(&[
            (44_100, vec!["16", "24", "32"]),
            (48_000, vec!["16", "24", "32"]),
            (384_000, vec!["16", "24", "32"]),
        ]);
        assert_eq!(single, vec!["44.1 / 48 / 384 kHz · 16、24、32 bit"]);

        let multi = format_exclusive_groups(&[
            (44_100, vec!["16", "24"]),
            (48_000, vec!["16", "24"]),
            (176_400, vec!["24/32", "Float32"]),
        ]);
        assert_eq!(
            multi,
            vec![
                "44.1 / 48 kHz（16、24 bit）",
                "176.4 kHz（24/32 bit、Float32）",
            ]
        );
    }

    #[test]
    fn dop_carriers_lists_supported_dsd_rates() {
        let caps = Capabilities {
            name: "DAC".to_owned(),
            formats: vec![
                (44_100, vec!["16", "24"]),
                (176_400, vec!["24"]),
                (352_800, vec!["24/32"]),
                (705_600, vec!["16", "Float32"]),
            ],
        };
        assert_eq!(
            dop_carriers(&caps),
            vec!["DSD64（176.4 kHz）", "DSD128（352.8 kHz）"]
        );
    }

    #[test]
    fn cache_slider_maps_track_edges_and_every_gb_stop() {
        let width = 312.0;
        assert_eq!(budget_from_track(0.0, 0.0, width), CacheBudget::from_gb(1));
        assert_eq!(
            budget_from_track(-50.0, 0.0, width),
            CacheBudget::from_gb(1)
        );
        assert_eq!(
            budget_from_track(width, 0.0, width),
            CacheBudget::from_gb(16)
        );
        assert_eq!(
            budget_from_track(width + 50.0, 0.0, width),
            CacheBudget::from_gb(16)
        );

        let usable = width - 2.0 * CACHE_SLIDER_THUMB_R;
        for gb in CacheBudget::MIN_GB..=CacheBudget::MAX_GB {
            let budget = CacheBudget::from_gb(gb);
            let x = CACHE_SLIDER_THUMB_R + budget_ratio(budget) * usable;
            assert_eq!(budget_from_track(x, 0.0, width), budget);
        }
    }

    #[test]
    fn degenerate_cache_slider_width_falls_back_to_min() {
        assert_eq!(budget_from_track(10.0, 0.0, 4.0), CacheBudget::from_gb(1));
        assert_eq!(budget_from_track(0.0, 0.0, 0.0), CacheBudget::from_gb(1));
    }
}
