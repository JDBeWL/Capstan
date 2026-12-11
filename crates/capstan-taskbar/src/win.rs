//! Win32 实现。FFI 与子类化的 unsafe 全部集中在这个文件。

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    ffi::c_void,
    mem::size_of,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr,
    rc::Rc,
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

use image::{ImageBuffer, Rgba};
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, RECT, TRUE, WPARAM},
        Graphics::{
            Dwm::{
                DWMWA_FORCE_ICONIC_REPRESENTATION, DWMWA_HAS_ICONIC_BITMAP, DWMWINDOWATTRIBUTE,
                DwmInvalidateIconicBitmaps, DwmSetIconicLivePreviewBitmap, DwmSetIconicThumbnail,
                DwmSetWindowAttribute,
            },
            Gdi::{
                BI_RGB, BITMAPINFO, BITMAPINFOHEADER, COLOR_BTNTEXT, CreateBitmap,
                CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject,
                GdiFlush, GetSysColor, HBITMAP, SelectObject,
            },
        },
        Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow},
        System::{
            Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
            Threading::GetCurrentThreadId,
        },
        UI::{
            Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW},
            HiDpi::GetDpiForWindow,
            Shell::{
                DefSubclassProc, ITaskbarList3, RemoveWindowSubclass, SetWindowSubclass, THB_FLAGS,
                THB_ICON, THB_TOOLTIP, THBF_DISABLED, THBF_ENABLED, THBN_CLICKED, THUMBBUTTON,
                TaskbarList,
            },
            WindowsAndMessaging::{
                CreateIconIndirect, DestroyIcon, GetClientRect, GetWindowThreadProcessId, HICON,
                ICONINFO, IsIconic, IsWindow, RegisterWindowMessageW, SC_MINIMIZE, SIZE_MINIMIZED,
                SPI_GETHIGHCONTRAST, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SetWindowTextW,
                SystemParametersInfoW, WM_COMMAND, WM_DPICHANGED,
                WM_DWMSENDICONICLIVEPREVIEWBITMAP, WM_DWMSENDICONICTHUMBNAIL, WM_NCDESTROY,
                WM_SIZE, WM_SYSCOLORCHANGE, WM_SYSCOMMAND, WM_THEMECHANGED,
            },
        },
    },
    core::{BOOL, HSTRING, IUnknown, PCWSTR},
};

use crate::{Art, Availability, Labels, TaskbarAction};

const ID_PREV: u32 = 0x4A11;
const ID_PLAY: u32 = 0x4A12;
const ID_NEXT: u32 = 0x4A13;
const ID_LIKE: u32 = 0x4A14;

/// `SetWindowSubclass` 的实例标识。同一窗口只允许一次挂载，重复挂载会让回调链自我
/// 递归并最终栈溢出。
const SUBCLASS_ID: usize = 0xCAB5_7A11;

/// 缩略图留白，BGRA。深色在浅色任务栏上同样可读。
const ICONIC_ATTRIBUTES: [DWMWINDOWATTRIBUTE; 2] =
    [DWMWA_HAS_ICONIC_BITMAP, DWMWA_FORCE_ICONIC_REPRESENTATION];

const BACKGROUND: [u8; 4] = [0x0D, 0x0D, 0x0D, 0xFF];

/// `PW_CLIENTONLY | PW_RENDERFULLCONTENT` 只画客户区，且带上 `DirectComposition` 内容。
/// 少了 `CLIENTONLY` 会把非客户区也画进客户区尺寸的位图，预览左侧出现黑边。
const PRINT_CLIENT_FULL_CONTENT: PRINT_WINDOW_FLAGS = PRINT_WINDOW_FLAGS(3);

const PREV_PNG: &[u8] = include_bytes!("../assets/prev.png");
const PLAY_PNG: &[u8] = include_bytes!("../assets/play.png");
const PAUSE_PNG: &[u8] = include_bytes!("../assets/pause.png");
const NEXT_PNG: &[u8] = include_bytes!("../assets/next.png");
const HEART_PNG: &[u8] = include_bytes!("../assets/heart.png");
const HEART_FILLED_PNG: &[u8] = include_bytes!("../assets/heart_filled.png");

pub struct Taskbar {
    hwnd: HWND,
    enabled_dwm: [bool; 2],
    state: Cell<State>,
    /// 窗口过程把点击写入的通道接收端。
    actions: async_channel::Receiver<TaskbarAction>,
    shared: Rc<Shared>,
}

