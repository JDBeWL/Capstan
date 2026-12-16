use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use opus_pure::{Application, OggOpusWriter, OpusEncoder, OpusHead};

use super::{
    OpusSource, PageIndex, RATE, READ_BYTES, find, reorder_to_wav_order, rfind, total_frames,
};

fn take_read_bytes() -> u64 {
    READ_BYTES.swap(0, Ordering::Relaxed)
}

/// 用 opus-pure 自身的编码器生成 6 秒 440Hz 立体声的真实 Ogg/Opus 文件。
fn fixture(path: &std::path::Path, seconds: u32) {
    let mut encoder = OpusEncoder::new(48_000, 2, Application::Audio).expect("建编码器");
    let head = OpusHead::for_encoder(&encoder, 48_000);
    let mut writer = OggOpusWriter::new(Vec::new(), head).expect("建 Ogg 写入器");
    let mut pcm = vec![0.0f32; 960 * 2];
    let mut out = vec![0u8; 4000];

    for packet in 0..seconds * 50 {
        for frame in 0..960 {
            let t = (packet * 960 + frame) as f32 / 48_000.0;
            let sample = (std::f32::consts::TAU * 440.0 * t).sin() * 0.3;
            let at = frame as usize * 2;
            pcm[at] = sample;
            pcm[at + 1] = sample;
        }
        let len = encoder.encode(&pcm, 960, &mut out).expect("编码测试 Opus");
        writer.write_packet(&out[..len]).expect("写 Opus 包");
    }

    let bytes = writer.finish().expect("收尾 Ogg");
    std::fs::write(path, bytes).expect("写测试文件");
}

fn assert_similar(actual: &[f32], expected: &[f32]) {
    assert_eq!(actual.len(), expected.len(), "样本数对不上");
    for (index, (a, b)) in actual.iter().zip(expected).enumerate() {
        assert!(
            (a - b).abs() < 0.05,
            "第 {index} 个样本偏移过大：{a} vs {b}"
        );
    }
}

/// 索引里只收包边界页，granule 必须单调。
#[test]
fn the_page_index_lists_packet_boundaries_in_order() {
    let dir = tempfile::tempdir().expect("建临时目录");
    let path = dir.path().join("tone.opus");
    fixture(&path, 6);

    let mut source = OpusSource::new(&path).expect("打开测试文件");
    source.seek(Duration::from_secs(3)).expect("建立索引");
    assert!(source.index_page_count() > 1, "长音频应当有多个可跳转页");

    let index = PageIndex::scan(&path, source.reader.serial()).expect("扫描索引");
    assert!(index.audio_start > 0);
    assert!(
        index
            .pages
            .windows(2)
            .all(|pair| pair[0].granule <= pair[1].granule)
    );
}

/// 跳到 0 秒必须回到第一帧；不能因为第一页还没结束就落到第二页。
#[test]
fn seeking_to_zero_starts_at_the_first_output_frame() {
    let dir = tempfile::tempdir().expect("建临时目录");
    let path = dir.path().join("tone.opus");
    fixture(&path, 2);

    let mut sequential = OpusSource::new(&path).expect("打开");
    let expected: Vec<f32> = sequential.by_ref().take(960 * 2).collect();

    let mut indexed = OpusSource::new(&path).expect("打开");
    indexed.seek(Duration::ZERO).expect("seek 到开头");
    let actual: Vec<f32> = indexed.by_ref().take(960 * 2).collect();

    assert_similar(&actual, &expected);
}

#[test]
fn interleaved_reads_preserve_odd_boundaries_and_end_trim() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chunks.opus");
    fixture(&path, 2);
    let mut stream = OpusSource::new(&path).unwrap();
    stream.seek(Duration::from_millis(530)).unwrap();
    let mut expected = OpusSource::new(&path).unwrap();
    expected.seek(Duration::from_millis(530)).unwrap();
    let mut block = [0.0; 257];
    let mut count = 0;
    loop {
        let n = stream.read_chunk(&mut block).unwrap();
        if n == 0 {
            break;
        }
        assert!(expected.by_ref().take(n).eq(block[..n].iter().copied()));
        count += n;
    }
    assert!(count > 48_000);
    assert_eq!(expected.next(), None);
}

