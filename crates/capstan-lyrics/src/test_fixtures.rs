use base64::Engine;
use flate2::Compression;
use flate2::write::ZlibEncoder;
use serde_json::Value;
use std::io::Write;

pub(crate) const QRC_SAMPLE: &str = "61EA2D770702AE2B2B52DA9EDDEC07BB35F01431C529E8AE46B70CD635C127867\
                                      E1AB832ABFF18CF7AABF1313EF7EF537021F03A5E957206";

pub(crate) const YRC_SAMPLE: &str = "{\"t\":0,\"c\":[{\"tx\":\"作词: \"},{\"tx\":\"Test\"}]}\n\
    [1000,2000](1000,500,0)Hello(1500,500,0) world\n\
    [4000,1000](4000,500,0)Next(4500,500,0) line";

pub(crate) const KRC_BODY: &str = "[id:$test]\n[1000,2000]<0,500,0>Hello<500,1500,0> world\n\
    [4000,1000]<0,500,0>Next<500,500,0> line";

pub(crate) const LRC_SAMPLE: &str = "[00:01.00]Hello world\n[00:04.00]Next line";
pub(crate) const TLYRIC_SAMPLE: &str = "[00:01.04]你好世界\n[00:04.07]下一行";
pub(crate) const ROMALRC_SAMPLE: &str = "[00:01.00]hello world\n[00:04.00]next line";

pub(crate) fn samples() -> Value {
    serde_json::from_str(include_str!("../tests/provider_samples.json")).unwrap()
}

pub(crate) fn encode_krc(body: &str) -> String {
    const KEY: [u8; 16] = [
        0x40, 0x47, 0x61, 0x77, 0x5e, 0x32, 0x74, 0x47, 0x51, 0x36, 0x31, 0x2d, 0xce, 0xd2, 0x6e,
        0x69,
    ];
    let mut plain = b"\xEF\xBB\xBF".to_vec();
    plain.extend_from_slice(body.as_bytes());
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&plain).unwrap();
    let compressed = encoder.finish().unwrap();
    let mut encrypted = b"krc1".to_vec();
    encrypted.extend(
        compressed
            .iter()
            .zip(KEY.iter().cycle())
            .map(|(byte, key)| byte ^ key),
    );
    base64::engine::general_purpose::STANDARD.encode(encrypted)
}

pub(crate) fn encode_lrc(body: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(body.as_bytes())
}