impl Taskbar {
    /// 挂到主窗口。任何一步失败都返回 `None`，调用方降级为没有任务栏集成。
    pub fn attach(hwnd: isize, labels: Labels) -> Option<Self> {
        let hwnd = HWND(hwnd as *mut c_void);
        if hwnd.is_invalid() {
            log::warn!("任务栏集成：窗口句柄无效");
            return None;
        }
        // 子类化与 `SetWindowTextW` 只对当前线程创建的窗口安全；跨线程挂载会破坏消息泵。
        let owner = unsafe { GetWindowThreadProcessId(hwnd, None) };
        let current = unsafe { GetCurrentThreadId() };
        if owner == 0 || owner != current {
            log::warn!("任务栏集成：窗口不属于当前线程，跳过挂载");
            return None;
        }

        let icon_style = IconStyle::system(icon_size(unsafe { GetDpiForWindow(hwnd) }));
        let Some(icons) = Icons::load(icon_style) else {
            log::warn!("任务栏集成：加载 {}px 工具栏图标失败", icon_style.px);
            return None;
        };
        let icons = Rc::new(icons);
        let (action_tx, action_rx) = async_channel::unbounded();

        let initial_client = {
            let mut rect = RECT::default();
            let _ = unsafe { GetClientRect(hwnd, &raw mut rect) };
            (rect.right.max(1) as u32, rect.bottom.max(1) as u32)
        };
        let shared = Rc::new(Shared {
            alive: AtomicBool::new(true),
            art: Mutex::new(None),
            actions: action_tx,
            last_client: Mutex::new(initial_client),
            snapshot: Mutex::new(None),
            thumbnail: RefCell::new(None),
            buttons: Mutex::new(ButtonState {
                list: None,
                ready: false,
                applied: None,
                desired: State::default(),
                generation: 0,
                syncing: false,
                icons,
                icon_style,
                labels,
            }),
        });
        // 重复挂载会让子类化链自我递归，必须在创建实例前拦截。
        let key = hwnd.0 as isize;
        if SUBCLASSES.with_borrow(|classes| classes.contains_key(&key)) {
            log::warn!("任务栏集成：窗口已挂载，忽略重复 attach");
            return None;
        }

        let mut taskbar = Self {
            hwnd,
            enabled_dwm: [false; 2],
            state: Cell::new(State::default()),
            actions: action_rx,
            shared,
        };
        if taskbar_button_created_message() == 0 {
            log::warn!("任务栏集成：注册 TaskbarButtonCreated 消息失败");
            return None;
        }

        // 先登记再安装子类化，窗口过程一旦可达，任何一步失败都必须能通过 `Drop` 撤销。
        SUBCLASSES.with_borrow_mut(|classes| {
            classes.insert(key, Rc::clone(&taskbar.shared));
        });
        // SAFETY: `hwnd` 已校验有效且属于当前线程；`taskbar_proc` 是 `extern "system"`
        // 回调，签名与 `SUBCLASSPROC` 一致；`SUBCLASS_ID` 在进程内唯一，重复挂载已拦截。
        let installed = unsafe { SetWindowSubclass(hwnd, Some(taskbar_proc), SUBCLASS_ID, 0) };
        if !installed.as_bool() {
            SUBCLASSES.with_borrow_mut(|classes| classes.remove(&key));
            log::warn!("任务栏集成：安装窗口子类化失败");
            return None;
        }

        if let Err(err) = taskbar.enable_iconic_bitmaps() {
            log::warn!("任务栏集成：DWM 属性设置失败：{err}");
            taskbar.restore_dwm_attributes();
        }

        Some(taskbar)
    }

    fn enable_iconic_bitmaps(&mut self) -> windows::core::Result<()> {
        // The iconic attributes are documented for DwmSetWindowAttribute only.
        let on = BOOL(1);
        for (attribute, enabled) in ICONIC_ATTRIBUTES.into_iter().zip(&mut self.enabled_dwm) {
            unsafe {
                DwmSetWindowAttribute(
                    self.hwnd,
                    attribute,
                    (&raw const on).cast(),
                    size_of::<BOOL>() as u32,
                )?;
            }
            *enabled = true;
        }
        Ok(())
    }

    fn restore_dwm_attributes(&mut self) {
        let off = BOOL(0);
        for (attribute, enabled) in ICONIC_ATTRIBUTES.into_iter().zip(&mut self.enabled_dwm) {
            if std::mem::take(enabled) {
                unsafe {
                    let _ = DwmSetWindowAttribute(
                        self.hwnd,
                        attribute,
                        (&raw const off).cast(),
                        size_of::<BOOL>() as u32,
                    );
                }
            }
        }
    }

    /// 按钮点击的管理线程可轮询队列。队列与窗口过程共享，克隆开销只有一次锁。
    pub fn actions(&self) -> async_channel::Receiver<TaskbarAction> {
        self.actions.clone()
    }

    /// 换缩略图内容。`None` 会退回纯色底，调用方应传品牌标当兜底。
    pub fn set_art(&self, art: Option<Art>) {
        self.set_shared_art(art.map(Arc::new));
    }

