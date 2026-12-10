//! 左键展开的下拉菜单触发器。`ContextMenuExt::context_menu` 只响应右键，
//! 而 `DropdownMenu` 又要求触发器实现 `Selectable`。

use std::rc::Rc;

use capstan_core::{Track, TrackId, UNKNOWN_ALBUM, UNKNOWN_ARTIST};

use crate::entities::LibraryEntity;
use crate::platform::*;
use crate::theme;

pub struct MenuTrigger {
    element: Stateful<Div>,
    /// 菜单是否正开着，由库里的 `Popover` 通过 [`Selectable::open`] 写入。
    open: bool,
}

impl MenuTrigger {
    pub fn new(element: Stateful<Div>) -> Self {
        Self {
            element,
            open: false,
        }
    }
}

impl Styled for MenuTrigger {
    fn style(&mut self) -> &mut StyleRefinement {
        self.element.style()
    }
}

impl InteractiveElement for MenuTrigger {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.element.interactivity()
    }
}

impl Selectable for MenuTrigger {
    fn selected(mut self, selected: bool) -> Self {
        // `Selectable::open` 的默认实现转发到 `selected`，接一次就够。
        self.open = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.open
    }
}

impl IntoElement for MenuTrigger {
    type Element = <Stateful<Div> as IntoElement>::Element;

    fn into_element(self) -> Self::Element {
        let mut element = self.element;
        if self.open {
            if theme::is_textured() {
                element = element.opacity(0.85);
            } else {
                element = element.bg(theme::elevated()).text_color(theme::text());
            }
        }
        element.into_element()
    }
}

impl DropdownMenu for MenuTrigger {}

/// 左键点击展开的菜单。`anchor` 决定弹出边；贴区域右缘的入口用右对齐，避免菜单探出窗口。
pub fn dropdown(
    trigger: Stateful<Div>,
    anchor: Anchor,
    build: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
) -> AnyElement {
    MenuTrigger::new(trigger)
        .dropdown_menu_with_anchor(anchor, build)
        .into_any_element()
}

/// 菜单项文字的最宽值。专辑名与艺术家名可以长到几百像素，而 `PopupMenu` 的容器只有
/// `max_w`、不裁横向溢出，所以宽度必须在文字这一层收。
const LABEL_MAX_W: f32 = 320.0;

/// 一条文字可能很长的菜单项。限最宽 + 省略号，不是固定宽。
/// 不加 tooltip。`.tooltip()` 要求元素有 id，而重名歌单与专辑会让两项撞同一个 id。
pub fn long_item(text: impl Into<SharedString>) -> PopupMenuItem {
    long_item_marked(text, false)
}

/// 带选中标记的长条目。标记是挂在内容左缘外侧的一根细竖条，绝对定位不占布局，
/// 所以同一份菜单里带标记与不带标记的条目标签左缘仍然对齐。
pub fn long_item_marked(text: impl Into<SharedString>, marked: bool) -> PopupMenuItem {
    let text = text.into();
    PopupMenuItem::element(move |_window, _cx| {
        div()
            .relative()
            .max_w(px(LABEL_MAX_W))
            .when(marked, |el| el.child(crate::common::mark::menu()))
            .child(div().truncate().child(text.clone()))
    })
}

/// 多人字段只给第一位一个入口，菜单文案要把「还有别人」写进名字。
pub fn artist_menu_label(first: &str, total: usize) -> String {
    if total > 1 {
        format!("查看艺术家 {first} 等 {total} 人")
    } else {
        format!("查看艺术家 {first}")
    }
}

