//! 插件熔断器。连续 trap、超时达到阈值后打开，冷却期内直接拒绝调用；
//! 冷却结束后允许一次半开探测，成功即恢复，失败则重新计时。

use std::time::{Duration, Instant};

/// 半开探测租约。调用方没来得及回报结果（例如批量流程中途返回）时，
/// 租约到期后允许下一个调用重新探测，避免熔断器被永久卡在半开状态。
/// 单次插件调用最长 18s，30s 足以覆盖一次完整探测而不让并发调用穿透。
const PROBE_LEASE: Duration = Duration::from_secs(30);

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
    /// 半开探测租约截止时间。冷却结束后只允许一个调用进入探测，
    /// 防止多个线程与 UI 刷新同时穿透到刚恢复的插件形成惊群。
    probe_until: Option<Instant>,
}

impl Watchdog {
    #[must_use]
    pub fn new(config: WatchdogConfig) -> Self {
        Self {
            config,
            failures: 0,
            open_until: None,
            probe_until: None,
        }
    }

    /// 只读判断熔断冷却是否结束（不代表已获得探测许可）。
    #[must_use]
    pub fn allows(&self, now: Instant) -> bool {
        self.open_until.is_none_or(|until| now >= until)
    }

    /// 尝试进入一次半开探测。健康状态直接放行；冷却期内拒绝；
    /// 冷却刚结束时只让第一个调用拿到探测租约，其余调用继续等待。
    #[must_use]
    pub fn try_acquire_probe(&mut self, now: Instant) -> bool {
        let Some(open_until) = self.open_until else {
            return true;
        };
        if now < open_until {
            return false;
        }
        if self.probe_until.is_some_and(|until| now < until) {
            return false;
        }
        self.probe_until = Some(now + PROBE_LEASE);
        true
    }

    /// 探测拿到的是业务错误（不计入熔断）时提前释放租约，别让其他调用白等 30s。
    pub fn release_probe(&mut self) {
        self.probe_until = None;
    }

    /// 记录一次失败，返回熔断器是否已打开。
    pub fn record_failure(&mut self, now: Instant) -> bool {
        self.failures = self.failures.saturating_add(1);
        self.probe_until = None;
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
        self.probe_until = None;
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

    #[test]
    fn admits_only_one_half_open_probe_after_cooldown() {
        let base = Instant::now();
        let mut watchdog = Watchdog::new(WatchdogConfig {
            failure_threshold: 1,
            cooldown: Duration::from_secs(10),
        });
        assert!(watchdog.record_failure(base));
        let after_cooldown = base + Duration::from_secs(10);

        assert!(
            !watchdog.try_acquire_probe(base + Duration::from_secs(9)),
            "冷却期内必须拒绝"
        );
        assert!(
            watchdog.try_acquire_probe(after_cooldown),
            "首个调用可进入探测"
        );
        assert!(
            !watchdog.try_acquire_probe(after_cooldown),
            "冷却到期后只允许一个调用进入探测，避免惊群"
        );

        watchdog.record_success();
        assert!(
            watchdog.try_acquire_probe(after_cooldown),
            "恢复健康后应恢复正常放行"
        );
    }

    #[test]
    fn probe_lease_expires_so_a_lost_probe_cannot_block_forever() {
        let base = Instant::now();
        let mut watchdog = Watchdog::new(WatchdogConfig {
            failure_threshold: 1,
            cooldown: Duration::from_secs(1),
        });
        assert!(watchdog.record_failure(base));
        let after_cooldown = base + Duration::from_secs(1);
        assert!(watchdog.try_acquire_probe(after_cooldown));
        assert!(
            !watchdog.try_acquire_probe(after_cooldown + Duration::from_secs(29)),
            "租约内仍视为探测中"
        );
        assert!(
            watchdog.try_acquire_probe(after_cooldown + Duration::from_secs(30)),
            "租约到期后必须允许新的探测，避免半开锁永久占用"
        );
    }
}
