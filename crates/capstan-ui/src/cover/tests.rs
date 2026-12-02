#[test]
fn fnv1a_is_stable_and_distinguishes_inputs() {
    assert_eq!(super::fnv1a(b"cover"), super::fnv1a(b"cover"));
    assert_ne!(super::fnv1a(b"cover-a"), super::fnv1a(b"cover-b"));
    assert_eq!(
        super::fnv1a(b""),
        0xcbf2_9ce4_8422_2325,
        "空输入应当返回偏移基准值"
    );
}

#[test]
fn decoded_cover_is_bgra_not_rgba() {
    use image::GenericImage as _;

    // 源图取 1024 宽，正好落在最高一档，插值不会给逐字节断言带上 ±1 噪声。
    const W: u32 = 1024;
    let mut source = image::DynamicImage::new_rgb8(W, 2);
    for x in 0..W {
        let color = if x < W / 2 {
            image::Rgba([255, 0, 0, 255])
        } else {
            image::Rgba([0, 0, 255, 255])
        };
        source.put_pixel(x, 0, color);
        source.put_pixel(x, 1, color);
    }
    let mut png = Vec::new();
    source
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .expect("编码测试 PNG 不应失败");

    let (frame, bytes) = super::decode_bgra(&png, 512).expect("合法 PNG 应当解得出来");
    let buffer = frame.buffer().as_raw();
    assert_eq!(frame.buffer().width(), 512, "1024×2 应当缩到 512×1");
    assert_eq!(
        bytes,
        buffer.len(),
        "带回来的字节数必须就是这张位图的实际占用，缓存预算全靠它"
    );

    assert_eq!(
        [buffer[0], buffer[1], buffer[2], buffer[3]],
        [0, 0, 255, 255],
        "红色像素的 BGRA 应当是 [0,0,255,255]"
    );
    let blue = 256 * 4;
    assert_eq!(
        [
            buffer[blue],
            buffer[blue + 1],
            buffer[blue + 2],
            buffer[blue + 3]
        ],
        [255, 0, 0, 255],
        "蓝色像素的 BGRA 应当是 [255,0,0,255]"
    );
}

#[test]
fn a_500px_cover_actually_shrinks_to_the_requested_tier() {
    let source = image::DynamicImage::new_rgb8(500, 500);
    let mut png = Vec::new();
    source
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .expect("编码测试 PNG 不应失败");

    for (size, bucket) in [(44.0, 64), (32.0, 64), (200.0, 256)] {
        assert_eq!(
            super::bucket_for(size, 1.0),
            bucket,
            "{size}px 槽位应当取 {bucket} 档"
        );
        let (frame, _) = super::decode_bgra(&png, bucket).expect("合法 PNG 应当解得出来");
        assert_eq!(
            (frame.buffer().width(), frame.buffer().height()),
            (bucket, bucket),
            "{size}px 槽位拿到的位图必须已经缩到 {bucket}，否则又会在 GPU 里被 5 倍以上缩小"
        );
    }
}

#[test]
fn tiers_keep_the_worst_case_minification_under_2_3x() {
    let mut worst = 0f32;
    for pair in super::BUCKETS.windows(2) {
        let (small, large) = (pair[0] as f32, pair[1] as f32);
        assert!(large > small, "档位必须递增");
        worst = worst.max(large / small);
    }
    assert!(
        worst <= 2.3,
        "最坏情况要把 {worst:.2} 倍缩小交给没有 mip 链的双线性，会重新出现色块"
    );
    assert_eq!(super::bucket_for(9999.0, 1.0), 512);
    assert_eq!(super::bucket_for(1.0, 1.0), 64);
    assert_eq!(super::bucket_for(9999.0, 1.5), 512);
}