/// 「进入专辑与艺术家之前」的副作用。
type BeforeLeave = Rc<dyn Fn(&mut App)>;
type AfterRemove = Rc<dyn Fn(Track, usize, &mut App)>;
/// 接管「从曲库移除」，返回 `true` 表示由宿主自行处理（例如先播放退出动画）。
type OnRemove = Rc<dyn Fn(TrackId, &mut App) -> bool>;
/// 「打开这个分组」的落点。
type OnOpen = Rc<dyn Fn(&mut App)>;
/// 「从这一首开始播」的落点。
type OnPlay = Rc<dyn Fn(TrackId, &mut App)>;
/// 按曲目来源跳转到对应专辑或艺术家详情页的钩子。
type OnOpenNamed = Rc<dyn Fn(String, &mut App)>;

/// 菜单动作在宿主侧引起的副作用。曲库行要进专辑或艺术家页前记住滚动落点、移除后播一行动画；
/// 队列行与搜索结果行用 [`TrackMenuHooks::none`]。
#[derive(Clone, Default)]
pub struct TrackMenuHooks {
    play: Option<OnPlay>,
    before_leave: Option<BeforeLeave>,
    after_remove: Option<AfterRemove>,
    remove: Option<OnRemove>,
    open_album: Option<OnOpenNamed>,
    open_artist: Option<OnOpenNamed>,
    /// 队列行的菜单。最后一项换成「从队列移除」，只动队列不动曲库。
    in_queue: bool,
}

impl TrackMenuHooks {
    /// 没有额外副作用，搜索结果行的用法。
    pub fn none() -> Self {
        Self::default()
    }

    /// 替换「播放」的落点，默认采用列表规则，见 [`track_context_menu`]。
    /// 队列行必须换。走 `activate_in_view` 会把队列重设成曲库顺序，随机模式立即失效。
    pub fn play(mut self, hook: impl Fn(TrackId, &mut App) + 'static) -> Self {
        self.play = Some(Rc::new(hook));
        self
    }

    /// 进专辑与艺术家页之前触发。曲库行用它记下落点，否则返回时列表跳回开头。
    pub fn before_leave(mut self, hook: impl Fn(&mut App) + 'static) -> Self {
        self.before_leave = Some(Rc::new(hook));
        self
    }

    /// 从曲库移除之后触发，参数是被移除的曲目与它原来的位置。曲库行用它播移除动画。
    pub fn after_remove(mut self, hook: impl Fn(Track, usize, &mut App) + 'static) -> Self {
        self.after_remove = Some(Rc::new(hook));
        self
    }

    /// 接管移除动作。曲库行先播放删除动画；返回 `false` 时立即移除。
    pub fn remove(mut self, hook: impl Fn(TrackId, &mut App) -> bool + 'static) -> Self {
        self.remove = Some(Rc::new(hook));
        self
    }

    /// 队列行的菜单。最后一项从「从曲库移除」换成「从队列移除」，只动队列不动曲库。
    pub fn in_queue(mut self) -> Self {
        self.in_queue = true;
        self
    }

    /// 接管「查看专辑」动作，供包含流媒体曲目的播放队列把跳转定向到对应插件详情页。
    pub fn open_album(mut self, hook: impl Fn(String, &mut App) + 'static) -> Self {
        self.open_album = Some(Rc::new(hook));
        self
    }

    /// 接管「查看艺术家」动作，供包含流媒体曲目的播放队列把跳转定向到对应插件详情页。
    pub fn open_artist(mut self, hook: impl Fn(String, &mut App) + 'static) -> Self {
        self.open_artist = Some(Rc::new(hook));
        self
    }

    fn remove_track(&self, id: TrackId, cx: &mut App) -> bool {
        self.remove.as_ref().is_some_and(|hook| hook(id, cx))
    }

    fn leaving(&self, cx: &mut App) {
        if let Some(hook) = &self.before_leave {
            hook(cx);
        }
    }

    fn removed(&self, track: Track, at: usize, cx: &mut App) {
        if let Some(hook) = &self.after_remove {
            hook(track, at, cx);
        }
    }
}

