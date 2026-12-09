use super::*;

/// 手动浏览有 3 秒保质期，期内换行不抢画面，过期后换行就交还跟随。
#[test]
fn 手动浏览过三秒后换行就重新跟随() {
    let now = Instant::now();
    assert!(
        !crate::components::lyrics::manual_expired(Some(now), now),
        "刚滚完就换行，用户还在读，不能抢画面"
    );
    assert!(
        !crate::components::lyrics::manual_expired(Some(now), now + Duration::from_millis(2_900)),
        "差一点点也算还没过期"
    );
    assert!(
        crate::components::lyrics::manual_expired(
            Some(now),
            now + crate::components::lyrics::MANUAL_HOLD
        ),
        "正好满 3 秒就该交还"
    );
    assert!(
        crate::components::lyrics::manual_expired(None, now),
        "没有计时记录时宁可跟回去，也别卡在无主偏移上"
    );
}

#[test]
fn 均匀行高时中心距离就是行号加半格() {
    for count in 1..10 {
        let heights = vec![H; count];
        for active in 0..count {
            assert_eq!(
                active_center_from_top(&heights, active),
                (active as f32 + 0.5) * H,
                "{count} 行第 {active} 行的锚距不对"
            );
        }
    }
    assert_eq!(active_center_from_top(&[], 3), 0.0, "空列不能 panic");
    // 换曲瞬间可能残留旧序号，越界输入必须限制在末行。
    let heights = vec![H; 3];
    assert_eq!(active_center_from_top(&heights, 99), 2.5 * H);
}

#[test]
fn 换行时锚距按上一行的实际高度推进() {
    let uniform = vec![H; 8];
    for active in 0..7 {
        assert_eq!(
            active_center_from_top(&uniform, active + 1) - active_center_from_top(&uniform, active),
            H,
            "行高统一时换一句恰好走一行高，弹簧每步位移才等距"
        );
    }
    // 上一行增高会改变下一行的锚距，不能假设固定行高。
    let mut mixed = vec![H; 8];
    mixed[3] = H + T;
    assert_eq!(
        active_center_from_top(&mixed, 4) - active_center_from_top(&mixed, 3),
        H + T / 2.0
    );
}

#[test]
fn 当前行下方的行不影响它是否居中() {
    // 锚距仅取决于列顶至当前行中心，后续行高不影响居中。
    let base = vec![H; 7];
    let mut below = base.clone();
    below[5] += 3.0 * T;
    assert_eq!(
        active_center_from_top(&base, 2),
        active_center_from_top(&below, 2)
    );

    // 当前行上方的行增高，锚距等量增加。
    let mut above = base.clone();
    above[1] += T;
    assert_eq!(
        active_center_from_top(&above, 2) - active_center_from_top(&base, 2),
        T
    );

    // 当前行自身增高仅按一半计入锚距，以保持中心对齐。
    let mut own = base.clone();
    own[2] += T;
    assert_eq!(
        active_center_from_top(&own, 2) - active_center_from_top(&base, 2),
        T / 2.0
    );
}

#[test]
fn 行高各自装得下自己的药丸() {
    let plain = line("原文原文", None, 0);
    let bilingual = line("原文原文", Some("译文译文"), 0);
    let trans_box = line_box(translation_size(BASE));
    assert!(
        row_height(&bilingual, true, WIDE, BASE, false)
            > row_height(&plain, true, WIDE, BASE, false),
        "多一行译文就要多占一行"
    );
    assert_eq!(
        row_height(&bilingual, true, WIDE, BASE, false)
            - row_height(&plain, true, WIDE, BASE, false),
        trans_box,
        "译文行按自己的字号加高"
    );

    let three_languages = line("原文", Some("译文一\n译文二"), 0);
    assert_eq!(translation_rows(&three_languages), ["译文一", "译文二"]);
    assert_eq!(
        translation_rows(&line("原文", Some("  \n \n"), 0)),
        [] as [&str; 0]
    );
    assert_eq!(
        row_height(&three_languages, true, WIDE, BASE, false)
            - row_height(&line("原文", None, 0), true, WIDE, BASE, false),
        2.0 * trans_box
    );

    // 当前行与邻行均按各自字号、字重验证槽位可完整容纳药丸。
    for chars in [3usize, 14, 15, 24, 25, 60] {
        let text = "字".repeat(chars);
        for translation in [None, Some("译文译文"), Some(&"译".repeat(50) as &str)] {
            let row = line(&text, translation, 0);
            for budget in [WIDE, NARROW, 320.0, 608.0] {
                for (is_active, size, bold) in [(true, BASE, true), (false, idle_size(BASE), false)]
                {
                    let pill = pill_height(&row, size, budget, bold, false) + 2.0 * PILL_PAD_Y;
                    assert!(
                        pill + ROW_GAP <= row_height(&row, is_active, budget, BASE, false) + 0.5,
                        "{chars} 字 / 译文 {translation:?} / 预算 {budget} / 字号 {size} 顶出槽位：{pill} > {}",
                        row_height(&row, is_active, budget, BASE, false) - ROW_GAP
                    );
                }
            }
        }
    }
}

