use std::io::{Read, Seek, SeekFrom};

use symphonia::core::io::MediaSource;
use url::Url;

use super::{
    BufferedHttpMediaSource, HlsMediaSource, LiveHttpMediaSource, MediaInput, Playlist,
    UrlRefresher, parse_playlist, prune_stream_cache,
};

#[test]
fn parses_master_and_media_playlists() {
    let base = Url::parse("https://example.test/hls/master.m3u8").unwrap();
    let master = parse_playlist(
        &base,
        "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=128000\nlow/index.m3u8\n",
    )
    .unwrap();
    assert_eq!(
        master,
        Playlist::Master(vec![
            Url::parse("https://example.test/hls/low/index.m3u8").unwrap()
        ])
    );

    let media = parse_playlist(
        &base,
        "#EXTM3U\n#EXTINF:4,\nseg0.aac\n#EXTINF:4,\nseg1.aac\n#EXT-X-ENDLIST\n",
    )
    .unwrap();
    assert_eq!(
        media,
        Playlist::Media(vec![
            Url::parse("https://example.test/hls/seg0.aac").unwrap(),
            Url::parse("https://example.test/hls/seg1.aac").unwrap()
        ])
    );
}

#[test]
fn media_input_keeps_local_and_remote_separate() {
    let local = MediaInput::local("/music/a.flac");
    assert_eq!(local.extension(), Some("flac"));
    assert!(!local.is_remote());
    let remote =
        MediaInput::http("https://example.test/a.mp3?token=x", "/tmp/cache").with_live(true);
    assert_eq!(remote.extension(), Some("mp3"));
    assert!(remote.is_remote());
    assert!(remote.is_live());
    assert_ne!(local, remote);
}

#[test]
fn hls_materializes_master_and_segments() {
    let temp = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let server = runtime.block_on(wiremock::MockServer::start());
    runtime.block_on(async {
        wiremock::Mock::given(wiremock::matchers::path("/master.m3u8"))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_string("#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=128000\n/media.m3u8\n"),
            )
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::path("/media.m3u8"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_string(
                "#EXTM3U\n#EXTINF:1,\n/seg0.ts\n#EXTINF:1,\n/seg1.ts\n#EXT-X-ENDLIST\n",
            ))
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::path("/seg0.ts"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(b"AA"))
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::path("/seg1.ts"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(b"BB"))
            .mount(&server)
            .await;
    });
    let mut source =
        HlsMediaSource::new(&format!("{}/master.m3u8", server.uri()), temp.path()).unwrap();
    let mut body = Vec::new();
    source.read_to_end(&mut body).unwrap();
    assert_eq!(body, b"AABB");
}

#[test]
fn hls_segments_are_rejected_by_url_guard() {
    let temp = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let server = runtime.block_on(wiremock::MockServer::start());
    runtime.block_on(async {
        wiremock::Mock::given(wiremock::matchers::path("/master.m3u8"))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_string("#EXTM3U\n#EXTINF:1,\n/internal-seg.ts\n#EXT-X-ENDLIST\n"),
            )
            .mount(&server)
            .await;
    });
    let guard = super::UrlGuard::new(|url: &str| {
        if url.contains("/internal-seg") {
            Err("内网分片".to_owned())
        } else {
            Ok(())
        }
    });
    let result = HlsMediaSource::with_headers_and_guard(
        &format!("{}/master.m3u8", server.uri()),
        temp.path(),
        &[],
        Some(&guard),
        None,
    );
    let error = result.err().expect("分片地址必须经过门控");
    assert!(error.to_string().contains("内网分片"), "{error}");
}

