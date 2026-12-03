//! 插件熔断器。连续 trap/超时达到阈值后打开，冷却期内直接拒绝调用；
//! 冷却结束后允许一次半开探测，成功即恢复，失败则重新计时。

use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct WatchdogConfig {
    pub failure_threshold: u32,
    pub cooldown: Duration,
}

impl Default for WatchdogConfig {
    fn default() -> Self {
        Self {
            failure_threshold: 3,
            cooldown: Duration::from_secs(30),
        }
    }
}

#[derive(Debug)]
pub struct Watchdog {
    config: WatchdogConfig,
    failures: u32,
    open_until: Option<Instant>,
}

impl Watchdog {
    #[must_use]
    pub fn new(config: WatchdogConfig) -> Self {
        Self {
            config,
            failures: 0,
            open_until: None,
        }
    }

    #[must_use]
    pub fn allows(&self, now: Instant) -> bool {
        self.open_until.is_none_or(|until| now >= until)
    }

    /// 记录一次失败，返回熔断器是否已打开。
    pub fn record_failure(&mut self, now: Instant) -> bool {
        self.failures = self.failures.saturating_add(1);
        if self.failures >= self.config.failure_threshold {
            self.open_until = Some(now + self.config.cooldown);
            true
        } else {
            false
        }
    }

    pub fn record_success(&mut self) {
        self.failures = 0;
        self.open_until = None;
    }

    #[must_use]
    pub fn failures(&self) -> u32 {
        self.failures
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{Watchdog, WatchdogConfig};

    #[test]
    fn opens_after_threshold_and_recovers_after_cooldown() {
        let base = Instant::now();
        let mut watchdog = Watchdog::new(WatchdogConfig {
            failure_threshold: 2,
            cooldown: Duration::from_secs(10),
        });
        assert!(!watchdog.record_failure(base));
        assert!(watchdog.record_failure(base));
        assert!(!watchdog.allows(base + Duration::from_secs(9)));
        assert!(watchdog.allows(base + Duration::from_secs(10)));

        watchdog.record_success();
        assert_eq!(watchdog.failures(), 0);
        assert!(watchdog.allows(base));
    }
}
