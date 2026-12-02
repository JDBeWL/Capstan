// 不写 `use super::*`，`crate::platform::*` 会把 gpui 的 `test` 过程宏
// 带进来遮蔽内置 `#[test]`，报递归上限。
use super::{greeting, greeting_hint};

#[test]
fn greeting_covers_every_hour_and_switches_at_the_right_one() {
    for hour in 0..24 {
        assert!(
            !greeting(hour).is_empty(),
            "{hour} 点没有问候语，标题会塌成空白的一行"
        );
    }

    assert_eq!(greeting(0), "夜深了");
    assert_eq!(greeting(4), "夜深了");
    assert_eq!(greeting(5), "早上好");
    assert_eq!(greeting(11), "早上好");
    assert_eq!(greeting(12), "下午好");
    assert_eq!(greeting(17), "下午好");
    assert_eq!(greeting(18), "晚上好");
    assert_eq!(greeting(22), "晚上好");
    assert_eq!(greeting(23), "夜深了");
}

#[test]
fn greeting_hint_only_suggests_what_is_actually_possible() {
    assert!(
        greeting_hint(true, false).contains("导入"),
        "空曲库应当引导去导入"
    );
    assert!(greeting_hint(false, false).contains("挑一个开始听"));
    assert!(greeting_hint(false, true).contains("接着上次"));
}