#[test]
fn http_source_refreshes_after_403_and_410() {
    let temp = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let server = runtime.block_on(wiremock::MockServer::start());
    let old = format!("{}/old", server.uri());
    let gone = format!("{}/gone", server.uri());
    let new = format!("{}/new", server.uri());
    runtime.block_on(async {
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/old"))
            .respond_with(wiremock::ResponseTemplate::new(403))
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/gone"))
            .respond_with(wiremock::ResponseTemplate::new(410))
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/new"))
            .and(wiremock::matchers::header("x-token", "abc"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(b"fresh"))
            .mount(&server)
            .await;
    });
    let next_target = new.clone();
    let refresher = UrlRefresher::new(move || Some(next_target.clone()));
    let headers = vec![("x-token".to_owned(), "abc".to_owned())];

    let mut source_403 =
        BufferedHttpMediaSource::with_options(&old, temp.path(), &headers, Some(&refresher))
            .unwrap();
    let mut body = Vec::new();
    source_403.read_to_end(&mut body).unwrap();
    assert_eq!(body, b"fresh");

    let mut source_410 =
        BufferedHttpMediaSource::with_options(&gone, temp.path(), &headers, Some(&refresher))
            .unwrap();
    let mut body2 = Vec::new();
    source_410.read_to_end(&mut body2).unwrap();
    assert_eq!(body2, b"fresh");
}

#[test]
fn live_http_source_streams_without_seeking() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let server = runtime.block_on(wiremock::MockServer::start());
    runtime.block_on(async {
        wiremock::Mock::given(wiremock::matchers::path("/live"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(b"radio-pcm"))
            .mount(&server)
            .await;
    });
    let mut source =
        LiveHttpMediaSource::open(&format!("{}/live", server.uri()), &[], None, None).unwrap();
    assert!(!source.is_seekable());
    assert_eq!(source.byte_len(), None);
    assert!(source.seek(SeekFrom::Start(0)).is_err());
    let mut body = Vec::new();
    source.read_to_end(&mut body).unwrap();
    assert_eq!(body, b"radio-pcm");
}

#[test]
fn http_source_reads_a_cached_body_and_seeks() {
    let temp = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let server = runtime.block_on(wiremock::MockServer::start());
    runtime.block_on(async {
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .respond_with(
                wiremock::ResponseTemplate::new(206)
                    .insert_header("content-range", "bytes 0-3/4")
                    .set_body_bytes(b"data"),
            )
            .mount(&server)
            .await;
    });
    let url = format!("{}/audio.mp3", server.uri());
    let mut source = BufferedHttpMediaSource::new(&url, temp.path()).unwrap();
    let mut body = Vec::new();
    source.read_to_end(&mut body).unwrap();
    assert_eq!(body, b"data");
    source.seek(SeekFrom::Start(1)).unwrap();
    let mut one = [0u8; 2];
    source.read_exact(&mut one).unwrap();
    assert_eq!(&one, b"at");
}

#[test]
fn stream_cache_prunes_oldest_entries_beyond_budget() {
    let temp = tempfile::tempdir().unwrap();
    let first = temp.path().join("0000000000000001.media");
    let second = temp.path().join("0000000000000002.media");
    std::fs::write(&first, vec![1u8; 100]).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(&second, vec![2u8; 100]).unwrap();

    prune_stream_cache(temp.path(), 140);
    assert!(!first.exists(), "最旧的缓存应当被淘汰");
    assert!(second.exists(), "较新的缓存应当保留");
}

#[test]
fn stream_cache_prune_protects_the_named_file_and_cleans_stale_tmp() {
    let temp = tempfile::tempdir().unwrap();
    let keep = super::cache_file(temp.path(), "keep");
    let older = super::cache_file(temp.path(), "older");
    std::fs::write(&keep, vec![1u8; 100]).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(&older, vec![2u8; 100]).unwrap();
    let stale = temp.path().join(".x.123.0.tmp");
    std::fs::write(&stale, vec![0u8; 10]).unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&stale)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(7200))
        .unwrap();

    super::prune_stream_cache_keeping(temp.path(), 120, Some(&keep));
    assert!(keep.is_file(), "受保护的文件即使最旧也不能被淘汰");
    assert!(!older.is_file(), "未受保护的旧缓存应被淘汰");
    assert!(!stale.exists(), "超过一小时的孤儿临时文件应被清理");
}

