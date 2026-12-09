//! 压缩载荷的限量解压。
//!
//! `lyrics_helper::decrypt_qrc` 与 `decrypt_krc` 内部直接 `read_to_end`，对恶意 zlib
//! 炸弹没有输出上限，几百 KiB 的密文可以膨胀到上百 MiB。调用解密前先用这里做一次
//! 限量解压校验，超限立即返回错误，避免把整段解压结果读进内存。

use std::io::Read;

use crate::LyricsError;

/// 解密后歌词正文的上限。歌词（含逐字、翻译、罗马音）正常远小于这个值。
pub(crate) const MAX_DECOMPRESSED_LYRICS_BYTES: usize = 16 * 1024 * 1024;

/// 对 zlib 压缩数据做限量解压，解压结果超过 `limit` 时返回错误。
///
/// 多读 1 字节用于判断是否越界，恰好等于上限时仍视为合法。
pub(crate) fn zlib_decompress_limited(
    compressed: &[u8],
    limit: usize,
) -> Result<Vec<u8>, LyricsError> {
    let mut decoder = flate2::read::ZlibDecoder::new(compressed);
    let mut output = Vec::new();
    decoder
        .by_ref()
        .take(limit as u64 + 1)
        .read_to_end(&mut output)
        .map_err(|error| LyricsError::InvalidPayload(format!("invalid zlib payload: {error}")))?;
    if output.len() > limit {
        return Err(LyricsError::InvalidPayload(
            "lyrics payload expands beyond the decompressed size limit".into(),
        ));
    }
    Ok(output)
}

/// 解开 QRC 载荷，依次去除空白、十六进制解码、3DES 解密、限量 zlib 解压与 UTF-8 解码。
///
/// 与 `lyrics_helper::decrypt_qrc` 的密文格式一致，但解压阶段带输出上限，
/// 恶意高压缩比载荷不会先被 `read_to_end` 膨胀进内存。
pub(crate) fn qrc_decrypt_limited(raw: &str) -> Result<String, LyricsError> {
    let hex: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
    let encrypted = hex_to_bytes(&hex)?;
    if encrypted.is_empty() {
        return Err(LyricsError::InvalidPayload("empty QRC payload".into()));
    }
    let compressed = crate::qrc_des::decrypt_to_compressed(&encrypted);
    let mut plain = zlib_decompress_limited(&compressed, MAX_DECOMPRESSED_LYRICS_BYTES)?;
    if plain.starts_with(b"\xEF\xBB\xBF") {
        plain.drain(..3);
    }
    String::from_utf8(plain)
        .map_err(|_| LyricsError::InvalidPayload("QRC payload is not valid UTF-8".into()))
}

fn hex_to_bytes(hex: &str) -> Result<Vec<u8>, LyricsError> {
    let (pairs, remainder) = hex.as_bytes().as_chunks::<2>();
    if !remainder.is_empty() {
        return Err(LyricsError::InvalidPayload(
            "QRC payload is not valid hex".into(),
        ));
    }
    pairs
        .iter()
        .map(|&[high, low]| {
            let high = char::from(high).to_digit(16)?;
            let low = char::from(low).to_digit(16)?;
            u8::try_from(high * 16 + low).ok()
        })
        .collect::<Option<Vec<u8>>>()
        .ok_or_else(|| LyricsError::InvalidPayload("QRC payload is not valid hex".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::io::Write;

    fn zlib(data: &[u8]) -> Vec<u8> {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(data).expect("write zlib fixture");
        encoder.finish().expect("finish zlib fixture")
    }

    #[test]
    fn small_payload_within_limit_is_returned() {
        let payload = zlib(b"hello lyrics");
        let output = zlib_decompress_limited(&payload, 1024).expect("小载荷应通过");
        assert_eq!(output, b"hello lyrics");
    }

    #[test]
    fn exactly_the_limit_is_still_accepted() {
        let payload = zlib(&vec![b'a'; 4096]);
        let output = zlib_decompress_limited(&payload, 4096).expect("恰好等于上限应通过");
        assert_eq!(output.len(), 4096);
    }

    #[test]
    fn high_ratio_payload_is_rejected_before_fully_expanding() {
        // 4 MiB 全零压缩后只有几十字节，是最典型的解压炸弹形态。
        let payload = zlib(&vec![0u8; 4 * 1024 * 1024]);
        let error = zlib_decompress_limited(&payload, 1024).expect_err("超限必须拒绝");
        assert!(matches!(error, LyricsError::InvalidPayload(_)));
    }

    /// 与上游 helper 逐字节一致，确保受限实现没有改变 QRC 解密语义。
    #[test]
    fn qrc_limited_decrypt_matches_helper() {
        const SAMPLE: &str = "61EA2D770702AE2B2B52DA9EDDEC07BB35F01431C529E8AE46B70CD635C127867\
E1AB832ABFF18CF7AABF1313EF7EF537021F03A5E957206";
        let expected = lyrics_helper::decrypt_qrc(SAMPLE).expect("helper 应能解开样例");
        assert_eq!(
            qrc_decrypt_limited(SAMPLE).expect("受限实现应能解开样例"),
            expected
        );
    }
}