/// 后段 seek 必须落回与顺序解码相同的音频，而且只解预滚附近的少量包。
#[test]
fn indexed_seek_matches_a_sequential_decode() {
    let dir = tempfile::tempdir().expect("建临时目录");
    let path = dir.path().join("tone.opus");
    fixture(&path, 6);

    let target = Duration::from_millis(3_000);
    let skip = (target.as_secs_f64() * f64::from(RATE)) as usize * 2;
    let mut sequential = OpusSource::new(&path).expect("打开");
    let expected: Vec<f32> = sequential.by_ref().skip(skip).take(960 * 2).collect();

    let mut indexed = OpusSource::new(&path).expect("打开");
    indexed.seek(target).expect("索引 seek");
    let actual: Vec<f32> = indexed.by_ref().take(960 * 2).collect();

    assert_similar(&actual, &expected);
    assert!(
        indexed.seek_packets() < 100,
        "只该解预滚附近，实际解了 {} 个包（整段约 150 个）",
        indexed.seek_packets()
    );
}

/// 性能基准，29 秒处的 seek 不该把前 29 秒全部解码。
#[test]
#[ignore = "性能基准，手动运行"]
fn seeking_near_the_end_skips_most_packets() {
    let dir = tempfile::tempdir().expect("建临时目录");
    let path = dir.path().join("long.opus");
    fixture(&path, 30);

    let target = Duration::from_secs(29);
    let mut indexed = OpusSource::new(&path).expect("打开");
    let _ = take_read_bytes();
    let indexed_start = Instant::now();
    indexed.seek(target).expect("索引 seek");
    let indexed_time = indexed_start.elapsed();
    let indexed_bytes = take_read_bytes();
    let index_bytes = indexed.index.as_ref().map_or(0, |index| {
        index.pages.len() * std::mem::size_of::<super::PageEntry>()
    });
    let _ = indexed.next();

    let mut sequential = OpusSource::new(&path).expect("打开");
    let _ = take_read_bytes();
    let sequential_start = Instant::now();
    sequential.decoder.reset_state().expect("重置解码器");
    sequential
        .seek_from_start((target.as_secs_f64() * f64::from(RATE)) as u64)
        .expect("顺序 seek");
    let sequential_time = sequential_start.elapsed();
    let sequential_bytes = take_read_bytes();

    println!(
        "Opus 后段 seek：索引 {indexed_time:?} / {indexed_bytes} 字节 / {} 包，\
         顺序 {sequential_time:?} / {sequential_bytes} 字节；索引常驻 {index_bytes} 字节",
        indexed.seek_packets()
    );
    assert!(
        indexed_bytes < sequential_bytes,
        "索引 seek 读的字节应当少于从头解到目标（{indexed_bytes} vs {sequential_bytes}）"
    );
    assert!(
        indexed.seek_packets() < 200,
        "索引 seek 不该解到两千多个包里的绝大多数"
    );
}

#[test]
fn find_reports_the_first_hit_and_rfind_the_last() {
    let haystack = b"..OggS....OggS..";
    assert_eq!(find(haystack, b"OggS"), Some(2));
    assert_eq!(rfind(haystack, b"OggS"), Some(10));
    assert_eq!(find(haystack, b"nope"), None);
    // 窗口比片段长时，`windows` 给不出任何窗口，此处不该 panic。
    assert_eq!(find(b"ab", b"abc"), None);
}

/// 造一个 Ogg 页，捕获串 + 版本 + 头类型 + 8 字节 granule + 页内容。
fn page(granule: i64, body: &[u8]) -> Vec<u8> {
    let mut bytes = b"OggS".to_vec();
    bytes.extend_from_slice(&[0, 0]);
    bytes.extend_from_slice(&granule.to_le_bytes());
    bytes.extend_from_slice(body);
    bytes
}

/// 首页。`OpusHead` 落在偏移 28，即 27 字节页头加 1 字节段表。
/// 头之后依次是版本、声道数、`pre_skip`。
fn first_page(pre_skip: u16) -> Vec<u8> {
    let mut body = vec![0u8; 28 - 14];
    body.extend_from_slice(b"OpusHead");
    body.push(1); // 版本
    body.push(2); // 声道数
    body.extend_from_slice(&pre_skip.to_le_bytes());
    body.push(0); // 补够字节，`pre_skip` 的读取窗口要求至少 40 字节
    page(0, &body)
}