    pub fn set_shared_art(&self, art: Option<Arc<Art>>) {
        if !self.alive() {
            return;
        }
        {
            let mut current = lock(&self.shared.art);
            match (current.as_ref(), art.as_ref()) {
                (Some(old), Some(new)) if Arc::ptr_eq(old, new) => return,
                (None, None) => return,
                _ => *current = art,
            }
        }
        self.shared.thumbnail.take();
        unsafe {
            let _ = DwmInvalidateIconicBitmaps(self.hwnd);
        }
    }

    /// 窗口标题、缩略图 tooltip 与按钮可用状态。标题同时是预览头部的名字。
    pub fn set_track(&self, title: &str, enabled: bool) {
        if !self.alive() {
            return;
        }
        let wide = HSTRING::from(title);
        unsafe {
            if let Err(err) = SetWindowTextW(self.hwnd, PCWSTR(wide.as_ptr())) {
                log::warn!("任务栏集成：设置窗口标题失败：{err}");
            }
        }
        self.update_state(State {
            availability: Availability {
                prev: enabled,
                play: enabled,
                next: enabled,
                like: enabled,
            },
            ..self.state.get()
        });
    }

    pub fn set_controls(&self, availability: Availability, playing: bool, liked: bool) {
        self.update_state(State {
            availability,
            playing,
            liked,
        });
    }

    pub fn set_playing(&self, playing: bool) {
        self.update_state(State {
            playing,
            ..self.state.get()
        });
    }

    pub fn set_liked(&self, liked: bool) {
        self.update_state(State {
            liked,
            ..self.state.get()
        });
    }

    fn update_state(&self, next: State) {
        if !self.alive() {
            return;
        }
        if next != self.state.get() {
            self.state.set(next);
            lock(&self.shared.buttons).desired = next;
        }
        sync_buttons(self.hwnd, &self.shared);
    }

    /// 窗口销毁后 `hwnd` 可能失效甚至被系统复用，所有下发前都要确认仍属于本实例。
    fn alive(&self) -> bool {
        window_alive(self.hwnd, &self.shared.alive)
    }

    /// Prepare the Peek snapshot before a host-driven minimize.
    pub fn prepare_minimize(hwnd: isize) {
        if let Some(shared) = SUBCLASSES.with_borrow(|classes| classes.get(&hwnd).cloned()) {
            remember_snapshot(HWND(hwnd as *mut c_void), &shared);
        }
    }
}

