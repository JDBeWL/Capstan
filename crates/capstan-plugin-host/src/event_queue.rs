//! 宿主生命周期事件的有界串行派发队列。
//!
//! UI 线程只负责把事件放进队列，真正调用 WASM 的 `deliver_event` 由单独线程顺序执行。
//! 队列满时丢弃最新事件，绝不反向阻塞 UI，也不会像逐事件 `spawn` 那样打乱顺序。

use std::sync::Arc;
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::thread::JoinHandle;

use crate::runtime::PluginHostManager;

/// 256 条足以覆盖播放/曲库的突发通知；慢插件最多让队列短暂堆积。
const EVENT_QUEUE_CAPACITY: usize = 256;

#[derive(Debug)]
struct QueuedEvent {
    kind: String,
    payload: String,
}

/// 有界事件派发器。持有它才能保持后台线程存活；丢弃后队列关闭，工作线程退出。
#[derive(Debug)]
pub struct EventDispatcher {
    tx: SyncSender<QueuedEvent>,
    _worker: Option<JoinHandle<()>>,
}

impl EventDispatcher {
    /// 为插件宿主创建串行派发器。
    #[must_use]
    pub fn new(host: Arc<PluginHostManager>) -> Self {
        Self::from_handler(EVENT_QUEUE_CAPACITY, move |kind, payload| {
            host.dispatch_event(kind, payload);
        })
    }

    /// 投递一条事件。返回 `false` 表示队列已满或工作线程已退出，事件被丢弃。
    #[must_use]
    pub fn publish(&self, kind: impl Into<String>, payload: impl Into<String>) -> bool {
        let event = QueuedEvent {
            kind: kind.into(),
            payload: payload.into(),
        };
        match self.tx.try_send(event) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) => {
                log::warn!("插件事件队列已满，丢弃最新事件");
                false
            }
            Err(TrySendError::Disconnected(_)) => false,
        }
    }

    fn from_handler(capacity: usize, handler: impl Fn(&str, &str) + Send + 'static) -> Self {
        let (tx, rx) = sync_channel::<QueuedEvent>(capacity.max(1));
        let worker = std::thread::Builder::new()
            .name("capstan-plugin-events".to_owned())
            .spawn(move || {
                while let Ok(event) = rx.recv() {
                    handler(&event.kind, &event.payload);
                }
            });
        let worker = match worker {
            Ok(worker) => Some(worker),
            Err(error) => {
                log::warn!("启动插件事件派发线程失败：{error}");
                None
            }
        };
        Self {
            tx,
            _worker: worker,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Receiver, channel};
    use std::time::Duration;

    use super::EventDispatcher;

    #[test]
    fn events_are_dispatched_in_fifo_order() {
        let (seen_tx, seen_rx): (_, Receiver<String>) = channel();
        let dispatcher = EventDispatcher::from_handler(8, move |kind, payload| {
            seen_tx
                .send(format!("{kind}:{payload}"))
                .expect("测试接收端仍在");
        });

        assert!(dispatcher.publish("one", "1"));
        assert!(dispatcher.publish("two", "2"));
        assert!(dispatcher.publish("three", "3"));

        assert_eq!(
            seen_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("第一条"),
            "one:1"
        );
        assert_eq!(
            seen_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("第二条"),
            "two:2"
        );
        assert_eq!(
            seen_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("第三条"),
            "three:3"
        );
    }
}