#[test]
fn 双语行的墨迹中心落在药丸中心() {
    // 各盒墨迹居中后，联合中心按墨迹高度加权。
    let ink_center = |boxes: &[f32], sizes: &[f32]| -> f32 {
        let mut tops = vec![0.0];
        for box_h in &boxes[..boxes.len() - 1] {
            let next = tops.last().unwrap() + box_h;
            tops.push(next);
        }
        let inks: Vec<f32> = sizes.iter().map(|size| size * 0.9).collect();
        let total: f32 = inks.iter().sum();
        inks.iter()
            .zip(&tops)
            .zip(boxes)
            .map(|((ink, top), box_h)| ink * (top + box_h / 2.0))
            .sum::<f32>()
            / total
    };
    let middle = |boxes: &[f32]| boxes.iter().sum::<f32>() / 2.0;

    let size = BASE;
    let sizes = [size, translation_size(size)];
    let boxes = [line_box(sizes[0]), line_box(sizes[1])];
    assert!(
        (ink_center(&boxes, &sizes) - middle(&boxes)).abs() < 0.5,
        "等比盒高的墨迹中心 {} 应等于内容中心 {}",
        ink_center(&boxes, &sizes),
        middle(&boxes)
    );

    let old = [sizes[0] * 1.618, 26.0];
    assert!(
        ink_center(&old, &sizes) > middle(&old) + 3.0,
        "固定译文盒应把墨迹压低（旧 bug）"
    );
}

#[test]
fn 文字盒随字号等比缩放() {
    assert_eq!(line_box(20.0), (20.0 * LINE_BOX_RATIO).round());
    assert!(line_box(28.0) > 26.0, "28px 的译文盒不能矮过旧的固定 26px");
    assert!(line_box(32.0) > line_box(28.0));
}

#[test]
fn 未唱到的字比唱过的淡() {
    let karaoke = line("甲乙", None, 3);
    assert_eq!(karaoke.word_index(Duration::ZERO), Some(0));
    assert_eq!(karaoke.word_index(Duration::from_millis(400)), Some(2));
    // 越过行尾后仍停留在最后一格。
    assert_eq!(karaoke.word_index(Duration::from_secs(9)), Some(2));
    // 无逐字信息的行返回 `None`，由界面整行点亮。
    assert_eq!(line("甲乙", None, 0).word_index(Duration::ZERO), None);
}

#[test]
fn 采样率写成千赫() {
    assert_eq!(sample_rate_label(48_000), "48 kHz");
    assert_eq!(sample_rate_label(44_100), "44.1 kHz");
    assert_eq!(sample_rate_label(96_000), "96 kHz");
    assert_eq!(sample_rate_label(192_000), "192 kHz");
}

/// 混音起点的封面必须与常态单张一致，避免过渡开始时跳变。
#[test]
fn 混音起点就是常态单张() {
    for stage in [340.0f32, 270.0] {
        let layout = dual_cover_layout(stage, 0.0);
        assert_eq!(
            layout.prev,
            CoverFrame {
                x: 0.0,
                y: 0.0,
                size: stage,
                opacity: 1.0
            },
            "{stage}px 舞台：起点必须正好是整张前曲"
        );
        assert_eq!(
            layout.next.opacity, 0.0,
            "{stage}px 舞台：后曲起点必须完全透明"
        );
        assert!(layout.capsule.abs() < 0.001, "胶囊起点不该已经亮起");
    }
}

/// 中点处两图视觉权重平衡，几何对称与标题换题使用同一进度。
#[test]
fn 混音中点半程两张打平() {
    for stage in [340.0f32, 270.0] {
        let layout = dual_cover_layout(stage, 0.5);
        let (a, b) = (layout.prev, layout.next);
        let side = (stage - PAIR_GAP) / 2.0;
        assert_eq!(a.x, 0.0, "前曲始终贴左");
        assert!(
            (b.x + b.size - stage).abs() < 0.01,
            "{stage}px 舞台：后曲右缘应贴齐舞台，实际 {}",
            b.x + b.size
        );
        assert!(
            (b.x - (a.x + a.size) - PAIR_GAP).abs() < 0.01,
            "{stage}px 舞台：两张之间的净空应恒为 {PAIR_GAP}，实际 {}",
            b.x - (a.x + a.size)
        );
        assert!(
            (a.size - side).abs() < 4.0 && (b.size - side).abs() < 4.0,
            "{stage}px 舞台：中点附近两张应接近并排基准 {side}，实际 {} / {}",
            a.size,
            b.size
        );
        assert!(
            (a.opacity - b.opacity).abs() < 0.18,
            "{stage}px 舞台：中点的视觉权重应打平，实际 {} vs {}",
            a.opacity,
            b.opacity
        );
        let center = (a.x + a.size / 2.0 + b.x + b.size / 2.0) / 2.0;
        assert!(
            (center - stage / 2.0).abs() <= 2.0,
            "{stage}px 舞台：两张应关于中线对称，中心落在 {center}"
        );
        assert!(layout.capsule > 0.99, "中点胶囊应已完全亮起");
    }
}