impl Drop for Taskbar {
    fn drop(&mut self) {
        // 窗口先销毁时子类化表已被 WM_NCDESTROY 清掉，这里只恢复还活着的窗口。
        self.shared.alive.store(false, Ordering::Release);
        self.shared.actions.close();
        let key = self.hwnd.0 as isize;
        let subclass = SUBCLASSES.with_borrow_mut(|classes| {
            if classes
                .get(&key)
                .is_some_and(|entry| Rc::ptr_eq(entry, &self.shared))
            {
                classes.remove(&key)
            } else {
                None
            }
        });
        if subclass.is_some() {
            // SAFETY: `hwnd` 由 `attach` 保存且仍存活；使用与安装时相同的回调与 ID，
            // 仅移除本实例的链节点，不会覆写第三方子类化。
            self.restore_dwm_attributes();
            unsafe {
                let _ = RemoveWindowSubclass(self.hwnd, Some(taskbar_proc), SUBCLASS_ID);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct State {
    availability: Availability,
    playing: bool,
    liked: bool,
}

struct Shared {
    /// 窗口是否仍存活。`WM_NCDESTROY` 置 false，之后所有任务栏调用直接短路。
    alive: AtomicBool,
    art: Mutex<Option<Arc<Art>>>,
    actions: async_channel::Sender<TaskbarAction>,
    /// 最小化后 `GetClientRect` 为 0×0，速览要用最小化前的客户区尺寸。
    last_client: Mutex<(u32, u32)>,
    /// 最小化前的 DIB，由速览直接复用。
    snapshot: Mutex<Option<Rc<OwnedBitmap>>>,
    thumbnail: RefCell<Option<(u32, Rc<OwnedBitmap>)>>,
    /// 缩略图按钮的最近一次配置。`TaskbarButtonCreated`（资源管理器重启）后要重新登记。
    buttons: Mutex<ButtonState>,
}

struct ButtonState {
    list: Option<ITaskbarList3>,
    icons: Rc<Icons>,
    icon_style: IconStyle,
    labels: Labels,
    desired: State,
    applied: Option<(State, IconStyle)>,
    ready: bool,
    generation: u64,
    syncing: bool,
}

thread_local! {
    static SUBCLASSES: RefCell<HashMap<isize, Rc<Shared>>> = RefCell::default();
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 存活标志与 `IsWindow` 必须同时成立。窗口销毁后句柄可能被系统复用给别的窗口，
/// 仅靠 `IsWindow` 会把新窗口误认成本实例。
fn window_alive(hwnd: HWND, alive: &AtomicBool) -> bool {
    // SAFETY: `IsWindow` 只查询句柄状态，对已销毁或无效句柄返回 FALSE，不会解引用。
    alive.load(Ordering::Acquire) && unsafe { IsWindow(Some(hwnd)) }.as_bool()
}

fn init_taskbar_list() -> windows::core::Result<ITaskbarList3> {
    unsafe {
        let list: ITaskbarList3 =
            CoCreateInstance(&TaskbarList, None::<&IUnknown>, CLSCTX_INPROC_SERVER)
                .inspect_err(|err| log::debug!("Taskbar COM creation failed: {err}"))?;
        list.HrInit()
            .inspect_err(|err| log::debug!("Taskbar COM initialization failed: {err}"))?;
        Ok(list)
    }
}

fn sync_buttons(hwnd: HWND, shared: &Shared) {
    loop {
        let (list, icons, labels, desired, generation, registered) = {
            let mut shell = lock(&shared.buttons);
            if !shared.alive.load(Ordering::Acquire)
                || shell.syncing
                || !shell.ready
                || shell.applied == Some((shell.desired, shell.icon_style))
            {
                return;
            }
            shell.syncing = true;
            (
                shell.list.clone(),
                Rc::clone(&shell.icons),
                shell.labels,
                (shell.desired, shell.icon_style),
                shell.generation,
                shell.applied.is_some(),
            )
        };
        let buttons = buttons(&icons, labels, desired.0);
        let result: windows::core::Result<ITaskbarList3> = (|| {
            let list = match list {
                Some(list) => list,
                None => init_taskbar_list()?,
            };
            unsafe {
                if registered {
                    list.ThumbBarUpdateButtons(hwnd, &buttons)?;
                } else {
                    list.ThumbBarAddButtons(hwnd, &buttons)?;
                }
            }
            Ok(list)
        })();
        let mut shell = lock(&shared.buttons);
        shell.syncing = false;
        if shell.generation != generation {
            continue;
        }
        let list = match result {
            Ok(list) => list,
            Err(err) => {
                log::warn!("Taskbar button synchronization failed: {err}");
                return;
            }
        };
        shell.list = Some(list);
        shell.applied = Some(desired);
        if (shell.desired, shell.icon_style) == desired {
            return;
        }
    }
}

fn buttons(icons: &Icons, labels: Labels, state: State) -> [THUMBBUTTON; 4] {
    let (play_icon, play_tip) = if state.playing {
        (icons.pause, labels.pause)
    } else {
        (icons.play, labels.play)
    };
    let (like_icon, like_tip) = if state.liked {
        (icons.heart_filled, labels.unlike)
    } else {
        (icons.heart, labels.like)
    };
    [
        button(ID_PREV, icons.prev, labels.prev, state.availability.prev),
        button(ID_PLAY, play_icon, play_tip, state.availability.play),
        button(ID_NEXT, icons.next, labels.next, state.availability.next),
        button(ID_LIKE, like_icon, like_tip, state.availability.like),
    ]
}

fn icon_size(dpi: u32) -> u32 {
    ((16 * u64::from(dpi) + 48) / 96).clamp(16, 48) as u32
}

fn button(id: u32, icon: HICON, tip: &str, enabled: bool) -> THUMBBUTTON {
    THUMBBUTTON {
        dwMask: THB_ICON | THB_TOOLTIP | THB_FLAGS,
        iId: id,
        iBitmap: 0,
        hIcon: icon,
        szTip: wide_tip(tip),
        dwFlags: if enabled { THBF_ENABLED } else { THBF_DISABLED },
    }
}

fn wide_tip(text: &str) -> [u16; 260] {
    let mut tip = [0u16; 260];
    // 按 `char` 累加 UTF-16 单元，宁短勿在代理对中间截断；剩余位置保持 NUL。
    let mut written = 0;
    for ch in text.chars() {
        let mut buf = [0u16; 2];
        let units = ch.encode_utf16(&mut buf);
        if written + units.len() > 259 {
            break;
        }
        tip[written..written + units.len()].copy_from_slice(units);
        written += units.len();
    }
    tip
}

unsafe extern "system" fn taskbar_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _ref_data: usize,
) -> LRESULT {
    // 回调跨 FFI 展开 panic 是未定义行为；任何分支都必须先收住再交给 `DefSubclassProc`。
    let result = catch_unwind(AssertUnwindSafe(|| {
        handle_message(hwnd, msg, wparam, lparam)
    }));
    match result {
        Ok(Some(result)) => result,
        Ok(None) | Err(_) => {
            // SAFETY: 只是把消息转发给子类化链上的下一个窗口过程。
            unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
        }
    }
}

/// 处理任务栏关心的消息。返回 `Some` 表示已消费，`None` 表示继续交给默认链。
fn handle_message(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    let key = hwnd.0 as isize;
    let shared = SUBCLASSES.with_borrow(|classes| classes.get(&key).cloned())?;

    // 资源管理器重启后窗口会收到这条注册消息。缩略图按钮属于任务栏对象，必须重新
    // 登记，否则任务栏缩略图工具栏会整块消失。
    let buttons_created = taskbar_button_created_message();
    if buttons_created != 0 && msg == buttons_created {
        let old_list = {
            let mut shell = lock(&shared.buttons);
            shell.ready = true;
            shell.generation = shell.generation.wrapping_add(1);
            shell.applied = None;
            shell.list.take()
        };
        drop(old_list);
        sync_buttons(hwnd, &shared);
        return None;
    }

    match msg {
        WM_COMMAND => {
            // 缩略图按钮命令的低字是按钮 ID，高字必须是 `THBN_CLICKED`；否则菜单、
            // 加速键等同 ID 命令会被误当成播放控制。
            let id = (wparam.0 as u32) & 0xFFFF;
            let notification = ((wparam.0 as u32) >> 16) & 0xFFFF;
            if notification != THBN_CLICKED {
                return None;
            }
            let action = match id {
                ID_PREV => Some(TaskbarAction::Prev),
                ID_PLAY => Some(TaskbarAction::TogglePlay),
                ID_NEXT => Some(TaskbarAction::Next),
                ID_LIKE => Some(TaskbarAction::ToggleLike),
                _ => None,
            };
            if let Some(action) = action {
                let availability = lock(&shared.buttons).desired.availability;
                let enabled = match action {
                    TaskbarAction::Prev => availability.prev,
                    TaskbarAction::TogglePlay => availability.play,
                    TaskbarAction::Next => availability.next,
                    TaskbarAction::ToggleLike => availability.like,
                };
                if enabled {
                    let _ = shared.actions.try_send(action);
                }
                return Some(LRESULT(0));
            }
            None
        }
        WM_DWMSENDICONICTHUMBNAIL => {
            let raw = lparam.0 as u32;
            let (max_width, max_height) = clamp_request((raw >> 16) & 0xFFFF, raw & 0xFFFF);
            // 任务栏按位图的长宽比排预览区。窗口比例会形成宽幅预览，
            // 方形位图才能保持封面区为正方形。取两个上限的短边以符合 DWM 限制。
            let side = max_width.min(max_height).max(1);
            if let Some(bitmap) = thumbnail(&shared, side)
                && let Err(err) = unsafe { DwmSetIconicThumbnail(hwnd, bitmap.0, 0) }
            {
                log::debug!("Taskbar thumbnail failed: {err}");
            }
            Some(LRESULT(0))
        }
        WM_DWMSENDICONICLIVEPREVIEWBITMAP => {
            let iconic = unsafe { IsIconic(hwnd) }.as_bool();
            let (width, height) = preview_size(hwnd, &shared);
            let bitmap = if iconic {
                lock(&shared.snapshot).clone()
            } else {
                capture_preview(hwnd, &shared).map(Rc::new)
            };
            let submitted = bitmap.is_some_and(|bitmap| unsafe {
                DwmSetIconicLivePreviewBitmap(hwnd, bitmap.0, None, 0).is_ok()
            });
            if !submitted
                && let Some(bitmap) = fallback_preview(&shared, width, height).map(OwnedBitmap)
                && let Err(err) = unsafe { DwmSetIconicLivePreviewBitmap(hwnd, bitmap.0, None, 0) }
            {
                log::debug!("Taskbar Peek preview failed: {err}");
            }
            Some(LRESULT(0))
        }
        WM_SYSCOMMAND => {
            if (wparam.0 as u32) & 0xFFF0 == SC_MINIMIZE {
                remember_snapshot(hwnd, &shared);
            }
            None
        }
        WM_DPICHANGED => {
            *lock(&shared.snapshot) = None;
            refresh_icons(hwnd, &shared, icon_size((wparam.0 & 0xFFFF) as u32));
            None
        }
        WM_SYSCOLORCHANGE | WM_THEMECHANGED => {
            let px = lock(&shared.buttons).icon_style.px;
            refresh_icons(hwnd, &shared, px);
            None
        }
        WM_SIZE => {
            if wparam.0 as u32 != SIZE_MINIMIZED {
                *lock(&shared.snapshot) = None;
                let width = (lparam.0 as u32) & 0xFFFF;
                let height = ((lparam.0 as u32) >> 16) & 0xFFFF;
                if width > 0 && height > 0 {
                    *lock(&shared.last_client) = (width, height);
                }
            }
            None
        }
        WM_NCDESTROY => {
            shared.alive.store(false, Ordering::Release);
            shared.actions.close();
            SUBCLASSES.with_borrow_mut(|classes| classes.remove(&key));
            // Win32 文档要求子类化过程在 `WM_NCDESTROY` 时自行摘链，否则回调指针会随
            // 已销毁的窗口句柄残留，ComCtl32 不会替调用方清理。
            // SAFETY: `hwnd` 是当前回调收到的窗口句柄；使用与安装时相同的回调与 ID，
            // 只移除本实例的链节点。
            unsafe {
                let _ = RemoveWindowSubclass(hwnd, Some(taskbar_proc), SUBCLASS_ID);
            }
            None
        }
        _ => None,
    }
}

/// `TaskbarButtonCreated` 没有预定义常量，需要 `RegisterWindowMessageW` 取得进程内消息号。
fn taskbar_button_created_message() -> u32 {
    static MESSAGE: OnceLock<u32> = OnceLock::new();
    *MESSAGE.get_or_init(|| {
        let name: Vec<u16> = "TaskbarButtonCreated\0".encode_utf16().collect();
        // SAFETY: `name` 是以 NUL 结尾的宽字符串，且在本调用内一直有效；注册消息只读取它。
        unsafe { RegisterWindowMessageW(PCWSTR(name.as_ptr())) }
    })
}

fn clamp_request(width: u32, height: u32) -> (u32, u32) {
    if width == 0 || height == 0 {
        (256, 256)
    } else {
        (width.min(1024), height.min(1024))
    }
}

/// 速览位图尺寸。最小化后客户区是 0×0，回退到最近一次非零尺寸。
fn preview_size(hwnd: HWND, shared: &Shared) -> (u32, u32) {
    let mut rect = RECT::default();
    if !unsafe { IsIconic(hwnd) }.as_bool()
        && unsafe { GetClientRect(hwnd, &raw mut rect) }.is_ok()
        && rect.right > 0
        && rect.bottom > 0
    {
        let size = (rect.right as u32, rect.bottom as u32);
        *lock(&shared.last_client) = size;
        return clamp_preview(size);
    }
    clamp_preview(*lock(&shared.last_client))
}

fn clamp_preview((width, height): (u32, u32)) -> (u32, u32) {
    const MAX_SIDE: u32 = 4096;
    let (width, height) = (width.max(1), height.max(1));
    let longest = width.max(height);
    if longest <= MAX_SIDE {
        return (width, height);
    }
    let scale = |side| (u64::from(side) * u64::from(MAX_SIDE) / u64::from(longest)).max(1) as u32;
    (scale(width), scale(height))
}

fn thumbnail(shared: &Shared, side: u32) -> Option<Rc<OwnedBitmap>> {
    if let Some((cached_side, bitmap)) = shared.thumbnail.borrow().as_ref()
        && *cached_side == side
    {
        return Some(Rc::clone(bitmap));
    }
    let art = lock(&shared.art).clone();
    let pixels = compose_pixels(art.as_deref(), side, side)?;
    let bitmap = Rc::new(OwnedBitmap(create_dib(side, side, &pixels)?));
    shared.thumbnail.replace(Some((side, Rc::clone(&bitmap))));
    Some(bitmap)
}

fn fallback_preview(shared: &Shared, width: u32, height: u32) -> Option<HBITMAP> {
    let art = lock(&shared.art).clone();
    let pixels = compose_pixels(art.as_deref(), width, height)?;
    create_dib(width, height, &pixels)
}

struct OwnedBitmap(HBITMAP);

impl Drop for OwnedBitmap {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.0.into());
        }
    }
}

fn capture_preview(hwnd: HWND, shared: &Shared) -> Option<OwnedBitmap> {
    let bounded = preview_size(hwnd, shared);
    // PrintWindow does not scale its output to the destination DC.
    if bounded != *lock(&shared.last_client) {
        return None;
    }
    capture_window(hwnd, bounded.0, bounded.1).map(OwnedBitmap)
}

fn remember_snapshot(hwnd: HWND, shared: &Shared) {
    if unsafe { IsIconic(hwnd) }.as_bool() || lock(&shared.snapshot).is_some() {
        return;
    }
    if let Some(bitmap) = capture_preview(hwnd, shared) {
        *lock(&shared.snapshot) = Some(Rc::new(bitmap));
    }
}

/// 把当前窗口画到一张 32 位 DIB 上，供速览预览使用。
fn capture_window(hwnd: HWND, width: u32, height: u32) -> Option<HBITMAP> {
    unsafe {
        let (bitmap, bits) = create_blank_dib(width, height)?;
        let memory = CreateCompatibleDC(None);
        if memory.is_invalid() {
            let _ = DeleteObject(bitmap.into());
            return None;
        }
        let previous = SelectObject(memory, bitmap.into());
        if previous.is_invalid() {
            let _ = DeleteDC(memory);
            let _ = DeleteObject(bitmap.into());
            return None;
        }
        let printed = PrintWindow(hwnd, memory, PRINT_CLIENT_FULL_CONTENT);
        let flushed = GdiFlush();
        SelectObject(memory, previous);
        let _ = DeleteDC(memory);
        if !printed.as_bool() || !flushed.as_bool() {
            let _ = DeleteObject(bitmap.into());
            return None;
        }
        // PrintWindow 不写 alpha，DWM 会把 0 当成透明，速览会出现局部黑洞；
        if let Some(length) = dib_len(width, height) {
            // SAFETY: `create_blank_dib` 按 `width * height * 4` 分配，`dib_len` 用
            // checked 乘法验证长度一致，切片不越界。
            let pixels = std::slice::from_raw_parts_mut(bits.cast::<u8>(), length);
            force_opaque(pixels);
        }
        Some(bitmap)
    }
}

/// 把 BGRA 缓冲的 alpha 压成不透明。PrintWindow 不保证 alpha，DWM 会把它当透明度。
fn force_opaque(bgra: &mut [u8]) {
    for pixel in bgra.as_chunks_mut::<4>().0 {
        pixel[3] = 255;
    }
}

/// 完整放下封面，四周留底色。缩略图是正方形，方封面的常见情况会正好铺满。
fn compose_pixels(art: Option<&Art>, width: u32, height: u32) -> Option<Vec<u8>> {
    let width = width.max(1);
    let height = height.max(1);
    let mut pixels = vec![0u8; dib_len(width, height)?];
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.copy_from_slice(&BACKGROUND);
    }

