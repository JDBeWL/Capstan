//! sRGB 颜色与 WCAG 对比度。主题层不接触 GPUI，颜色只以 8 位通道保存。

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// 8 位 sRGB + alpha。alpha 用于荧光笔、遮罩、条纹等本来就带透明度的槽位。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rgba8 {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba8 {
    pub const TRANSPARENT: Self = Self::new(0, 0, 0, 0);
    pub const BLACK: Self = Self::new(0, 0, 0, 255);
    pub const WHITE: Self = Self::new(255, 255, 255, 255);

    #[must_use]
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// 不透明颜色。
    #[must_use]
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self::new(r, g, b, 255)
    }

    #[must_use]
    pub const fn from_rgb24(value: u32) -> Self {
        Self::rgb(
            ((value >> 16) & 0xff) as u8,
            ((value >> 8) & 0xff) as u8,
            (value & 0xff) as u8,
        )
    }

    #[must_use]
    pub const fn with_alpha(self, alpha: u8) -> Self {
        Self { a: alpha, ..self }
    }

    /// 支持 `#RGB`、`#RRGGBB`、`#RRGGBBAA`，井号可省略。
    pub fn parse(raw: &str) -> Result<Self, ColorError> {
        let text = raw.trim();
        let text = text.strip_prefix('#').unwrap_or(text);
        if text.is_empty() {
            return Err(ColorError::Empty);
        }
        if !text.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ColorError::BadHex(raw.to_owned()));
        }
        let expand = |byte: u8| -> u8 {
            let nibble = if byte.is_ascii_digit() {
                byte - b'0'
            } else {
                (byte | 0x20) - b'a' + 10
            };
            nibble * 17
        };
        match text.len() {
            3 => {
                let bytes = text.as_bytes();
                Ok(Self::rgb(
                    expand(bytes[0]),
                    expand(bytes[1]),
                    expand(bytes[2]),
                ))
            }
            6 | 8 => {
                let channel = |index: usize| -> u8 {
                    let pair = &text[index..index + 2];
                    u8::from_str_radix(pair, 16).unwrap_or(0)
                };
                let alpha = if text.len() == 8 { channel(6) } else { 255 };
                Ok(Self::new(channel(0), channel(2), channel(4), alpha))
            }
            _ => Err(ColorError::BadLength(text.len())),
        }
    }

    /// 规范小写十六进制；不透明省略 alpha。
    #[must_use]
    pub fn to_hex(self) -> String {
        if self.a == 255 {
            format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
        } else {
            format!("#{:02x}{:02x}{:02x}{:02x}", self.r, self.g, self.b, self.a)
        }
    }

    #[must_use]
    pub fn alpha_f32(self) -> f32 {
        f32::from(self.a) / 255.0
    }

    /// source-over 合成，结果不透明。底图必须是已压平的表面。
    #[must_use]
    pub fn composite_over(self, base: Self) -> Self {
        let alpha = self.alpha_f32();
        let blend = |fg: u8, bg: u8| -> u8 {
            (f32::from(fg).mul_add(alpha, f32::from(bg) * (1.0 - alpha))).round() as u8
        };
        Self::rgb(
            blend(self.r, base.r),
            blend(self.g, base.g),
            blend(self.b, base.b),
        )
    }

    /// WCAG 2.1 相对亮度。alpha 不参与，调用方应先合成。
    #[must_use]
    pub fn relative_luminance(self) -> f32 {
        fn linear(channel: u8) -> f32 {
            let value = f32::from(channel) / 255.0;
            if value <= 0.040_45 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126f32.mul_add(
            linear(self.r),
            0.7152f32.mul_add(linear(self.g), 0.0722 * linear(self.b)),
        )
    }

    /// 两个已压平颜色的对比度，1.0 ~ 21.0。
    #[must_use]
    pub fn contrast_ratio(self, other: Self) -> f32 {
        let (a, b) = (self.relative_luminance(), other.relative_luminance());
        let (hi, lo) = if a > b { (a, b) } else { (b, a) };
        (hi + 0.05) / (lo + 0.05)
    }

    /// 半透明前景压在底图上的对比度。
    #[must_use]
    pub fn contrast_on(self, base: Self) -> f32 {
        self.composite_over(base).contrast_ratio(base)
    }

    /// sRGB 空间线性插值。主题派生只用它算边框这类不参与无障碍断言的中间色。
    #[must_use]
    pub fn mix(self, other: Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        let lerp = |a: u8, b: u8| -> u8 {
            (f32::from(a).mul_add(1.0 - t, f32::from(b) * t)).round() as u8
        };
        Self::new(
            lerp(self.r, other.r),
            lerp(self.g, other.g),
            lerp(self.b, other.b),
            lerp(self.a, other.a),
        )
    }

    #[must_use]
    pub fn is_pure_black(self) -> bool {
        self.r == 0 && self.g == 0 && self.b == 0
    }
}