/// 一首曲目的右键菜单。「加入歌单」的勾选态就是成员关系。勾着的再点一次是移出，不另设「从歌单移除」。
pub fn track_context_menu(
    library: Entity<LibraryEntity>,
    track_id: TrackId,
    hooks: TrackMenuHooks,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    move |menu, _window, cx| {
        let mut menu = menu;

        // 专辑与艺术家名拖到「菜单真的被打开」这一刻才取，避免每行每次重绘都克隆两个 String。
        let (album, album_artist, artist) = {
            let read = library.read(cx);
            let track = read.playlist().by_id(track_id);
            (
                track.and_then(|track| track.album.clone()),
                track.and_then(|track| track.album_artist.clone()),
                track.and_then(|track| track.artist.clone()),
            )
        };

        {
            let library = library.clone();
            let play = hooks.play.clone();
            menu = menu.item(PopupMenuItem::new("播放").on_click(move |_, _, cx| {
                if let Some(hook) = &play {
                    hook(track_id, cx);
                    return;
                }
                // 默认沿用列表规则，队列跟着你正在看的列表走（见 `activate_in_view`）。
                library.update(cx, |library, cx| {
                    library.activate_in_view(track_id, cx);
                });
            }));
        }

        {
            let library = library.clone();
            menu = menu.item(PopupMenuItem::new("下一首播放").on_click(move |_, _, cx| {
                library.update(cx, |library, cx| library.play_next(&[track_id], cx));
            }));
        }
        // 队列行本来就在队列里，不再提供「加入队列」。
        if !hooks.in_queue {
            let library = library.clone();
            menu = menu.item(PopupMenuItem::new("加入队列").on_click(move |_, _, cx| {
                library.update(cx, |library, cx| library.add_to_queue(&[track_id], cx));
            }));
        }

        // 以 capstan-core 的分组键判定，而非自行实现 `is_empty`。分组、下钻筛选与菜单三处规则必须一致，
        // 否则会出现「菜单中可进入该专辑，进入后却无曲目」。
        let has_album = capstan_core::album_key_str(album.as_deref()) != UNKNOWN_ALBUM;
        // 多人字段只给第一位一个入口（其余人从艺术家页与搜索进），整串「甲/乙」在分组里不存在。
        let artists: Vec<&str> = capstan_core::artist_keys_str(artist.as_deref())
            .into_iter()
            .filter(|key| *key != UNKNOWN_ARTIST)
            .collect();

        if has_album || !artists.is_empty() {
            menu = menu.item(PopupMenuItem::separator());
        }

        // 闭包是 `Fn`，不能从捕获里 move 出去，每次都克隆一份进各自的 `on_click`。
        if let Some(title) = album.clone()
            && has_album
        {
            let album_scope = capstan_core::album_scope_key(&title, album_artist.as_deref());
            let library = library.clone();
            let hooks = hooks.clone();
            menu = menu.item(long_item(format!("查看专辑《{title}》")).on_click(
                move |_, _, cx| {
                    if let Some(open) = &hooks.open_album {
                        open(album_scope.clone(), cx);
                        return;
                    }
                    // 先报落点再收窄作用域，顺序反了会记成「进入之后」。
                    hooks.leaving(cx);
                    library.update(cx, |library, cx| {
                        library.enter_album(album_scope.clone(), cx);
                    });
                },
            ));
        }

        if let Some(first) = artists.first() {
            let name = (*first).to_owned();
            let label = artist_menu_label(&name, artists.len());
            let library = library.clone();
            let hooks = hooks.clone();
            menu = menu.item(long_item(label).on_click(move |_, _, cx| {
                if let Some(open) = &hooks.open_artist {
                    open(name.clone(), cx);
                    return;
                }
                hooks.leaving(cx);
                library.update(cx, |library, cx| library.enter_artist(name.clone(), cx));
            }));
        }

        let lists: Vec<(capstan_core::CollectionId, String, bool)> = {
            let library = library.read(cx);
            library
                .collections()
                .iter()
                .map(|list| (list.id, list.name.clone(), list.contains(track_id)))
                .collect()
        };
        if !lists.is_empty() {
            menu = menu.item(PopupMenuItem::separator());
        }
        for (id, name, inside) in lists {
            let library = library.clone();
            menu = menu.item(
                long_item_marked(format!("加入「{name}」"), inside).on_click(move |_, _, cx| {
                    library.update(cx, |library, cx| {
                        if inside {
                            library.remove_from_collection(id, track_id, cx);
                        } else {
                            library.add_to_collection(id, track_id, cx);
                        }
                    });
                }),
            );
        }
        {
            let library = library.clone();
            menu = menu.item(
                PopupMenuItem::new("新建歌单并加入").on_click(move |_, _, cx| {
                    library.update(cx, |library, cx| {
                        // 名字带序号。连着建两个而不改名的话，同名会让侧栏两行看起来一样。
                        let name = format!("新歌单 {}", library.collections().len() + 1);
                        if let Some(id) = library.create_collection(&name, cx) {
                            library.add_to_collection(id, track_id, cx);
                        }
                    });
                }),
            );
        }

        if hooks.in_queue {
            // 正在播的那首不给移除入口。移掉它光标会落到下一首，而声音还在放它。
            if library.read(cx).current_id() != Some(track_id) {
                let library = library.clone();
                menu = menu.item(PopupMenuItem::separator()).item(
                    PopupMenuItem::new("从队列移除").on_click(move |_, _, cx| {
                        library.update(cx, |library, cx| {
                            library.remove_from_queue(track_id, cx);
                        });
                    }),
                );
            }
        } else {
            let library = library.clone();
            let hooks = hooks.clone();
            menu = menu.item(PopupMenuItem::separator()).item(
                PopupMenuItem::new("从曲库移除").on_click(move |_, _, cx| {
                    if hooks.remove_track(track_id, cx) {
                        return;
                    }
                    let removed = library.update(cx, |library, cx| library.remove(track_id, cx));
                    if let Some((track, at)) = removed {
                        hooks.removed(track, at, cx);
                    }
                }),
            );
        }

        menu
    }
}