#[test]
fn incomplete_partial_content_is_rejected_before_caching() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let server = runtime.block_on(wiremock::MockServer::start());
    runtime.block_on(async {
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .respond_with(
                wiremock::ResponseTemplate::new(206)
                    .insert_header("content-range", "bytes 0-1/4")
                    .set_body_bytes(b"da"),
            )
            .mount(&server)
            .await;
    });
    let temp = tempfile::tempdir().unwrap();
    let result = BufferedHttpMediaSource::new(&format!("{}/a.mp3", server.uri()), temp.path());
    assert!(
        result.is_err(),
        "只覆盖前 2 字节的 206 分片不能当完整文件缓存"
    );
}

#[test]
fn default_public_guard_blocks_ssrf_targets() {
    let guard = super::public_url_guard();
    for url in [
        "http://127.0.0.1:8080/a",
        "http://[::1]/a",
        "http://169.254.169.254/latest/meta-data",
        "http://10.0.0.5/a",
        "http://0.0.0.0/a",
        "file:///etc/passwd",
        "http://localhost/a",
    ] {
        assert!(guard.check(url).is_err(), "{url} 必须被拦截");
    }
    // 公网 IP 字面量不触发 DNS，可确定放行。
    assert!(guard.check("https://1.1.1.1/a").is_ok());
}

#[test]
fn fetch_remote_bytes_enforces_size_limit() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let server = runtime.block_on(wiremock::MockServer::start());
    runtime.block_on(async {
        wiremock::Mock::given(wiremock::matchers::path("/small"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(b"hello"))
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::path("/big"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(vec![0u8; 64]))
            .mount(&server)
            .await;
    });
    let client = super::media_client(true).unwrap();
    let allow_all = super::UrlGuard::new(|_| Ok(()));
    let ok = super::fetch_remote_bytes_via(
        client,
        &format!("{}/small", server.uri()),
        &[],
        16,
        &allow_all,
    )
    .unwrap();
    assert_eq!(ok, b"hello");
    assert!(
        super::fetch_remote_bytes_via(
            client,
            &format!("{}/big", server.uri()),
            &[],
            16,
            &allow_all,
        )
        .is_err()
    );
}

#[test]
fn private_guarded_fetch_can_reach_lan_domains_by_name() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let server = runtime.block_on(wiremock::MockServer::start());
    runtime.block_on(async {
        wiremock::Mock::given(wiremock::matchers::path("/cover"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(b"img"))
            .mount(&server)
            .await;
    });
    let port = server.address().port();
    let url = format!("http://localhost:{port}/cover");
    let allow_all = super::UrlGuard::new(|_| Ok(()));

    let error = super::fetch_remote_bytes_guarded(&url, &[], 16, &allow_all)
        .expect_err("未授权局域网的抓取应被公网解析器拦下");
    assert!(
        matches!(error, super::AudioError::Network(_)),
        "应报网络错误，而不是别的失败：{error}"
    );

    let lan_guard = allow_all.allowing_private_network(true);
    let bytes = super::fetch_remote_bytes_guarded(&url, &[], 16, &lan_guard)
        .expect("拿到 network.private 后应能抓取局域网域名");
    assert_eq!(bytes, b"img");
}

#[test]
fn custom_byte_stream_input_opens_reads_and_respects_format_hint() {
    struct MemSource(std::io::Cursor<Vec<u8>>);
    impl Read for MemSource {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.0.read(buf)
        }
    }
    impl Seek for MemSource {
        fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
            self.0.seek(pos)
        }
    }
    impl super::ByteStreamSource for MemSource {
        fn is_seekable(&self) -> bool {
            true
        }
        fn byte_len(&self) -> Option<u64> {
            Some(self.0.get_ref().len() as u64)
        }
    }

    let factory = super::CustomSourceFactory::new(|| {
        Ok(Box::new(MemSource(std::io::Cursor::new(
            b"fLaC1234".to_vec(),
        ))))
    });
    let input = MediaInput::custom(
        "plugin://demo/track-1",
        Some(".flac".to_owned()),
        false,
        factory,
    );
    assert!(input.is_remote());
    assert!(!input.is_live());
    assert_eq!(input.extension(), Some("flac"));
    let mut source = input.open().unwrap();
    assert!(source.is_seekable());
    assert_eq!(source.byte_len(), Some(8));
    let mut bytes = Vec::new();
    source.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, b"fLaC1234");
}

