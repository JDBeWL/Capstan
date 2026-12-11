use std::cell::RefCell;
use std::collections::HashSet;
use std::path::Path;
use std::rc::Rc;

use capstan_core::TrackId;

use crate::platform::*;

use super::{CoverCache, CoverCacheEvent, CoverKey};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Source {
    Track(TrackId),
    File(TrackId),
}

/// 虚拟列表每次构建时记录其封面来源。同一来源的其他尺寸也可能成为回退图。
#[derive(Clone, Default)]
pub(crate) struct CoverWatch(Rc<RefCell<State>>);

#[derive(Default)]
struct State {
    window: Option<AnyWindowHandle>,
    sources: HashSet<Source>,
    scheduled: bool,
}

impl State {
    fn matches(&self, event: &CoverCacheEvent) -> bool {
        let used = |key| match key {
            CoverKey::Track(id, _) => self.sources.contains(&Source::Track(id)),
            CoverKey::File(id, _) => self.sources.contains(&Source::File(id)),
            CoverKey::Remote(..) => false,
        };
        match event {
            CoverCacheEvent::Ready(key) => used(*key),
            CoverCacheEvent::Evicted(keys) => keys.iter().copied().any(used),
            CoverCacheEvent::Cleared => !self.sources.is_empty(),
        }
    }
}

impl CoverWatch {
    pub(crate) fn begin(&self, window: &Window) {
        let mut state = self.0.borrow_mut();
        state.window = Some(window.window_handle());
        state.sources.clear();
    }

    pub(crate) fn track(&self, id: TrackId) -> Canvas<()> {
        self.visible(Source::Track(id))
    }

    pub(crate) fn file(&self, path: &Path) -> Canvas<()> {
        self.visible(Source::File(TrackId::from_path(path)))
    }

    fn visible(&self, source: Source) -> Canvas<()> {
        let state = Rc::clone(&self.0);
        // 等到预绘制再登记，避免把虚拟列表仅为测量行高而构建的行记为可见。
        canvas(
            move |bounds, window, _| {
                if window.content_mask().bounds.intersects(&bounds) {
                    state.borrow_mut().sources.insert(source);
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .inset_0()
    }

    pub(crate) fn subscribe<T: 'static>(
        &self,
        covers: &Entity<CoverCache>,
        cx: &mut Context<T>,
    ) -> Subscription {
        let state = Rc::clone(&self.0);
        cx.subscribe(covers, move |_, _, event, cx| {
            let window = {
                let mut state = state.borrow_mut();
                if state.scheduled || !state.matches(event) {
                    return;
                }
                let Some(window) = state.window else { return };
                state.scheduled = true;
                window
            };
            let view = cx.weak_entity();
            let pending = Rc::clone(&state);
            if window
                .update(cx, |_, window, _| {
                    window.on_next_frame(move |_, cx| {
                        pending.borrow_mut().scheduled = false;
                        if let Some(view) = view.upgrade() {
                            cx.notify(view.entity_id());
                        }
                    });
                })
                .is_err()
            {
                state.borrow_mut().scheduled = false;
                cx.notify();
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use capstan_core::TrackId;

    use super::{CoverCacheEvent, CoverKey, Source, State};

    #[test]
    fn watches_visible_sources_including_fallback_sizes() {
        let a = TrackId::from_path(Path::new("a.jpg"));
        let b = TrackId::from_path(Path::new("b.jpg"));
        let state = State {
            sources: [Source::File(a), Source::Track(b)].into(),
            ..State::default()
        };
        assert!(state.matches(&CoverCacheEvent::Ready(CoverKey::File(a, 128))));
        assert!(state.matches(&CoverCacheEvent::Ready(CoverKey::File(a, 256))));
        assert!(!state.matches(&CoverCacheEvent::Ready(CoverKey::Track(a, 128))));
        assert!(!state.matches(&CoverCacheEvent::Evicted(vec![CoverKey::File(b, 256)])));
        assert!(state.matches(&CoverCacheEvent::Evicted(vec![CoverKey::Track(b, 64)])));
        assert!(state.matches(&CoverCacheEvent::Cleared));
        assert!(!State::default().matches(&CoverCacheEvent::Cleared));
    }
}
