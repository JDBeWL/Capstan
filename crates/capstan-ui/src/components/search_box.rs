//! 搜索框，全局只有一份输入状态；展开态挂在侧栏，图标态由搜索页内联展示。打字只
//! 展开候选，不提交查询，仅在回车或点选候选时提交；否则点一下框就会重搜上一次的结果。
//! 切页由宿主负责，本组件只保证进入后框内不留上一屏的查询词，裸字母快捷键须避让输入态。

use capstan_core::{AlbumGroup, ArtistGroup};

use crate::entities::{BrowseEvent, CatalogEvent, LibraryEntity, Scope, filter};
use crate::icon::Glyph;
use crate::platform::*;
use crate::shell::{MusicSource, ShellEntity};
use crate::theme;

/// 候选面板的宽度，与顶栏居中搜索胶囊的展开宽度匹配，避免下拉比框更窄。
const SUGGEST_W: f32 = 360.0;

/// 面板与框之间的间距。过小会被读成框的一部分。
const SUGGEST_GAP: f32 = 4.0;

/// 艺术家与专辑各给几条候选。再多会让「直接搜索」落到面板之外。
const SUGGEST_GROUPS: usize = 3;

/// 空框时列几条最近搜索。
const SUGGEST_HISTORY: usize = 5;

/// 组件库 `Input` 单行态自发留出的左右内边距（`Size::Medium` 的 `input_px`）。
/// 外部要在它之外补间距时得先扣掉这一截，否则文字离图标的距离会比离边框远一截。
const INPUT_INNER_PX: f32 = 10.0;

/// 搜索框向外发的事件。查询与候选都在这里决定，宿主只负责切页与进入作用域。
#[derive(Clone, Debug)]
pub enum SearchBoxEvent {
    /// 框获得焦点。点框、`/` 与 `Ctrl+K` 都会触发，宿主据此切到搜索页。
    Focused,
    /// 查询已提交，来源是回车或选中的候选。宿主据此切到搜索页。
    Submitted,
    /// 选中艺术家或专辑。收窄作用域需要 shell，本组件无法独立完成。
    OpenScope(Scope),
}

/// 候选面板里的一行。
#[derive(Clone, Debug)]
enum Candidate {
    /// 以框内文字直接搜索。面板第一条，回车默认落在它上面。
    Query(String),
    /// 一条最近搜索。点击后回填并提交。
    Recent(String),
    /// 艺术家或专辑。点击进入对应作用域。
    Group {
        scope: Scope,
        name: String,
        artist: bool,
    },
}

impl Candidate {
    fn label(&self) -> &str {
        match self {
            Self::Query(text) | Self::Recent(text) => text,
            Self::Group { name, .. } => name,
        }
    }

    /// 行尾的类型标签。只写类别不写数量，候选用于辨认名字。
    fn kind(&self) -> &'static str {
        match self {
            Self::Query(_) => "搜索",
            Self::Recent(_) => "最近",
            Self::Group { artist: true, .. } => "艺术家",
            Self::Group { artist: false, .. } => "专辑",
        }
    }

    fn glyph(&self) -> Glyph {
        match self {
            Self::Query(_) => Glyph::Search,
            Self::Recent(_) => Glyph::Clock,
            Self::Group { artist: true, .. } => Glyph::Artist,
            Self::Group { artist: false, .. } => Glyph::Album,
        }
    }
}

pub struct SearchBox {
    input: Entity<InputState>,
    library: Entity<LibraryEntity>,
    shell: Entity<ShellEntity>,
    last_source: MusicSource,
    /// 最后一次提交给曲库的文字。镜像外部改动时以它为基准。
    submitted: String,
    /// 候选面板是否展开。仅在框持有焦点时可能为真。
    open: bool,
    /// 当前候选。打字、聚焦与曲库变化时重算，渲染路径只读。
    candidates: Vec<Candidate>,
    /// 键盘选中的候选行。为 `None` 时回车提交框内原文。
    selected: Option<usize>,
    _sub: Subscription,
    /// 查询词变化（离开搜索页清空、返回、聚焦重置等）时同步输入框文字。
    _browse_sub: Option<Subscription>,
    /// 曲库增删曲目时刷新展开中的候选列表。
    _catalog_sub: Option<Subscription>,
    _shell_sub: Subscription,
}