#[test]
fn media_urls_reject_private_literals_without_permission() {
    for raw in [
        "http://127.0.0.1/x",
        "http://[::1]/x",
        "http://[::ffff:127.0.0.1]/x",
        "http://100.64.0.1/x",
        "http://169.254.169.254/latest/meta-data",
    ] {
        let url = url::Url::parse(raw).expect("测试 URL");
        assert!(
            super::ensure_media_url(&url, false).is_err(),
            "{raw} 未授权局域网时必须被拒绝"
        );
        assert!(
            super::ensure_media_url(&url, true).is_ok(),
            "{raw} 拿到授权后应放行"
        );
    }
    let ftp = url::Url::parse("ftp://example.test/x").expect("测试 URL");
    assert!(
        super::ensure_media_url(&ftp, true).is_err(),
        "只允许 http/https"
    );
    let public = url::Url::parse("http://1.1.1.1/x").expect("测试 URL");
    assert!(super::ensure_media_url(&public, false).is_ok());
}

#[test]
fn remote_media_follows_cdn_redirects() {
    let temp = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let server = runtime.block_on(wiremock::MockServer::start());
    runtime.block_on(async {
        wiremock::Mock::given(wiremock::matchers::path("/start"))
            .respond_with(wiremock::ResponseTemplate::new(302).insert_header("location", "/final"))
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::path("/final"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(b"redirected"))
            .mount(&server)
            .await;
    });

    let url = format!("{}/start", server.uri());
    let mut source = BufferedHttpMediaSource::new(&url, temp.path()).unwrap();
    let mut body = Vec::new();
    source.read_to_end(&mut body).unwrap();
    assert_eq!(body, b"redirected", "CDN 302 应被受控跟随");
}

#[test]
fn redirect_loops_are_rejected() {
    let temp = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let server = runtime.block_on(wiremock::MockServer::start());
    runtime.block_on(async {
        wiremock::Mock::given(wiremock::matchers::path("/loop"))
            .respond_with(wiremock::ResponseTemplate::new(302).insert_header("location", "/loop"))
            .mount(&server)
            .await;
    });

    let Err(error) = BufferedHttpMediaSource::new(&format!("{}/loop", server.uri()), temp.path())
    else {
        panic!("重定向环必须失败");
    };
    assert!(error.to_string().contains("重定向"), "{error}");
}

