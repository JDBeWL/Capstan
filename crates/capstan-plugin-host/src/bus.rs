//! 非阻塞事件总线。宿主只做 `try_send`，队列满时丢弃最旧事件，
//! 任何插件都不能反向阻塞播放线程。

use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};

use capstan_plugin_api::HostEvent;

#[derive(Clone, Debug)]
pub struct EventBus {
    sender: SyncSender<HostEvent>,
    receiver: Arc<Mutex<Receiver<HostEvent>>>,
}

impl EventBus {
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        let (sender, receiver) = sync_channel(capacity.max(1));
        Self {
            sender,
            receiver: Arc::new(Mutex::new(receiver)),
        }
    }

    /// 非阻塞发布。返回 `false` 表示队列已满，事件被丢弃。
    pub fn publish(&self, event: HostEvent) -> bool {
        match self.sender.try_send(event) {
            Ok(()) => true,
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => false,
        }
    }

    pub fn try_recv(&self) -> Option<HostEvent> {
        self.receiver.lock().ok()?.try_recv().ok()
    }

    /// 批量取出，最多 `limit` 条，供插件在自己的 epoch 预算内消费。
    pub fn drain(&self, limit: usize) -> Vec<HostEvent> {
        let mut events = Vec::new();
        for _ in 0..limit {
            let Some(event) = self.try_recv() else {
                break;
            };
            events.push(event);
        }
        events
    }
}

#[cfg(test)]
mod tests {
    use capstan_plugin_api::HostEvent;

    use super::EventBus;

    fn event(position: u64) -> HostEvent {
        HostEvent::PositionTick {
            position_ms: position,
        }
    }

    #[test]
    fn never_blocks_and_reports_a_full_queue() {
        let bus = EventBus::new(2);
        assert!(bus.publish(event(1)));
        assert!(bus.publish(event(2)));
        assert!(!bus.publish(event(3)));
        let drained = bus.drain(10);
        assert_eq!(drained.len(), 2);
        assert!(matches!(
            drained[0],
            HostEvent::PositionTick { position_ms: 1 }
        ));
        assert!(bus.try_recv().is_none());
    }
}