/// 混音收尾时胶囊沿用编排余辉，不得在单张封面上重新点亮。
#[test]
fn 混音收尾不在单张封面上重新点亮胶囊() {
    let end = dual_cover_layout(340.0, 1.0).capsule;
    assert!(end < 0.01, "终点编排值应已淡出");
    assert_eq!(
        capsule_stage(None, false, false, end),
        end,
        "混音结束后的单张帧要沿用收尾值，而不是回到 1"
    );
    assert_eq!(
        capsule_stage(None, false, true, end),
        1.0,
        "真在混音时没有双碟（缺一张封面），胶囊照常亮起"
    );
    assert_eq!(
        capsule_stage(Some(0.4), true, true, 0.0),
        1.0,
        "减动态时两张静置并排，胶囊不从 0 淡入"
    );
    assert_eq!(
        capsule_stage(Some(0.4), false, true, 0.0),
        0.4,
        "双碟期以编排值为准"
    );
}

/// 后曲开始放大时胶囊应快速退场，避免遮挡封面。
#[test]
fn 后曲放大时胶囊抢先退场() {
    let stage = 340.0;
    let handoff = dual_cover_layout(stage, HANDOFF_BEGIN);
    assert!(handoff.capsule > 0.99, "交接开始前胶囊仍是满亮");

    // 阶段三自己的时钟还没走完四分之一，胶囊就该收干净了。
    for t in [CAPSULE_OUT, 0.35, 0.5, 0.8, 1.0] {
        let p = HANDOFF_BEGIN + (1.0 - HANDOFF_BEGIN) * t;
        let layout = dual_cover_layout(stage, p);
        assert!(
            layout.capsule < 0.01,
            "阶段三走到 {t:.2} 时胶囊仍亮着 {:.3}",
            layout.capsule
        );
    }
    // 退场本身是单调的，不会中途回弹。
    let mut last = 1.0;
    let mut t = 0.0f32;
    while t <= 1.0 {
        let now = dual_cover_layout(stage, HANDOFF_BEGIN + (1.0 - HANDOFF_BEGIN) * t).capsule;
        assert!(
            now <= last + 1e-6,
            "胶囊在阶段三回弹了：{last:.3} → {now:.3}"
        );
        last = now;
        t += 0.01;
    }
}

/// 混音终点须与后曲常态单张一致，避免结束帧跳变。
#[test]
fn 混音终点严丝合缝交给后曲() {
    for stage in [340.0f32, 270.0] {
        let layout = dual_cover_layout(stage, 1.0);
        assert_eq!(
            layout.next,
            CoverFrame {
                x: 0.0,
                y: 0.0,
                size: stage,
                opacity: 1.0
            },
            "{stage}px 舞台：终点必须正好是整张后曲"
        );
        assert_eq!(layout.prev.opacity, 0.0, "前曲必须退净，否则会拖一条残影");
        assert!(layout.capsule.abs() < 0.001, "胶囊终点应已淡出");
    }
}

/// 密采样下三阶段边界均不应出现跳变。
#[test]
fn 三阶段之间没有跳变() {
    let stage = 340.0;
    let mut last = dual_cover_layout(stage, 0.0);
    let mut p = 0.0f32;
    while p < 1.0 {
        p = (p + 0.005).min(1.0);
        let now = dual_cover_layout(stage, p);
        for (name, before, after) in [("前曲", last.prev, now.prev), ("后曲", last.next, now.next)]
        {
            assert!(
                (before.x - after.x).abs() < 24.0
                    && (before.y - after.y).abs() < 24.0
                    && (before.size - after.size).abs() < 24.0
                    && (before.opacity - after.opacity).abs() < 0.15,
                "p = {p} 时{name}跳变：{before:?} → {after:?}"
            );
        }
        last = now;
    }
}