#[test]
fn each_slot_in_the_layout_maps_to_the_expected_tier() {
    for (label, size, tier) in [
        ("侧栏行", 32.0, 64),
        ("列表行", 40.0, 64),
        ("下一首", 44.0, 64),
        ("迷你条", 56.0, 64),
        ("详情页头图", 180.0, 192),
        ("正在播放", 200.0, 256),
    ] {
        assert_eq!(super::bucket_for(size, 1.0), tier, "{label}（{size}px）");
    }

    // 高 DPI 必须按真实缩放取档，沿用 100% 的档会让文字与细节发糊。
    assert_eq!(super::bucket_for(200.0, 1.25), 256);
    assert_eq!(super::bucket_for(200.0, 1.5), 384);
    assert!(
        super::bucket_for(150.0, 1.0) < super::bucket_for(150.0, 1.5),
        "按真实缩放取档必须比固定 1.5 倍小，否则省不下显存"
    );
}

#[test]
fn the_same_cover_is_cached_per_tier() {
    let id = capstan_core::TrackId::from_path(std::path::Path::new("x.flac"));
    let small = super::bucket_for(44.0, 1.0);
    let large = super::bucket_for(200.0, 1.0);
    assert_ne!(small, large, "44 与 200 应当落在不同档");
    let a = super::CoverKey::Track(id, small);
    let b = super::CoverKey::Track(id, large);
    assert_ne!(a, b);
}

fn decoded(hash: u64, bucket: u32) -> super::Decoded {
    let frame = image::Frame::new(image::RgbaImage::from_pixel(
        bucket,
        bucket,
        image::Rgba([0, 0, 0, 255]),
    ));
    let bytes = frame.buffer().as_raw().len();
    super::Decoded::Fresh {
        image: (hash, bucket),
        frame,
        bytes,
    }
}

/// 按 `ready_file` 相同的方式造键，淘汰后可以回查同一个槽位。
fn slot_of(hash: u64, bucket: u32) -> super::CoverKey {
    super::CoverKey::File(
        capstan_core::TrackId::from_path(std::path::Path::new(&format!("{hash}.png"))),
        bucket,
    )
}

#[test]
fn the_budget_is_measured_in_bytes_not_in_bitmaps() {
    let mut cache = super::CoverCache {
        limit: 3 * 1024 * 1024,
        ..Default::default()
    };
    let mut evicted = Vec::new();
    for hash in 0..5u64 {
        evicted.extend(cache.store_key(slot_of(hash, 512), Some(decoded(hash, 512))));
    }

    assert!(
        cache.bytes <= cache.limit,
        "装了 5 张 1MB 之后还占 {}MB，预算没起作用",
        cache.bytes / 1_048_576
    );
    assert_eq!(
        cache.images.len(),
        3,
        "1MB 一张、预算 3MB，应当只留最近三张"
    );
    assert_eq!(
        evicted.len(),
        2,
        "淘汰下来的两张要交给调用方去还显存，不能只从表里摘掉就算完"
    );
    assert!(
        cache
            .ready_file(std::path::Path::new("0.png"), 512.0)
            .is_none(),
        "最旧那张应当已被淘汰，且指向它的槽位一起清掉（否则取图会拿到悬空引用）"
    );
    assert!(
        cache
            .ready_file(std::path::Path::new("4.png"), 512.0)
            .is_some(),
        "刚存进去的那张不该被连累"
    );
}

#[test]
fn one_oversized_bitmap_still_gets_kept() {
    let mut cache = super::CoverCache {
        limit: 1024,
        ..Default::default()
    };
    cache.store_key(slot_of(1, 64), Some(decoded(1, 64)));

    assert_eq!(cache.images.len(), 1, "至少得留一张");
    assert!(
        cache
            .ready_file(std::path::Path::new("1.png"), 32.0)
            .is_some()
    );
}