    let Some(art) = art else {
        return Some(pixels);
    };
    if art.width == 0 || art.height == 0 {
        return Some(pixels);
    }
    let Some(source) =
        ImageBuffer::<Rgba<u8>, _>::from_raw(art.width, art.height, art.bgra.as_slice())
    else {
        return Some(pixels);
    };

    let scale = (width as f32 / art.width as f32).min(height as f32 / art.height as f32);
    let fitted_width = ((art.width as f32 * scale).round() as u32).clamp(1, width);
    let fitted_height = ((art.height as f32 * scale).round() as u32).clamp(1, height);
    let left = (width - fitted_width) / 2;
    let top = (height - fitted_height) / 2;
    let fitted = image::imageops::resize(
        &source,
        fitted_width,
        fitted_height,
        image::imageops::FilterType::Triangle,
    );

    for (x, y, pixel) in fitted.enumerate_pixels() {
        let alpha = u32::from(pixel[3]);
        if alpha == 0 {
            continue;
        }
        let inverse = 255 - alpha;
        let index = (((top + y) * width + left + x) * 4) as usize;
        for channel in 0..3 {
            pixels[index + channel] = ((u32::from(pixel[channel]) * alpha
                + u32::from(pixels[index + channel]) * inverse)
                / 255) as u8;
        }
        pixels[index + 3] = 255;
    }