impl EventEmitter<SearchBoxEvent> for SearchBox {}

impl SearchBox {
    pub fn new(
        window: &mut Window,
        library: Entity<LibraryEntity>,
        shell: Entity<ShellEntity>,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial_source = shell.read(cx).active_source().clone();
        let placeholder = Self::placeholder_for(&shell, cx);
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(placeholder)
                .clean_on_escape()
        });
        let sub = cx.subscribe_in(&input, window, on_input_event);
        // `LibraryEntity` 已迁移到细分事件实体，自身不再 `notify()`；
        // 查询词住在其 `BrowseEntity`，曲库增删住在其 `CatalogEntity`。
        let browse_sub = library.read(cx).browse_entity().map(|browse| {
            cx.subscribe_in(
                &browse,
                window,
                |this: &mut Self, _, _: &BrowseEvent, window, cx| {
                    this.mirror_query(window, cx);
                    if this.open {
                        this.refresh_candidates(cx);
                        cx.notify();
                    }
                },
            )
        });
        let catalog_sub = library.read(cx).catalog_entity().map(|catalog| {
            cx.subscribe_in(
                &catalog,
                window,
                |this: &mut Self, _, _: &CatalogEvent, window, cx| {
                    this.mirror_query(window, cx);
                    if this.open {
                        this.refresh_candidates(cx);
                        cx.notify();
                    }
                },
            )
        });
        let shell_sub = cx.observe_in(&shell, window, |this, shell, window, cx| {
            let next = shell.read(cx).active_source().clone();
            if next != this.last_source {
                this.last_source = next;
                let next_placeholder = Self::placeholder_for(&this.shell, cx);
                this.input.update(cx, |input, cx| {
                    input.set_placeholder(next_placeholder, window, cx);
                });
                if this.open {
                    this.refresh_candidates(cx);
                }
                cx.notify();
            }
        });

        Self {
            input,
            library,
            shell,
            last_source: initial_source,
            submitted: String::new(),
            open: false,
            candidates: Vec::new(),
            selected: None,
            _sub: sub,
            _browse_sub: browse_sub,
            _catalog_sub: catalog_sub,
            _shell_sub: shell_sub,
        }
    }

    fn placeholder_for(shell: &Entity<ShellEntity>, cx: &App) -> String {
        let read = shell.read(cx);
        match read.active_source_info() {
            Some(source) => format!("搜索 {}", source.name),
            None => "搜索".to_owned(),
        }
    }

    /// 别处清除查询词后输入框需要同步，否则会保留一个已不存在的过滤条件。
    /// 只镜像非本组件提交的值。提交时框内文字与查询词一致。
    fn mirror_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.library.read(cx).query();
        if query == self.submitted {
            return;
        }
        query.clone_into(&mut self.submitted);
        // `set_value` 刻意不发 `InputEvent::Change`，所以这里不会被当成「用户在打字」。
        self.input.update(cx, |input, cx| {
            input.set_value(query.as_str(), window, cx);
        });
    }

    /// 聚焦搜索框。`/`、`Ctrl+K` 与点框均由此进入。
    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.input.read(cx).focus_handle(cx).focus(window, cx);
    }

    /// 清空输入框与查询。`Esc` 在输入框外按下时走这里。
    pub fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| {
            input.set_value("", window, cx);
        });
        self.submitted.clear();
        self.candidates.clear();
        self.open = false;
        self.selected = None;
        self.library.update(cx, LibraryEntity::clear_query);
        cx.notify();
    }

    /// 按框内文字重算候选。只在打字、聚焦与曲库变化时调用，渲染路径不做计算。
    fn refresh_candidates(&mut self, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().to_string();
        let terms = filter::parse_query(&text);
        let mut rows = Vec::new();

        if terms.is_empty() {
            // 空框时没有可搜的内容，最近搜索词是最有用的候选。
            let recent = App::update_entity(cx, &self.library, |library, _| {
                library
                    .search_history()
                    .iter()
                    .take(SUGGEST_HISTORY)
                    .cloned()
                    .collect::<Vec<_>>()
            });
            rows.extend(recent.into_iter().map(Candidate::Recent));
        } else {
            rows.push(Candidate::Query(text.trim().to_owned()));
            if self.shell.read(cx).is_local_source() {
                // 分组按名字匹配，与搜索页的分区块同口径，见 `filter::matches_name`。
                let (artists, albums) = App::update_entity(cx, &self.library, |library, _| {
                    let artists: Vec<ArtistGroup> = library
                        .artists()
                        .iter()
                        .filter(|group| filter::matches_name(&group.name, &terms))
                        .take(SUGGEST_GROUPS)
                        .cloned()
                        .collect();
                    let albums: Vec<AlbumGroup> = library
                        .albums()
                        .iter()
                        .filter(|group| filter::matches_name(&group.title, &terms))
                        .take(SUGGEST_GROUPS)
                        .cloned()
                        .collect();
                    (artists, albums)
                });
                rows.extend(artists.iter().map(|group| Candidate::Group {
                    scope: Scope::Artist(group.name.clone()),
                    name: group.name.clone(),
                    artist: true,
                }));
                rows.extend(albums.iter().map(|group| Candidate::Group {
                    scope: Scope::Album(group.title.clone()),
                    name: group.title.clone(),
                    artist: false,
                }));
            }
        }

        self.candidates = rows;
        self.selected = None;
    }

    /// 重算候选并展开面板。没有候选时不展开，避免出现空面板。
    fn open_panel(&mut self, cx: &mut Context<Self>) {
        self.refresh_candidates(cx);
        self.open = !self.candidates.is_empty();
        cx.notify();
    }

    fn close_panel(&mut self, cx: &mut Context<Self>) {
        if self.open || self.selected.is_some() {
            self.open = false;
            self.selected = None;
            cx.notify();
        }
    }

    /// 上下键在候选间移动。面板未展开或只有一条时不处理；尚未选中时，
    /// 向下从第一条开始，向上从最后一条开始。
    fn move_selection(&mut self, forward: bool, cx: &mut Context<Self>) {
        if !self.open || self.candidates.is_empty() {
            return;
        }
        let last = self.candidates.len() - 1;
        let next = match self.selected {
            Some(index) if forward => (index + 1).min(last),
            Some(index) => index.saturating_sub(1),
            None if forward => 0,
            None => last,
        };
        self.selected = Some(next);
        cx.notify();
    }

    /// 选中一条候选。查询类先回填再提交，分组类交由宿主收窄作用域。
    fn choose(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(candidate) = self.candidates.get(index).cloned() else {
            return;
        };
        match candidate {
            Candidate::Query(text) | Candidate::Recent(text) => {
                self.input
                    .update(cx, |input, cx| input.set_value(text.as_str(), window, cx));
                self.submit(window, cx);
            }
            Candidate::Group { scope, .. } => {
                self.close_panel(cx);
                // 进入作用域后这段输入不再生效，框内文字同时清空。否则下一屏仍带着
                // 一段与本屏无关的查询，回车只会得到空结果。
                self.input
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.submitted.clear();
                cx.emit(SearchBoxEvent::OpenScope(scope));
            }
        }
    }

    /// 提交框内文字。回车与点选候选是两个仅有的查询入口。
    fn submit(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let query = self.input.read(cx).value().to_string();
        self.close_panel(cx);
        query.clone_into(&mut self.submitted);
        self.library
            .update(cx, |library, cx| library.set_query(query.clone(), cx));
        // 回车是明确的「就搜这个」，直接记进历史。
        self.library
            .update(cx, |library, cx| library.record_search(&query, cx));
        cx.emit(SearchBoxEvent::Submitted);
    }
}

