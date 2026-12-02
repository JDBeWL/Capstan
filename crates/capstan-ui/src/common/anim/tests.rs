use super::CoverSwap;

#[test]
fn 切歌推进曲目序号并记住方向() {
    let mut swap = CoverSwap::new();
    let before = swap.track_seq();
    swap.on_track(-1, None);
    assert_eq!(swap.track_seq(), before + 1);
    assert_eq!(swap.dir(), -1);
}

#[test]
fn 封面就绪后重复渲染不再重开淡入() {
    let mut swap = CoverSwap::new();
    swap.on_track(1, None);
    let key = swap.fade_seq();
    swap.mark_ready(240);
    assert_eq!(swap.fade_seq(), key + 1);
    swap.mark_ready(240);
    assert_eq!(swap.fade_seq(), key + 1);
}

#[test]
fn 骨架期间不启动释放计时() {
    let mut swap = CoverSwap::new();
    swap.on_track(1, None);
    assert!(swap.underlay(false, 0).is_none());
    assert!(swap.release_at.is_none());
}

/// 胶囊的显隐是系数，不是动画：混音中恒为 1，收尾只往下走，窗口过后彻底归零。
#[test]
fn 混音胶囊的余辉只减不增() {
    let mut presence = super::MixPresence::new();
    assert_eq!(presence.level(true, 200), 1.0);
    assert_eq!(presence.level(true, 200), 1.0, "混音中不该有半亮的时候");

    let first = presence.level(false, 200);
    assert!(first > 0.9, "刚停下时还在亮着，实际 {first}");
    let second = presence.level(false, 200);
    assert!(second <= first, "余辉只能衰减，不能回弹");

    std::thread::sleep(std::time::Duration::from_millis(210));
    assert_eq!(presence.level(false, 200), 0.0, "窗口过后必须归零");
    assert!(!presence.visible(false, 200));
}
