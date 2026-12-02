use std::rc::Rc;
use std::time::{Duration, Instant};

use super::super::cover_motion::*;
use super::super::layout_head::*;
use super::super::state::{Loaded, MixRamp, map_lyrics_state, same_document};
use super::super::{LINE_BOX_RATIO, PILL_PAD_Y, ROW_GAP, TRANSLATION_STEP, WIPE_FEATHER};
use crate::entities::{LyricOrigin, LyricsState, ResolvedLyrics};
use crate::settings::LyricSize;
use crate::theme;
use capstan_core::{LyricLine, LyricWord};
use capstan_lyrics::{LyricDocument, SourceFormat};
use std::sync::Arc;

const H: f32 = 60.0;
const T: f32 = 24.0;

fn line(text: &str, translation: Option<&str>, words: usize) -> LyricLine {
    LyricLine {
        start: Duration::ZERO,
        end: Duration::from_secs(4),
        text: text.to_owned(),
        translation: translation.map(str::to_owned),
        romaji: None,
        words: (0..words)
            .map(|index| LyricWord {
                start: Duration::from_millis(index as u64 * 200),
                end: Duration::from_millis(index as u64 * 200 + 200),
                text: "字".to_owned(),
            })
            .collect(),
    }
}

/// 覆盖最大字号档的宽预算。
const WIDE: f32 = 1500.0;
/// 最小窗口预算，对应 560 px 窗宽与图标侧栏。
const NARROW: f32 = 150.0;
/// 默认档的基准字号。
const BASE: f32 = 30.0;

mod part1;
mod part2;