impl fmt::Display for Rgba8 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl Serialize for Rgba8 {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for Rgba8 {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// 颜色解析失败。
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ColorError {
    #[error("颜色为空")]
    Empty,
    #[error("颜色 {0:?} 含非十六进制字符")]
    BadHex(String),
    #[error("颜色长度 {0} 不合法，只支持 #RGB / #RRGGBB / #RRGGBBAA")]
    BadLength(usize),
}

#[cfg(test)]
mod tests {
    use super::Rgba8;

    #[test]
    fn parses_every_supported_form() {
        assert_eq!(Rgba8::parse("#fff").expect("短写"), Rgba8::WHITE);
        assert_eq!(
            Rgba8::parse("335EEA").expect("无井号"),
            Rgba8::rgb(0x33, 0x5e, 0xea)
        );
        assert_eq!(
            Rgba8::parse("#FFFA008C").expect("带 alpha"),
            Rgba8::new(0xff, 0xfa, 0x00, 0x8c)
        );
    }

    #[test]
    fn hex_round_trips_and_omits_opaque_alpha() {
        for raw in ["#fff", "#335eea", "#fff8004d"] {
            let color = Rgba8::parse(raw).expect("合法");
            let round = Rgba8::parse(&color.to_hex()).expect("回读");
            assert_eq!(color, round);
        }
        assert_eq!(Rgba8::WHITE.to_hex(), "#ffffff");
        assert_eq!(Rgba8::new(1, 2, 3, 4).to_hex(), "#01020304");
    }

    #[test]
    fn rejects_bad_colors() {
        for raw in ["", "#12", "#12345", "#gggggg", "#1234567"] {
            assert!(Rgba8::parse(raw).is_err(), "应拒绝 {raw:?}");
        }
    }

    #[test]
    fn contrast_endpoints_and_compositing_are_sane() {
        assert!((Rgba8::WHITE.contrast_ratio(Rgba8::BLACK) - 21.0).abs() < 0.01);
        assert!((Rgba8::WHITE.contrast_ratio(Rgba8::WHITE) - 1.0).abs() < 0.001);
        let half_black = Rgba8::new(0, 0, 0, 128);
        let over_white = half_black.composite_over(Rgba8::WHITE);
        assert_eq!(over_white.a, 255);
        assert!(over_white.r < 140 && over_white.r > 120);
    }

    #[test]
    fn mix_walks_between_two_colors() {
        let mixed = Rgba8::BLACK.mix(Rgba8::WHITE, 0.5);
        assert!((127..=128).contains(&mixed.r), "中点为灰：{mixed}");
        assert_eq!(Rgba8::BLACK.mix(Rgba8::WHITE, 0.0), Rgba8::BLACK);
        assert_eq!(Rgba8::BLACK.mix(Rgba8::WHITE, 1.0), Rgba8::WHITE);
    }
}