/// 细分事件实体变化时同步输入框并重算候选。`LibraryEntity` 自身已不再 `notify()`，
/// 查询词变化走 `BrowseEvent`，曲库增删走 `CatalogEvent`。
fn on_input_event(
    this: &mut SearchBox,
    _source: &Entity<InputState>,
    event: &InputEvent,
    window: &mut Window,
    cx: &mut Context<SearchBox>,
) {
    match event {
        InputEvent::Change => {
            // 输入被清空等同撤销本次搜索。否则页面仍显示上一次的结果，而框内已无对应文字。
            if this.input.read(cx).value().trim().is_empty() && !this.submitted.is_empty() {
                this.submitted.clear();
                this.library.update(cx, LibraryEntity::clear_query);
            }
            this.open_panel(cx);
        }
        InputEvent::PressEnter { .. } => match this.selected {
            Some(index) => this.choose(index, window, cx),
            None => this.submit(window, cx),
        },
        InputEvent::Focus => {
            this.open_panel(cx);
            cx.emit(SearchBoxEvent::Focused);
        }
        InputEvent::Blur => {
            this.open = false;
            this.selected = None;
            cx.notify();
        }
    }
}

impl Render for SearchBox {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let has_text = !self.input.read(cx).value().is_empty();
        let focused = self.input.read(cx).focus_handle(cx).is_focused(window);
        let show_panel = self.open && focused && !self.candidates.is_empty();