#[test]
fn stream_cache_rejects_bodies_over_the_byte_limit() {
    let temp = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let server = runtime.block_on(wiremock::MockServer::start());
    runtime.block_on(async {
        wiremock::Mock::given(wiremock::matchers::path("/big"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(vec![0u8; 64]))
            .mount(&server)
            .await;
    });

    let client = super::media_client(true).unwrap();
    let mut response = client.get(format!("{}/big", server.uri())).send().unwrap();
    let cache = temp.path().join("x.media");
    let error = super::stream_to_cache(&mut response, &cache, 16, None, None)
        .expect_err("超过上限必须中止");
    assert!(error.to_string().contains("上限"), "{error}");
    assert!(!cache.exists(), "超限不应留下缓存文件");
    assert!(
        std::fs::read_dir(temp.path()).unwrap().next().is_none(),
        "超限不应留下临时文件"
    );
}

#[test]
fn stream_and_download_share_one_media_client_per_network_policy() {
    let public = super::media_client(false).unwrap();
    // 同一网络策略下无论流式读取还是整段下载都返回同一个客户端，避免多开连接池与运行时线程。
    assert!(std::ptr::eq(public, super::media_client(false).unwrap()));
    let private = super::media_client(true).unwrap();
    assert!(
        !std::ptr::eq(public, private),
        "授权局域网与非授权必须是两个解析策略不同的客户端"
    );
}

#[test]
fn hls_playlists_with_too_many_segments_are_rejected() {
    let temp = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let server = runtime.block_on(wiremock::MockServer::start());
    let mut playlist = String::from("#EXTM3U\n");
    for _ in 0..=super::MAX_HLS_SEGMENTS {
        playlist.push_str("#EXTINF:1,\nseg.ts\n");
    }
    runtime.block_on(async {
        wiremock::Mock::given(wiremock::matchers::path("/many.m3u8"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_string(playlist))
            .mount(&server)
            .await;
    });

    let Err(error) =
        HlsMediaSource::with_headers(&format!("{}/many.m3u8", server.uri()), temp.path(), &[])
    else {
        panic!("超过分片数上限必须失败");
    };
    assert!(error.to_string().contains("分片数"), "{error}");
}

#[test]
fn stable_cache_key_hits_disk_across_changing_signed_urls_and_reports_progress() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let temp = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let server = runtime.block_on(wiremock::MockServer::start());
    let hits = std::sync::Arc::new(AtomicUsize::new(0));
    let hits_clone = std::sync::Arc::clone(&hits);
    let payload = vec![0x5Au8; 128 * 1024];
    let payload_resp = payload.clone();
    runtime.block_on(async {
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .respond_with(move |_req: &wiremock::Request| {
                hits_clone.fetch_add(1, Ordering::SeqCst);
                wiremock::ResponseTemplate::new(200).set_body_bytes(payload_resp.clone())
            })
            .mount(&server)
            .await;
    });

    let first = MediaInput::http(format!("{}/cdn1/song?sig=aaa", server.uri()), temp.path())
        .with_cache_key("plugin-http:v1:community.netease:song:42:flac:999:240000");
    assert!(!first.is_cached());
    assert!(first.needs_buffering());

    let ratios = std::cell::RefCell::new(Vec::new());
    let mut source = first
        .open_with_hooks(None, Some(&|ratio| ratios.borrow_mut().push(ratio)))
        .unwrap();
    let mut body = Vec::new();
    source.read_to_end(&mut body).unwrap();
    assert_eq!(body, payload);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    let recorded = ratios.into_inner();
    assert!(!recorded.is_empty(), "首次网络下载应上报缓冲进度");
    assert!((recorded.last().copied().unwrap_or(0.0) - 1.0).abs() < f32::EPSILON);

    // 换一条带不同签名的新短链，使用同一稳定 cache_key，应直接命中磁盘且不再请求网络或显示缓冲中。
    let second = MediaInput::http(format!("{}/cdn2/song?sig=bbb", server.uri()), temp.path())
        .with_cache_key("plugin-http:v1:community.netease:song:42:flac:999:240000");
    assert!(second.is_cached());
    assert!(!second.needs_buffering());

    let second_ratios = std::cell::RefCell::new(Vec::new());
    let mut second_source = second
        .open_with_hooks(None, Some(&|ratio| second_ratios.borrow_mut().push(ratio)))
        .unwrap();
    let mut second_body = Vec::new();
    second_source.read_to_end(&mut second_body).unwrap();
    assert_eq!(second_body, payload);
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "命中稳定缓存键时不得再次请求网络"
    );
    assert!(
        second_ratios.into_inner().is_empty(),
        "命中磁盘缓存时不应上报下载进度"
    );
}

#[test]
fn stream_cache_hit_refreshes_mtime_for_lru() {
    let temp = tempfile::tempdir().unwrap();
    let older = super::cache_file(temp.path(), "song-a");
    let newer = super::cache_file(temp.path(), "song-b");
    std::fs::write(&older, vec![1u8; 80]).unwrap();
    std::fs::write(&newer, vec![2u8; 80]).unwrap();

    let past = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    let mid = std::time::SystemTime::now() - std::time::Duration::from_secs(600);
    std::fs::OpenOptions::new()
        .write(true)
        .open(&older)
        .unwrap()
        .set_modified(past)
        .unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&newer)
        .unwrap()
        .set_modified(mid)
        .unwrap();

    // 重新打开 song-a 应刷新其修改时间，随后淘汰预算应先清掉未被重播的 song-b。
    let _source = BufferedHttpMediaSource::from_cache(&older).unwrap();
    prune_stream_cache(temp.path(), 120);
    assert!(older.is_file(), "刚刚重播命中的缓存应被保留");
    assert!(!newer.is_file(), "更久未访问的缓存应先被淘汰");
}