/// 帧数 = 最后一页 granule − `pre_skip`，只有末页的 granule 是全曲长度。
#[test]
fn duration_comes_from_the_last_page_minus_pre_skip() {
    let dir = tempfile::tempdir().expect("建临时目录");
    let path = dir.path().join("tone.opus");

    let mut bytes = first_page(312);
    bytes.extend_from_slice(&page(312 + 48_000, &[0u8; 8]));
    std::fs::write(&path, &bytes).expect("写测试文件");

    assert_eq!(total_frames(&path), Some(48_000));
}

/// granule 尚未追上 `pre_skip` 时无有效样本，故不报告该值，而非报告负值。
#[test]
fn a_granule_below_pre_skip_yields_no_frames() {
    let dir = tempfile::tempdir().expect("建临时目录");
    let path = dir.path().join("empty.opus");

    let mut bytes = first_page(312);
    bytes.extend_from_slice(&page(100, &[0u8; 8]));
    std::fs::write(&path, &bytes).expect("写测试文件");

    assert_eq!(total_frames(&path), None);
}

/// 没有 `OpusHead` 时 `pre_skip` 按 0 算，仍给得出帧数，不把整首长度一起丢掉。
#[test]
fn a_missing_pre_skip_falls_back_to_zero() {
    let dir = tempfile::tempdir().expect("建临时目录");
    let path = dir.path().join("bare.opus");

    std::fs::write(&path, page(48_000, &[0u8; 16])).expect("写测试文件");

    assert_eq!(total_frames(&path), Some(48_000));
}

/// 6 声道，Vorbis 的 FL FC FR RL RR LFE 要变成 WAV 的 FL FR FC LFE BL BR。
#[test]
fn six_channels_move_lfe_to_the_fourth_slot() {
    let mut pcm: Vec<f32> = (1..=6).map(|v| v as f32).collect();
    reorder_to_wav_order(&mut pcm, 6);
    assert_eq!(pcm, vec![1.0, 3.0, 2.0, 6.0, 4.0, 5.0]);
}

#[test]
fn eight_channels_move_lfe_to_the_fourth_slot() {
    let mut pcm: Vec<f32> = (1..=8).map(|v| v as f32).collect();
    reorder_to_wav_order(&mut pcm, 8);
    assert_eq!(pcm, vec![1.0, 3.0, 2.0, 8.0, 6.0, 7.0, 4.0, 5.0]);
}

#[test]
fn other_surround_layouts_follow_wave_order() {
    for expected in [
        &[1, 3, 2][..],
        &[1, 2, 3, 4],
        &[1, 3, 2, 4, 5],
        &[1, 3, 2, 7, 6, 4, 5],
    ] {
        let mut pcm: Vec<_> = (1..=expected.len()).map(|i| i as f32).collect();
        reorder_to_wav_order(&mut pcm, expected.len());
        assert!(pcm.into_iter().eq(expected.iter().map(|&v| v as f32)));
    }
}

/// 换序必须逐帧发生，不能把整段当作一条处理。
#[test]
fn reordering_is_per_frame() {
    let mut pcm = vec![
        1.0, 2.0, 3.0, 4.0, 5.0, 6.0, // 第一帧
        7.0, 8.0, 9.0, 10.0, 11.0, 12.0, // 第二帧
    ];
    reorder_to_wav_order(&mut pcm, 6);
    assert_eq!(
        pcm,
        vec![
            1.0, 3.0, 2.0, 6.0, 4.0, 5.0, 7.0, 9.0, 8.0, 12.0, 10.0, 11.0
        ]
    );
}

/// 单声道与立体声两边一致，不该动。
#[test]
fn mono_and_stereo_are_left_alone() {
    let mut stereo = vec![1.0, 2.0, 3.0, 4.0];
    reorder_to_wav_order(&mut stereo, 2);
    assert_eq!(stereo, vec![1.0, 2.0, 3.0, 4.0]);

    let mut mono = vec![1.0, 2.0];
    reorder_to_wav_order(&mut mono, 1);
    assert_eq!(mono, vec![1.0, 2.0]);
}