/// 取用要刷新使用时刻，一直显示的那张不能因为别的封面不断解码而被淘汰。
#[test]
fn reading_a_cached_bitmap_refreshes_its_lru_turn() {
    let mut cache = super::CoverCache {
        limit: 3 * 1024 * 1024,
        ..Default::default()
    };
    for hash in 0..3u64 {
        cache.store_key(slot_of(hash, 512), Some(decoded(hash, 512)));
    }

    assert!(
        cache
            .ready_file(std::path::Path::new("0.png"), 512.0)
            .is_some(),
        "先确认 0 号确实在缓存里"
    );
    cache.store_key(slot_of(3, 512), Some(decoded(3, 512)));

    assert!(
        cache
            .ready_file(std::path::Path::new("0.png"), 512.0)
            .is_some(),
        "刚读过的那张应当被算作最近使用，不能先淘汰它"
    );
    assert!(
        cache
            .ready_file(std::path::Path::new("1.png"), 512.0)
            .is_none(),
        "最久没用的应当是 1 号"
    );
}

/// 同一份封面字节第二次进解码线程时，直接共用缓存里的位图，不再解一遍。
#[test]
fn a_second_decode_of_the_same_content_reuses_the_bitmap() {
    let mut cache = super::CoverCache {
        limit: 3 * 1024 * 1024,
        ..Default::default()
    };
    let content = b"same cover bytes";
    let image = (super::fnv1a(content), 512);
    cache.store_key(slot_of(image.0, image.1), Some(decoded(image.0, image.1)));

    // 内容不是合法图片，只要还尝试解码就会失败；能拿到 Shared 就证明解码被跳过了。
    let reused = super::load_bytes(content, 512, &cache.registry).expect("应当复用已解码的位图");
    let super::Decoded::Shared {
        image: reused_id,
        bitmap,
        bytes,
    } = reused
    else {
        panic!("同一内容不该再走一次解码");
    };

    let cached = &cache.images[&image];
    assert_eq!(reused_id, image);
    assert!(
        std::sync::Arc::ptr_eq(&bitmap, &cached.image),
        "复用的必须是缓存里那一份位图"
    );
    assert_eq!(bytes, cached.bytes, "复用不能再记一遍字节数");
}

/// 冷启动命中索引与磁盘缩略图时，不得打开音频容器。这里故意把文件写成非音频字节，
/// 只要能拿到图，就证明链路没进 `read_cover`。
#[test]
fn a_cold_start_hits_the_disk_thumbnail_without_opening_the_audio_container() {
    let dir = tempfile::tempdir().expect("临时目录");
    let index = super::CoverIndex::load(dir.path(), None);
    let registry: super::SharedImages =
        std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));

    let frame = image::Frame::new(image::RgbaImage::from_pixel(
        64,
        64,
        image::Rgba([1, 2, 3, 255]),
    ));
    let hash = 0x1234_5678;
    super::write_thumb(dir.path(), hash, 64, &frame);

    let path = dir.path().join("track.flac");
    std::fs::write(&path, b"not an audio container").expect("写假音频");
    let (modified, size) = super::file_stamp(&path).expect("取文件指纹");
    index.record(
        capstan_core::TrackId::from_path(&path),
        modified,
        size,
        hash,
    );

    let decoded = super::load(&path, 64, &registry, &index, Some(dir.path()))
        .expect("索引命中时应当直接读磁盘缩略图");
    let super::Decoded::Fresh { frame, .. } = decoded else {
        panic!("冷启动应当是磁盘产物");
    };
    assert_eq!(
        (frame.buffer().width(), frame.buffer().height()),
        (64, 64),
        "缩略图尺寸必须按文件头还原"
    );
}

#[test]
fn the_index_invalidates_when_the_file_stamp_changes() {
    let dir = tempfile::tempdir().expect("临时目录");
    let index = super::CoverIndex::load(dir.path(), None);
    let id = capstan_core::TrackId(7);
    index.record(id, Some(1), Some(2), 0xabc);

    assert_eq!(index.lookup(id, Some(1), Some(2)), Some(0xabc));
    assert_eq!(index.lookup(id, Some(1), Some(3)), None, "大小变化必须失效");
    assert_eq!(
        index.lookup(id, Some(9), Some(2)),
        None,
        "修改时间变化必须失效"
    );

    // 新建实例从追加日志恢复，冷启动才有意义。
    let reloaded = super::CoverIndex::load(dir.path(), None);
    assert_eq!(reloaded.lookup(id, Some(1), Some(2)), Some(0xabc));
}