    Some(pixels)
}

fn bitmap_info(width: u32, height: u32) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width.cast_signed(),
            biHeight: -height.cast_signed(),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    }
}

fn create_dib(width: u32, height: u32, pixels: &[u8]) -> Option<HBITMAP> {
    // DIB 一行是 `width * 4` 字节，32 位像素无需额外对齐；用 `checked_mul` 避免
    // 大尺寸或 32 位平台上的长度回绕。只拷贝 DIB 实际需要的字节数，调用方传入
    // 带 padding 的超长切片也不会写穿 GDI 缓冲区。
    let expected = dib_len(width, height)?;
    if pixels.len() < expected {
        return None;
    }
    unsafe {
        let info = bitmap_info(width, height);
        let mut bits: *mut c_void = ptr::null_mut();
        let bitmap = CreateDIBSection(
            None,
            &raw const info,
            DIB_RGB_COLORS,
            &raw mut bits,
            None,
            0,
        )
        .ok()?;
        if bits.is_null() {
            let _ = DeleteObject(bitmap.into());
            return None;
        }
        // SAFETY: `CreateDIBSection` 已按 `width * height * 4` 分配像素，`expected`
        // 用 `checked_mul` 验证且不超过分配长度，源切片也至少有 `expected` 字节。
        ptr::copy_nonoverlapping(pixels.as_ptr(), bits.cast::<u8>(), expected);
        Some(bitmap)
    }
}

