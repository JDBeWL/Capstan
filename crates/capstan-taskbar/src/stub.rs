//! 非 Windows 平台下任务栏集成整体不可用。

use crate::{Art, Availability, Labels, TaskbarAction};

pub struct Taskbar;

impl Taskbar {
    pub fn attach(_hwnd: isize, _labels: Labels) -> Option<Self> {
        None
    }

    pub fn prepare_minimize(_hwnd: isize) {}

    pub fn actions(&self) -> async_channel::Receiver<TaskbarAction> {
        async_channel::unbounded().1
    }

    pub fn set_art(&self, _art: Option<Art>) {}

    pub fn set_shared_art(&self, _art: Option<std::sync::Arc<Art>>) {}

    pub fn set_track(&self, _title: &str, _enabled: bool) {}

    pub fn set_controls(&self, _availability: Availability, _playing: bool, _liked: bool) {}

    pub fn set_playing(&self, _playing: bool) {}

    pub fn set_liked(&self, _liked: bool) {}
}