/// 分组卡代表的对象，即专辑与艺术家。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupKind {
    Album,
    Artist,
}

/// 一个分组的右键菜单。差别只有「打开」的落点，由调用方以 `on_open` 传入。
pub fn group_context_menu(
    library: Entity<LibraryEntity>,
    kind: GroupKind,
    id: TrackId,
    title: String,
    on_open: OnOpen,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    move |menu, _window, _cx| {
        let mut menu = menu;

        {
            let on_open = Rc::clone(&on_open);
            let display = match kind {
                GroupKind::Album => capstan_core::split_album_scope(&title).0,
                GroupKind::Artist => title.as_str(),
            };
            let label = match kind {
                GroupKind::Album => format!("打开专辑《{display}》"),
                GroupKind::Artist => format!("打开艺术家 {display}"),
            };
            menu = menu.item(long_item(label).on_click(move |_, _, cx| on_open(cx)));
        }

        {
            let library = library.clone();
            let title = title.clone();
            menu = menu.item(PopupMenuItem::new("播放").on_click(move |_, _, cx| {
                library.update(cx, |library, cx| {
                    // 卡片代表的就是这张专辑（或这位艺术家），队列跟它走。
                    match kind {
                        GroupKind::Album => library.activate_album(&title, id, cx),
                        GroupKind::Artist => library.activate_artist(&title, id, cx),
                    };
                });
            }));
        }

        menu
    }
}

#[cfg(test)]
mod tests {
    // 不写 `use super::*`，`platform::*` 里的 gpui `test` 过程宏会遮蔽内置 `#[test]`。
    use super::artist_menu_label;

    #[test]
    fn a_collaboration_says_so_on_the_artist_menu_item() {
        assert_eq!(artist_menu_label("陈屿", 1), "查看艺术家 陈屿");
        assert_eq!(artist_menu_label("23.exe", 2), "查看艺术家 23.exe 等 2 人");
    }
}