/// 只分配画布，内容交给 `PrintWindow` 画。返回值同时带出像素指针，供回放缓存拷贝。
fn create_blank_dib(width: u32, height: u32) -> Option<(HBITMAP, *mut c_void)> {
    unsafe {
        let info = bitmap_info(width, height);
        let mut bits: *mut c_void = ptr::null_mut();
        let bitmap = CreateDIBSection(
            None,
            &raw const info,
            DIB_RGB_COLORS,
            &raw mut bits,
            None,
            0,
        )
        .ok()?;
        if bits.is_null() {
            let _ = DeleteObject(bitmap.into());
            return None;
        }
        Some((bitmap, bits))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct IconStyle {
    px: u32,
    rgb: [u8; 3],
}

impl IconStyle {
    fn system(px: u32) -> Self {
        let mut contrast = HIGHCONTRASTW {
            cbSize: size_of::<HIGHCONTRASTW>() as u32,
            ..Default::default()
        };
        let rgb = unsafe {
            let result = SystemParametersInfoW(
                SPI_GETHIGHCONTRAST,
                contrast.cbSize,
                Some((&raw mut contrast).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            );
            // SPI_GETHIGHCONTRAST returns a system-owned scheme pointer. Only read the flags.
            if result.is_ok() && (contrast.dwFlags & HCF_HIGHCONTRASTON) == HCF_HIGHCONTRASTON {
                let [red, green, blue, _] = GetSysColor(COLOR_BTNTEXT).to_le_bytes();
                [red, green, blue]
            } else {
                [255; 3]
            }
        };
        Self { px, rgb }
    }
}

fn refresh_icons(hwnd: HWND, shared: &Shared, px: u32) {
    let style = IconStyle::system(px);
    let previous = lock(&shared.buttons).icon_style;
    if style != previous
        && let Some(icons) = Icons::load(style)
    {
        let mut shell = lock(&shared.buttons);
        shell.icons = Rc::new(icons);
        shell.icon_style = style;
        drop(shell);
        sync_buttons(hwnd, shared);
    }
}

struct Icons {
    prev: HICON,
    play: HICON,
    pause: HICON,
    next: HICON,
    heart: HICON,
    heart_filled: HICON,
}

impl Icons {
    fn load(style: IconStyle) -> Option<Self> {
        let sources = [
            PREV_PNG,
            PLAY_PNG,
            PAUSE_PNG,
            NEXT_PNG,
            HEART_PNG,
            HEART_FILLED_PNG,
        ];
        let mut loaded = Vec::with_capacity(sources.len());
        for source in sources {
            if let Some(icon) = icon_from_png(source, style) {
                loaded.push(icon);
            } else {
                for icon in loaded {
                    unsafe {
                        let _ = DestroyIcon(icon);
                    }
                }
                return None;
            }
        }
        Some(Self {
            prev: loaded[0],
            play: loaded[1],
            pause: loaded[2],
            next: loaded[3],
            heart: loaded[4],
            heart_filled: loaded[5],
        })
    }
}

impl Drop for Icons {
    fn drop(&mut self) {
        for icon in [
            self.prev,
            self.play,
            self.pause,
            self.next,
            self.heart,
            self.heart_filled,
        ] {
            unsafe {
                let _ = DestroyIcon(icon);
            }
        }
    }
}

/// 单色位图（1 bpp）的行步长。`CreateBitmap` 要求每行按 16 位 WORD 对齐，
/// 即 `ceil(px / 16) * 2` 字节；用 `ceil(px / 8)` 会少分配最多一半，导致 GDI 越界读。
fn mono_bitmap_stride(px: u32) -> usize {
    (px as usize).div_ceil(16) * 2
}

/// 32 位 DIB 的像素字节数。超出 `usize` 时返回 `None`，调用方按失败处理。
fn dib_len(width: u32, height: u32) -> Option<usize> {
    (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)
}

fn icon_from_png(bytes: &[u8], style: IconStyle) -> Option<HICON> {
    let IconStyle {
        px,
        rgb: [red, green, blue],
    } = style;
    let source = image::load_from_memory(bytes).ok()?.to_rgba8();
    let source = image::imageops::resize(&source, px, px, image::imageops::FilterType::Lanczos3);
    // 按 alpha 预乘前景色，任务栏负责绘制按钮底色。
    let mut pixels = vec![0u8; px as usize * px as usize * 4];
    for (index, pixel) in source.pixels().enumerate() {
        let alpha = pixel[3];
        let premultiply = |channel| ((u16::from(channel) * u16::from(alpha) + 127) / 255) as u8;
        pixels[index * 4..index * 4 + 4].copy_from_slice(&[
            premultiply(blue),
            premultiply(green),
            premultiply(red),
            alpha,
        ]);
    }
    let color = create_dib(px, px, &pixels)?;
    let mask_bytes = vec![0u8; mono_bitmap_stride(px) * px as usize];

    unsafe {
        let mask = CreateBitmap(
            px.cast_signed(),
            px.cast_signed(),
            1,
            1,
            Some(mask_bytes.as_ptr().cast()),
        );
        if mask.is_invalid() {
            let _ = DeleteObject(color.into());
            return None;
        }
        let info = ICONINFO {
            fIcon: TRUE,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask,
            hbmColor: color,
        };
        let icon = CreateIconIndirect(&raw const info).ok();
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(mask.into());
        icon
    }
}

#[cfg(test)]
mod tests;