/// 混音进度按估计斜率推进，20 Hz 快照不得形成画面台阶。
#[test]
fn 混音进度匀速推进() {
    let mut ramp = MixRamp::default();
    // 混音长 8 秒，快照 20 Hz、量化至千分之一，画面为 60 fps。
    let (mix_secs, frame) = (8.0f32, 1.0 / 60.0);
    let (mut t, mut shown) = (0.0f32, 0.0f32);
    let mut steps: Vec<f32> = Vec::new();
    while t < 3.0 {
        t += frame;
        let raw = (t / 0.05).floor() * 0.05 / mix_secs;
        let next = ramp.step(raw.min(1.0), frame, true);
        assert!(next >= shown - 1e-6, "进度倒退了：{shown} → {next}");
        if t > 0.8 {
            steps.push(next - shown);
        }
        shown = next;
    }
    let mean = steps.iter().sum::<f32>() / steps.len() as f32;
    let (min, max) = steps
        .iter()
        .fold((f32::MAX, 0.0f32), |(lo, hi), &d| (lo.min(d), hi.max(d)));
    assert!(mean > 0.0, "混音期必须一直在前进");
    assert!(
        max / min < 1.25,
        "每帧位移不该忽大忽小：min {min} / mean {mean} / max {max}"
    );
    // 匀速推进仍需贴近快照，3 秒时残差应受控。
    let raw = (t / 0.05).floor() * 0.05 / mix_secs;
    assert!(
        (shown - raw).abs() < 0.01,
        "展示值跑偏了：shown {shown} / raw {raw}"
    );
}

/// 混音到一半才打开歌词页，直接落到当前进度，不倒放一遍前情。
#[test]
fn 混音中途出现直接落位() {
    let mut ramp = MixRamp::default();
    assert!((ramp.step(0.42, 0.016, true) - 0.42).abs() < 1e-6);
}

/// 首档快照可能已延迟几十毫秒，混音起步仍须从整张封面开始以避免跳变。
#[test]
fn 混音起步不从半路插入() {
    let mut ramp = MixRamp::default();
    assert_eq!(ramp.step(0.008, 1.0 / 60.0, true), 0.0);
    assert!(ramp.step(0.013, 1.0 / 60.0, true) > 0.0);
}

/// 中段几何必须保持不变，仅以亮度完成交接，避免亚像素缩放形成抖动。
#[test]
fn 中段几何保持不动() {
    let stage = 340.0;
    let first = dual_cover_layout(stage, SPLIT_END);
    let mut p = SPLIT_END;
    while p < HANDOFF_BEGIN {
        p = (p + 0.02).min(HANDOFF_BEGIN);
        let now = dual_cover_layout(stage, p);
        for (name, a, b) in [
            ("前曲", first.prev, now.prev),
            ("后曲", first.next, now.next),
        ] {
            assert_eq!(
                (a.x, a.y, a.size),
                (b.x, b.y, b.size),
                "p = {p} 时{name}动了"
            );
        }
    }
    // 同时验证中段两端的亮度按设计完成交接。
    let end = dual_cover_layout(stage, HANDOFF_BEGIN);
    assert!((first.prev.opacity - 1.0).abs() < 1e-6);
    assert!((first.next.opacity - 0.68).abs() < 1e-6);
    assert!((end.prev.opacity - 0.50).abs() < 1e-6);
    assert!((end.next.opacity - 1.0).abs() < 1e-6);
}

/// 末段位移须保持可见速度，避免整像素画面呈现为逐级抖动而非减速。
#[test]
fn 入退场落位不再爬行() {
    let stage = 340.0;
    let rest = ((stage - PAIR_GAP) / 2.0).floor();
    // 按 16 秒混音、60fps 折算，阶段一持续 2.56 秒。
    let per_frame = 1.0 / (16.0 * 60.0);
    let mut p = SPLIT_END - 0.03;
    let mut crawl = 0;
    while p < SPLIT_END {
        p += per_frame;
        let size = dual_cover_layout(stage, p.min(SPLIT_END)).prev.size;
        if size - rest < 2.0 {
            crawl += 1;
        }
    }
    assert!(
        crawl < 20,
        "最后 2px 用了 {crawl} 帧（约 {:.2}s），会读成一格一格地爬",
        crawl as f32 / 60.0
    );
}

/// 暂停时保持展示值，避免对齐快照导致封面回跳。
#[test]
fn 混音暂停后定格() {
    let mut ramp = MixRamp::default();
    let mut shown = 0.0;
    for i in 0..120 {
        shown = ramp.step(i as f32 * 0.05 / 8.0, 1.0 / 60.0, true);
    }
    let paused = ramp.step(shown + 0.02, 0.5, false);
    assert_eq!(paused, shown);
}

/// 快照倒退表明时间轴重置，应丢弃旧状态并对齐当前进度。
#[test]
fn 混音快照倒退后重来() {
    let mut ramp = MixRamp::default();
    for i in 0..120 {
        ramp.step(i as f32 * 0.005, 1.0 / 60.0, true);
    }
    assert!((ramp.step(0.3, 1.0 / 60.0, true) - 0.3).abs() < 1e-6);
    assert!((ramp.step(0.35, 1.0 / 60.0, true) - 0.35).abs() < 0.05);
}
