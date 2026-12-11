use std::rc::Rc;
use std::time::{Duration, Instant};

use super::super::cover_motion::*;
use super::super::layout_head::*;
use super::super::state::{Loaded, MixRamp, map_lyrics_state, same_document};
use super::super::{LINE_BOX_RATIO, TRANSLATION_STEP, WIPE_FEATHER};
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

/// 默认档的基准字号。
const BASE: f32 = 30.0;

mod part1;
mod part2;
