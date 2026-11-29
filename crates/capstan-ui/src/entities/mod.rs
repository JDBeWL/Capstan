//! 实体层，应用状态的宿主。

pub mod analysis;
pub mod filter;
mod library;
mod playback;

pub use analysis::{AnalysisEntity, AnalysisEvent, AnalysisPriority};
pub use capstan_audio::PlaybackState;
pub use library::{
    CollectionSummary, DAILY_LIMIT, DAILY_NAME, FAVORITES_NAME, LibraryEntity, LibraryEvent,
    RepeatState, ScanProgress, Scope, ScopeKind, Step, searching, today_badge, today_label,
};
pub use playback::{MIX_TITLE_HANDOFF, PlaybackEntity, PlaybackEvent};
