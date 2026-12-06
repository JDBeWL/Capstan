//! 实体层，应用状态的宿主。

pub mod analysis;
pub mod browse;
mod catalog;
pub mod filter;
mod library;
pub mod lyrics;
mod playback;
mod queue;
pub mod settings;
pub mod user_data;

pub use analysis::{AnalysisEntity, AnalysisEvent, AnalysisPriority};
pub use browse::{BrowseEntity, BrowseEvent};
pub use capstan_audio::PlaybackState;
pub use catalog::{CatalogEntity, CatalogEvent};
pub use library::{
    CollectionSummary, DAILY_LIMIT, DAILY_NAME, FAVORITES_NAME, LibraryEntity, LibraryEvent,
    RepeatState, ScanProgress, Scope, ScopeKind, Step, searching, today_badge, today_label,
};
pub use lyrics::{
    LyricOrigin, LyricsEntity, LyricsEvent, LyricsState, ResolvedLyrics, error_message,
};
pub use playback::{MIX_TITLE_HANDOFF, PlaybackEntity, PlaybackEvent};
pub use queue::{QueueEntity, QueueEvent};
pub use settings::SettingsEntity;
pub use user_data::{UserDataEntity, UserDataEvent};
