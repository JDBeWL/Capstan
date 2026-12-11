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
    assert_eq!(super::bucket_for(9999.0, 1.0), super::MAX_BUCKET);
    assert_eq!(super::bucket_for(1.0, 1.0), 64);
    assert_eq!(super::bucket_for(9999.0, 1.5), super::MAX_BUCKET);
    assert_eq!(super::bucket_for(460.0, 1.0), 512);
    assert_eq!(super::bucket_for(460.0, 1.5), 768);
    assert_eq!(super::bucket_for(460.0, 2.0), 1024);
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
    let mut evicted_keys = Vec::new();
    for hash in 0..5u64 {
        let dropped = cache.store_key(slot_of(hash, 512), Some(decoded(hash, 512)));
        evicted.extend(dropped.images);
        evicted_keys.extend(dropped.keys);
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
    assert_eq!(evicted_keys, [slot_of(0, 512), slot_of(1, 512)]);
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

    let decoded = super::load(&path, true, None, 64, &registry, &index, Some(dir.path()))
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
fn cue_external_cover_loads_directly_without_reading_audio_container() {
    let dir = tempfile::tempdir().expect("临时目录");
    let registry: super::SharedImages =
        std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
    let index = super::CoverIndex::default();

    // 音频镜像不需要存在或可读，has_embedded=false 必须直接加载外置封面。
    let missing_audio = dir.path().join("CDImage.tta");
    let external = dir.path().join("cover.png");
    let mut png = Vec::new();
    let img = image::RgbaImage::from_pixel(32, 32, image::Rgba([0x10, 0x80, 0xf0, 0xff]));
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .expect("编码 PNG");
    std::fs::write(&external, &png).expect("写外置封面");

    let decoded = super::load(
        &missing_audio,
        false,
        Some(&external),
        64,
        &registry,
        &index,
        Some(dir.path()),
    )
    .expect("仅有外置封面时应当直接加载外置图");
    assert!(matches!(decoded, super::Decoded::Fresh { .. }));
}

/// 缩略图头部的宽高来自磁盘文件，损坏到 `u32::MAX` 时 `width * height * 4` 会乘法溢出
/// （debug 下直接 panic）。必须用 checked 运算挡掉，让调用方回退到重新解码音频。
#[test]
fn a_corrupt_thumbnail_header_is_rejected_instead_of_overflowing() {
    let dir = tempfile::tempdir().expect("临时目录");
    let registry: super::SharedImages =
        std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
    let hash = 0xdead_beef_u64;
    let bucket = 256;

    let mut bytes = Vec::new();
    bytes.extend_from_slice(super::THUMB_MAGIC);
    bytes.extend_from_slice(&u32::MAX.to_le_bytes());
    bytes.extend_from_slice(&u32::MAX.to_le_bytes());
    std::fs::write(super::thumb_path(dir.path(), hash, bucket), bytes).expect("写坏缩略图");

    assert!(
        super::load_thumb(dir.path(), hash, bucket, &registry).is_none(),
        "尺寸对不上必须返回 None，而不是溢出"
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

#[test]
fn fallback_ready_prefers_nearest_higher_then_largest_lower_bucket() {
    let mut cache = super::CoverCache::default();
    let id = capstan_core::TrackId(42);

    // 仅缓存 128 与 384 两档时，请求 512 应兜底回 384，不闪白也不丢封面。
    cache.store_key(super::CoverKey::Track(id, 128), Some(decoded(10, 128)));
    cache.store_key(super::CoverKey::Track(id, 384), Some(decoded(20, 384)));
    let lower = cache
        .fallback_ready(id, 460.0)
        .expect("目标档位 512 缺失时应回退到最大低档位 384");
    assert_eq!(lower.size(0).width.0, 384);

    // 即使目标档位 512 被标记为 Missing，仍应回退到已就绪的 384。
    cache.store_key(super::CoverKey::Track(id, 512), None);
    let still_lower = cache
        .fallback_ready(id, 460.0)
        .expect("目标档位失败时也应复用已就绪档位");
    assert_eq!(still_lower.size(0).width.0, 384);

    // 若更高档位 768 与 1024 同时就绪，请求 512 应优先选最接近的高档位 768。
    cache.store_key(super::CoverKey::Track(id, 1024), Some(decoded(40, 1024)));
    cache.store_key(super::CoverKey::Track(id, 768), Some(decoded(30, 768)));
    let higher = cache
        .fallback_ready(id, 460.0)
        .expect("存在更高档位时应优先返回最接近的高档位");
    assert_eq!(higher.size(0).width.0, 768);
}

#[test]
fn canonical_remote_cover_url_strips_legacy_netease_param_only() {
    assert_eq!(
        super::canonical_remote_cover_url("https://p1.music.126.net/abc/cover.jpg").as_ref(),
        "https://p1.music.126.net/abc/cover.jpg"
    );
    assert_eq!(
        super::canonical_remote_cover_url("https://p2.music.126.net/abc/cover.jpg?param=300y300")
            .as_ref(),
        "https://p2.music.126.net/abc/cover.jpg"
    );
    assert_eq!(
        super::canonical_remote_cover_url(
            "http://p3.music.126.net/abc/cover.jpg?foo=1&param=200y200&bar=2#top"
        )
        .as_ref(),
        "http://p3.music.126.net/abc/cover.jpg?foo=1&bar=2#top"
    );
    assert_eq!(
        super::canonical_remote_cover_url("https://cdn.example.com/cover.jpg?param=300y300")
            .as_ref(),
        "https://cdn.example.com/cover.jpg?param=300y300",
        "非网易云图床不得改写查询参数"
    );
}

#[test]
fn cached_remote_source_scales_to_new_bucket_without_refetching() {
    let dir = tempfile::tempdir().expect("临时目录");
    let index = super::CoverIndex::load(dir.path(), None);
    let registry: super::SharedImages =
        std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));

    let source = image::DynamicImage::new_rgb8(800, 800);
    let mut png = Vec::new();
    source
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .expect("编码测试 PNG");
    let hash = super::fnv1a(&png);
    let url = "https://p1.music.126.net/demo/cover.jpg";
    index.record(capstan_core::TrackId::from_remote(url), None, None, hash);
    super::write_source(dir.path(), hash, &png);

    // 传入带旧缩略参数的同封面地址并请求 512 档，应直接命中本地原图缓存并缩放，不访问网络。
    let super::LoadResult::Ready(decoded) = super::load_remote(
        "https://p1.music.126.net/demo/cover.jpg?param=300y300",
        512,
        &registry,
        &index,
        Some(dir.path()),
        None,
    ) else {
        panic!("应从本地原图缓存直接缩放");
    };
    let super::Decoded::Fresh { frame, .. } = decoded else {
        panic!("首次解 512 档应当产出新帧");
    };
    assert_eq!(
        (frame.buffer().width(), frame.buffer().height()),
        (512, 512)
    );
    assert!(
        super::thumb_path(dir.path(), hash, 512).exists(),
        "缩放结果应写入 512 档缩略图缓存"
    );
}

#[test]
fn clear_memory_drops_images_resets_slots_and_bumps_generation() {
    let mut cache = super::CoverCache::default();
    let id = capstan_core::TrackId(99);
    cache.store_key(super::CoverKey::Track(id, 128), Some(decoded(7, 128)));
    cache.store_key(super::CoverKey::Track(id, 256), None);
    assert!(cache.ready(id, 128.0).is_some());
    assert!(cache.is_missing(id, 256.0));
    let before_gen = cache.generation;

    let dropped = cache.clear_memory(None, None);

    assert_eq!(dropped.len(), 1);
    assert_eq!(cache.bytes, 0);
    assert_eq!(cache.generation, before_gen.wrapping_add(1));
    assert!(cache.ready(id, 128.0).is_none());
    assert!(
        !cache.is_missing(id, 256.0),
        "清理后旧的 Missing 槽位应重置"
    );
    assert!(
        cache.registry.lock().expect("registry 锁").is_empty(),
        "后台共享位图表应同步清空"
    );
}

/// 同一张封面被反复请求时只能从「无请求」进入一次「加载中」，
/// 否则每个新露出的行都会 notify 整棵树，滚动时压不住重绘。
#[test]
fn repeated_requests_for_the_same_cover_only_enter_loading_once() {
    let mut cache = super::CoverCache::default();
    let key = super::CoverKey::Track(capstan_core::TrackId(1), 64);

    assert!(cache.begin_loading(key), "首次请求应从无请求进入加载中");
    assert!(
        !cache.begin_loading(key),
        "同一键重复请求不得再次通知，避免重绘风暴"
    );
    assert!(cache.slots.contains_key(&key));

    // 已确认缺失的键同理，重复请求不再触发新的加载。
    cache.slots.insert(key, super::Slot::Missing);
    assert!(!cache.begin_loading(key));
}

/// 后台索引回填完成前必须按 Miss 处理，让缩略图走正常解码；
/// 回填完成后才命中，且不阻塞 UI 首帧。
#[test]
fn a_background_index_reports_miss_before_backfill_and_hits_after() {
    let dir = tempfile::tempdir().expect("临时目录");
    let id = capstan_core::TrackId(7);
    std::fs::write(
        dir.path().join("index.log"),
        format!("{id} 1 2 {:016x}\n", 0xabc),
    )
    .expect("写索引日志");

    // 空索引（后台回填完成前）一律 Miss。
    assert_eq!(
        super::CoverIndex::default().lookup(id, Some(1), Some(2)),
        None,
        "索引未载入时不得命中"
    );

    let index = super::CoverIndex::load_async(dir.path().to_path_buf(), None);
    let mut loaded = false;
    for _ in 0..400 {
        if index.lookup(id, Some(1), Some(2)) == Some(0xabc) {
            loaded = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(loaded, "后台索引应在超时前完成回填");
}