        let plain = theme::is_plain();
        let shittim = crate::common::shittim_assets::available(
            crate::common::shittim_assets::AssetId::SearchField,
        );
        // Shittim 不参与这套描边（框线来自贴图），下面统一置为透明。
        let border_color = if plain {
            theme::transparent()
        } else if focused {
            theme::text()
        } else {
            theme::border()
        };

        // 左内边距必须恒定，否则打进第一个字符的瞬间整段文本右跳；需要让位的只有右端的清空按钮。
        // 组件库 `Input` 自带左右内边距（`Size::Medium` → 10px），这里要把它算进去：
        // 只按 8 铺的话，图标到文字实际是 18px，而图标到左边框只有 12px，右边看着空一截。
        let input_left = (theme::GAP_MD - INPUT_INNER_PX).max(0.0);
        let input_right = if has_text { theme::GAP_XL } else { input_left };

        let prefix = if plain || shittim {
            let icon_color = if focused {
                if plain {
                    theme::active_row_fg()
                } else {
                    theme::accent()
                }
            } else {
                theme::text_faint()
            };
            div()
                .flex_none()
                .pl(px(theme::GAP_MD))
                .child(crate::icon::icon(
                    crate::icon::Glyph::Search,
                    14.,
                    icon_color,
                ))
        } else {
            div()
                .flex_none()
                .pl(px(theme::GAP_MD))
                .font(theme::field_font())
                .text_size(px(theme::FONT_CAPTION))
                .text_color(theme::text_faint())
                .child("//")
        };

