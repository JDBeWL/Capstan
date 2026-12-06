//! 非 Windows 平台的独占后端空实现。
//! 独占输出依赖 WASAPI，其他平台没有等价且稳定的事务式接口；显式返回不支持，
//! 让上层按既有逻辑回退到共享后端，而不是在编译期把整个应用排除在外。

use crate::error::{ExclusiveError, Result};

/// 独占输出后端占位。`open` 永不成功，仅用于保持跨平台装配代码一致。
pub struct ExclusiveBackend;

impl ExclusiveBackend {
    /// 非 Windows 平台没有 WASAPI，直接返回 [`ExclusiveError::Unsupported`]。
    pub fn open(_device_id: Option<&str>) -> Result<Self> {
        Err(ExclusiveError::Unsupported(
            "WASAPI 独占输出仅在 Windows 上可用".to_owned(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::ExclusiveBackend;
    use crate::ExclusiveError;

    #[test]
    fn the_non_windows_backend_fails_closed() {
        assert!(matches!(
            ExclusiveBackend::open(None),
            Err(ExclusiveError::Unsupported(_))
        ));
    }
}