        let dark = theme::mode().is_dark();
        let pill_bg = if shittim {
            theme::transparent()
        } else if plain {
            if focused {
                theme::active_row_bg()
            } else {
                theme::text().opacity(if dark { 0.075 } else { 0.055 })
            }
        } else {
            theme::surface()
        };
        let pill_radius = if plain {
            theme::radius_pill()
        } else {
            theme::radius_sm()
        };
        let mut root = div()
            .flex_none()
            .relative()
            // 宽度完全交由宿主容器决定（顶栏居中胶囊或搜索页内联输入框）。
            .w_full()
            .h(px(theme::SEARCH_H))
            .rounded(px(pill_radius))
            .flex()
            .items_center()
            .bg(pill_bg)
            .when(shittim, |el| {
                el.child(crate::common::shittim_assets::slice9(
                    crate::common::shittim_assets::AssetId::SearchField,
                    crate::common::shittim_assets::BakeMode::SurfaceAdaptive { dark },
                    0.5,
                ))
            })
            .border_1()
            // Shittim 的框线是贴图自己画的（`SearchField` 边沿自带一条灰线）。
            // 盒子再描一圈会落在贴图外沿，和那条灰线错开 1px，看起来就像外面又套了一层。
            // 所以这里的描边只服务另外两套风格，Shittim 的高亮改用贴图内沿的一圈细线。
            .border_color(if shittim {
                theme::transparent()
            } else {
                border_color
            })
            .when(shittim && focused, |el| {
                el.child(
                    div()
                        // 相对 padding box，正好压在贴图那圈边线上。贴图边线是 2px
                        // （一深一浅两层抗锯齿），描边也用 2px 才盖得住，否则内侧会
                        // 留一条灰边，又变成双线。圆角比贴图角（6.5）让半像素。
                        .absolute()
                        .inset_0()
                        .rounded(px(theme::radius_sm() + 0.5))
                        .border_2()
                        .border_color(theme::cyan()),
                )
            })
            .when(!shittim && !plain, |el| {
                el.hover(|style| style.border_color(theme::border_strong()))
            })
            // `Input` 只有 32px 高且左右各留 10px 内边距，点击这些空白不会聚焦；
            // 整条转发一次焦点，任意位置点击都聚焦搜索框；在 `Input` 内部时 `focus` 幂等。
            .cursor_text()
            .on_mouse_down(MouseButton::Left, {
                let input = self.input.clone();
                move |_, window, cx| {
                    input.update(cx, |input, cx| input.focus(window, cx));
                }
            })
            // 上下键在候选间移动。`Input` 已处理的按键不会到达这里，能收到时即按此处理。
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                match event.keystroke.key.as_str() {
                    "up" => this.move_selection(false, cx),
                    "down" => this.move_selection(true, cx),
                    "escape" => this.close_panel(cx),
                    _ => {}
                }
            }))
            .child(prefix)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    // `Input` 是组件库写死的定高元素，在壳里要显式居中。
                    .flex()
                    .items_center()
                    .pl(px(input_left))
                    .pr(px(input_right))
                    .child(
                        Input::new(&self.input)
                            .appearance(false)
                            // 组件库的清空按钮出现时机与配色不受本项目控制。
                            .cleanable(false),
                    ),
            );

        if has_text {
            root = root.child(
                div()
                    .id("search-clear")
                    .absolute()
                    .right(px(theme::GAP_XS))
                    .top_0()
                    .bottom_0()
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .text_color(theme::text_faint())
                    .hover(|style| style.text_color(theme::text()))
                    .tooltip(crate::common::tooltip::builder("清空搜索"))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.clear(window, cx);
                    }))
                    // 图标继承父级文字色，hover 变色才能作用在它身上。
                    .child(crate::icon::icon_inherit(crate::icon::Glyph::Cross, 14.)),
            );
        }

        if show_panel {
            root = root.child(self.suggest_panel(cx));
        }

        root
    }
}

impl SearchBox {
    /// 候选面板。置于框的子树内并由 `deferred` 延后绘制，否则会被主区覆盖。
    fn suggest_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut rows = div().flex().flex_col().gap(px(1.)).p(px(theme::GAP_XS));
        for (index, candidate) in self.candidates.iter().enumerate() {
            rows = rows.child(self.candidate_row(index, candidate, cx));
        }

        let panel = div()
            .id("search-suggest")
            .w(px(SUGGEST_W))
            .flex()
            .flex_col()
            .rounded(px(theme::radius_md()))
            .bg(if theme::is_textured() {
                theme::panel()
            } else {
                theme::elevated()
            })
            .border_1()
            .border_color(theme::border_strong())
            .shadow(theme::card_shadow())
            // 面板覆盖在结果之上，点击不得穿透到下方行。
            .occlude()
            .child(rows);

        // 绝对定位相对框本身。`SEARCH_H` 即框高，`top` 加上间距后正好贴在框下沿。
        // `deferred` 只延后绘制并保留布局位置，因此位置相对框、层级按绘制顺序。
        deferred(
            div()
                .absolute()
                .top(px(theme::SEARCH_H + SUGGEST_GAP))
                .left(px(0.))
                .w(px(SUGGEST_W))
                .child(panel),
        )
        .with_priority(1)
    }

    fn candidate_row(
        &self,
        index: usize,
        candidate: &Candidate,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = self.selected == Some(index);
        let label = candidate.label().to_owned();
        div()
            .id(("search-candidate", index))
            .w_full()
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(theme::GAP_SM))
            .px(px(theme::GAP_SM))
            .py(px(5.))
            .rounded(px(theme::radius_sm()))
            .cursor_pointer()
            .when(active, |row| row.bg(theme::hover()))
            .hover(|style| style.bg(theme::hover()))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.choose(index, window, cx);
            }))
            .child(crate::icon::icon(
                candidate.glyph(),
                13.,
                theme::text_faint(),
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(theme::FONT_BODY))
                    .text_color(theme::text())
                    .child(label),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_faint())
                    .child(candidate.kind()),
            )
            .into_any_element()
    }
}
