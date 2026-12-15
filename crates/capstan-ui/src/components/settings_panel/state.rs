use std::sync::Arc;

use capstan_plugin_host::PluginHostManager;

use super::appearance::*;
use super::audio::*;
use super::*;

/// Windows 路径大小写不敏感，且可能带 `\\?\` 前缀；比较前统一归一化，
/// 否则同一目录写成不同大小写时会被误判成父子关系。
#[cfg(windows)]
fn comparable_path(path: &std::path::Path) -> std::path::PathBuf {
    let text = path.to_string_lossy();
    let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
    std::path::PathBuf::from(text.to_lowercase())
}

#[cfg(not(windows))]
fn comparable_path(path: &std::path::Path) -> std::path::PathBuf {
    path.to_path_buf()
}

pub struct SettingsPanel {
    capabilities: Option<capstan_audio::capabilities::Capabilities>,
    probing: bool,
    probe_generation: u64,
    pub(super) settings: Entity<SettingsEntity>,
    /// 主题包安装输入框与状态。
    pub(super) theme_input: Entity<InputState>,
    pub(super) installing_theme: bool,
    pub(super) theme_install_status: Option<String>,
    pub(super) install_task: Option<Task<()>>,
    /// 插件宿主引用，用于在设置页统一管理插件列表、安装升级与单插件二级配置页。
    pub(super) plugin_host: Option<Arc<PluginHostManager>>,
    /// 设置页内的插件管理与单插件配置草稿状态。
    pub(super) plugins: plugins::PluginsState,
    /// 拖放主题包或插件包到设置页时的悬停高亮态。
    pub(super) drop_active: bool,
    /// 根视图推入的只读快照，包含输出格式、窗口宽度与曲库统计。
    pub(super) snapshot: SettingsSnapshot,
    /// 正在把旧缓存迁移到新位置；期间禁用迁移与清理按钮，避免并发操作。
    pub(super) cache_moving: bool,
    /// 正在主动清理缓存；期间禁用迁移与清理按钮，避免并发操作。
    pub(super) cache_clearing: bool,
    /// 最近一次统计到的磁盘缓存占用；`None` 表示尚未统计完成。
    pub(super) cache_usage: Option<CacheUsage>,
    /// 最近一次缓存迁移或清理的结果说明。
    pub(super) cache_status: Option<String>,
    /// 缓存迁移的后台任务，持有它才不会被提前回收。
    pub(super) cache_task: Option<Task<()>>,
    /// 缓存占用统计的后台任务，持有它才不会被提前回收。
    pub(super) cache_usage_task: Option<Task<()>>,
    /// 缓存上限滑块拖动中的预览值；松手时才落盘并下发。
    pub(super) cache_budget_drag: Option<CacheBudget>,
    pub(super) cache_slider_hovered: bool,
    pub(super) cache_slider_bounds: Option<Bounds<Pixels>>,
    /// 快捷键卡的展开态，本地状态、不落盘。
    pub(super) shortcuts_open: bool,
    /// 面板整块可纵向滚动，矮窗口下「导入」以下会被裁掉。
    /// gpui 不绘制滚动条，需自行叠加一条（见 `common::scroll::scrollbar`）；句柄必须常驻，每帧新建等于归零。
    pub(super) scroll: ScrollHandle,
    pub(super) _subs: Vec<Subscription>,
}

impl EventEmitter<SettingsPanelEvent> for SettingsPanel {}

impl SettingsPanel {
    pub fn new(
        settings: Entity<SettingsEntity>,
        snapshot: SettingsSnapshot,
        plugin_host: Option<Arc<PluginHostManager>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let theme_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("https://github.com/user/repo 或 github:user/repo")
        });
        let plugins = plugins::PluginsState::new(plugin_host.as_deref(), window, cx);
        let sub = cx.observe(&settings, |_, _, cx| cx.notify());
        let mut panel = Self {
            capabilities: None,
            probing: false,
            probe_generation: 0,
            settings,
            theme_input,
            installing_theme: false,
            theme_install_status: None,
            install_task: None,
            plugin_host,
            plugins,
            drop_active: false,
            snapshot,
            cache_moving: false,
            cache_clearing: false,
            cache_usage: None,
            cache_status: None,
            cache_task: None,
            cache_usage_task: None,
            cache_budget_drag: None,
            cache_slider_hovered: false,
            cache_slider_bounds: None,
            shortcuts_open: false,
            scroll: ScrollHandle::new(),
            _subs: vec![sub],
        };
        panel.probe_device(cx);
        panel
    }

    /// 后台安装主题包。输入可以是仓库链接或直链，也可以是本地目录或包文件路径。
    pub(super) fn install_theme(&mut self, cx: &mut Context<Self>) {
        if self.installing_theme {
            return;
        }
        let input = self.theme_input.read(cx).value().trim().to_owned();
        if input.is_empty() {
            self.theme_install_status = Some("请先填写仓库链接".to_owned());
            cx.notify();
            return;
        }
        let remote = input.starts_with("http://")
            || input.starts_with("https://")
            || input.starts_with("github:")
            || input.starts_with("gitlab:")
            || input.starts_with("codeberg:")
            || input.starts_with("gitea:");
        self.start_theme_install(input, remote, cx);
    }

    /// 调起系统文件或目录选择器导入本地主题包。
    pub(super) fn pick_local_theme(&mut self, cx: &mut Context<Self>) {
        if self.installing_theme {
            return;
        }
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: true,
            multiple: false,
            prompt: Some(SharedString::from("导入主题")),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            if let Some(path) = paths.into_iter().next() {
                let _ = this.update(cx, |panel, cx| {
                    panel.install_theme_from_local_path(&path, cx);
                });
            }
        })
        .detach();
    }

    pub(super) fn install_theme_from_local_path(
        &mut self,
        path: &std::path::Path,
        cx: &mut Context<Self>,
    ) {
        if self.installing_theme {
            return;
        }
        if self.snapshot.active_plugin_id.is_some() {
            cx.emit(SettingsPanelEvent::SelectPlugin(None));
        }
        self.start_theme_install(path.to_string_lossy().into_owned(), false, cx);
    }

    /// 检查已安装主题包的远程更新（依据 `source.json` 溯源记录）。
    pub(super) fn check_theme_update(&mut self, theme_id: &str, cx: &mut Context<Self>) {
        if self.installing_theme {
            return;
        }
        let Some(installed) = self
            .settings
            .read(cx)
            .theme_catalog()
            .find(theme_id)
            .cloned()
        else {
            return;
        };
        let current_version = installed.version();
        let pkg_root = installed.package.root().to_path_buf();
        let record = match capstan_pkg::SourceRecord::load(&pkg_root) {
            Ok(Some(record)) => record,
            Ok(None) => {
                self.theme_install_status = Some(format!(
                    "「{}」为本地导入主题，无远端来源记录",
                    installed.name()
                ));
                cx.notify();
                return;
            }
            Err(error) => {
                self.theme_install_status = Some(format!("读取来源记录失败：{error}"));
                cx.notify();
                return;
            }
        };
        let Some(themes_root) = crate::theme::runtime::themes_dir() else {
            self.theme_install_status = Some("没有可写的主题目录".to_owned());
            cx.notify();
            return;
        };
        self.installing_theme = true;
        self.theme_install_status = Some(format!("正在检查「{}」更新…", installed.name()));
        let settings = self.settings.clone();
        let executor = cx.background_executor().clone();
        let repo_url = record.repo_url;
        let target_id = theme_id.to_owned();
        let theme_name = installed.name().to_owned();
        self.install_task = Some(cx.spawn(async move |this, cx| {
            let result = executor
                .spawn(
                    async move { capstan_pkg::install_themes_from_link(&repo_url, &themes_root) },
                )
                .await;
            let _ = this.update(cx, |panel, cx| {
                panel.installing_theme = false;
                match result {
                    Ok(updated) => {
                        let matched = updated.iter().find(|t| t.id == target_id);
                        if let Some(theme) = matched {
                            if theme.version == current_version {
                                panel.theme_install_status = Some(format!(
                                    "「{theme_name}」已是最新版本（v{current_version}）"
                                ));
                            } else {
                                panel.theme_install_status =
                                    Some(format!("「{theme_name}」已更新至 v{}", theme.version));
                            }
                        } else {
                            panel.theme_install_status = Some(format!("「{theme_name}」检查完成"));
                        }
                        settings.update(cx, |settings, cx| {
                            settings.refresh_theme_catalog(cx);
                            settings.set_theme(target_id, None, cx);
                        });
                    }
                    Err(error) => {
                        panel.theme_install_status = Some(format!("检查更新失败：{error}"));
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn start_theme_install(&mut self, input: String, remote: bool, cx: &mut Context<Self>) {
        let Some(root) = crate::theme::runtime::themes_dir() else {
            self.theme_install_status = Some("没有可写的主题目录".to_owned());
            cx.notify();
            return;
        };
        self.installing_theme = true;
        self.theme_install_status = Some(if remote {
            "正在下载并校验…".to_owned()
        } else {
            "正在校验并复制…".to_owned()
        });
        let settings = self.settings.clone();
        let executor = cx.background_executor().clone();
        self.install_task = Some(cx.spawn(async move |this, cx| {
            let result = executor
                .spawn(async move {
                    if remote {
                        capstan_pkg::install_themes_from_link(&input, &root)
                    } else {
                        capstan_pkg::install_theme_from_path(&input, &root).map(|theme| vec![theme])
                    }
                })
                .await;
            let _ = this.update(cx, |panel, cx| {
                panel.installing_theme = false;
                match result {
                    Ok(installed) => {
                        let names: Vec<String> = installed
                            .iter()
                            .map(|theme| format!("{} {}", theme.id, theme.version))
                            .collect();
                        panel.theme_install_status = Some(format!(
                            "已安装 {} 个主题：{}",
                            installed.len(),
                            names.join("、")
                        ));
                        if let Some(last) = installed.last() {
                            let id = last.id.clone();
                            settings.update(cx, |settings, cx| {
                                settings.refresh_theme_catalog(cx);
                                settings.set_theme(id, None, cx);
                            });
                        }
                    }
                    Err(error) => {
                        panel.theme_install_status = Some(format!("安装失败：{error}"));
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// 根视图在播放、外壳或曲库变化时推入新快照；内容不变则不重绘。
    fn probe_device(&mut self, cx: &mut Context<Self>) {
        self.capabilities = None;
        self.probing = false;
        self.probe_generation = self.probe_generation.wrapping_add(1);
        let generation = self.probe_generation;
        if !cfg!(windows) || !self.snapshot.nav_is_settings {
            return;
        }
        let Some(id) = self.snapshot.endpoint.clone() else {
            return;
        };
        self.probing = true;
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let caps = executor
                .spawn(async move { capstan_audio::capabilities::probe(&id) })
                .await;
            let _ = this.update(cx, |panel, cx| {
                if panel.probe_generation == generation {
                    panel.probing = false;
                    panel.capabilities = caps;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn set_snapshot(&mut self, snapshot: SettingsSnapshot, cx: &mut Context<Self>) {
        if self.snapshot == snapshot {
            return;
        }
        let leaving_settings = !snapshot.nav_is_settings;
        let leaving_plugin_detail = snapshot.active_plugin_id.is_none();
        let changed = self.snapshot.endpoint != snapshot.endpoint
            || self.snapshot.nav_is_settings != snapshot.nav_is_settings;
        self.snapshot = snapshot;
        if changed {
            self.probe_device(cx);
        }
        if leaving_settings {
            self.stop_plugin_account_poll();
            // 离开设置页可能仍保留单插件页目标，若不释放草稿与二维码显存，
            // 再次返回时会因目标相同且草稿未脏而直接早退，展示旧二维码且不重启轮询。
            self.take_plugin_draft_checked(cx);
            self.plugins.draft_dirty = false;
        } else if leaving_plugin_detail {
            self.stop_plugin_account_poll();
            self.take_plugin_draft_checked(cx);
            self.plugins.draft_dirty = false;
        }
        cx.notify();
    }

    pub(super) fn cache_budget_at(&self, x: Pixels) -> CacheBudget {
        let Some(bounds) = self.cache_slider_bounds else {
            return CacheBudget::default();
        };
        budget_from_track(
            f32::from(x),
            f32::from(bounds.origin.x),
            f32::from(bounds.size.width),
        )
    }

    /// 结束缓存上限拖动，松手后统一落盘并同步给封面与流媒体缓存。
    pub(super) fn commit_cache_budget_drag(&mut self, cx: &mut Context<Self>) {
        if let Some(budget) = self.cache_budget_drag.take() {
            self.settings
                .update(cx, |settings, cx| settings.set_cache_budget(budget, cx));
            cx.notify();
        }
    }

    pub(super) fn cache_busy(&self) -> bool {
        self.cache_moving || self.cache_clearing
    }

    /// 后台刷新当前缓存根目录下的磁盘占用统计。
    pub fn refresh_cache_usage(&mut self, cx: &mut Context<Self>) {
        let Some(root) = crate::persist::cache_root() else {
            self.cache_usage = Some(CacheUsage::default());
            cx.notify();
            return;
        };
        let executor = cx.background_executor().clone();
        self.cache_usage_task = Some(cx.spawn(async move |this, cx| {
            let usage = executor
                .spawn(async move { crate::persist::cache_usage(&root) })
                .await;
            let _ = this.update(cx, |panel, cx| {
                panel.cache_usage = Some(usage);
                cx.notify();
            });
        }));
    }

    /// 发出清理缓存意图；实际磁盘清理、索引清空与内存释放由根视图统筹执行。
    pub(super) fn request_clear_cache(&mut self, scope: CacheScope, cx: &mut Context<Self>) {
        if self.cache_busy() {
            return;
        }
        self.cache_clearing = true;
        self.cache_status = Some(format!("正在清理{}…", cache_scope_label(scope)));
        cx.emit(SettingsPanelEvent::ClearCache(scope));
        cx.notify();
    }

    /// 根视图完成缓存清理后回写占用快照与结果文案。
    pub fn finish_cache_clear(
        &mut self,
        usage: Option<CacheUsage>,
        status: String,
        cx: &mut Context<Self>,
    ) {
        self.cache_clearing = false;
        if let Some(usage) = usage {
            self.cache_usage = Some(usage);
        }
        self.cache_status = Some(status);
        cx.notify();
    }

    /// 调起目录选择器换缓存位置。
    pub(super) fn pick_cache_dir(&mut self, cx: &mut Context<Self>) {
        if self.cache_busy() {
            return;
        }
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(SharedString::from("选择缓存位置")),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            if let Some(path) = paths.into_iter().next() {
                let _ = this.update(cx, |panel, cx| panel.start_cache_move(Some(path), cx));
            }
        })
        .detach();
    }

    /// 换缓存位置。先在后台把旧缓存整体迁移过去，成功后才切换根目录并落盘设置；
    /// 失败时根目录不动，缓存仍在原位置可用。
    pub(super) fn start_cache_move(&mut self, target: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.cache_busy() {
            return;
        }
        let Some(from) = crate::persist::cache_root() else {
            self.cache_status = Some("找不到当前的缓存目录，未做改动".to_owned());
            cx.notify();
            return;
        };
        let Some(to) = target.clone().or_else(crate::persist::data_dir) else {
            self.cache_status = Some("找不到默认的数据目录，未做改动".to_owned());
            cx.notify();
            return;
        };
        // 先判断是否就是当前目录，`starts_with` 对相等路径也为真，顺序反了会误报子目录。
        // Windows 下大小写不敏感，统一归一化后再比较。
        let from_cmp = comparable_path(&from);
        let to_cmp = comparable_path(&to);
        if to_cmp == from_cmp {
            self.cache_status = Some("缓存已经在这个目录里".to_owned());
            cx.notify();
            return;
        }
        // 互为父子时迁移会把缓存移入自身目录，目录结构随即损坏，必须先拒绝。
        if to_cmp.starts_with(&from_cmp) || from_cmp.starts_with(&to_cmp) {
            self.cache_status = Some("新位置不能是当前缓存目录本身或其子目录".to_owned());
            cx.notify();
            return;
        }

        self.cache_moving = true;
        self.cache_status = Some("正在迁移缓存…".to_owned());
        let settings = self.settings.clone();
        let executor = cx.background_executor().clone();
        self.cache_task = Some(cx.spawn(async move |this, cx| {
            let result = executor
                .spawn(async move { crate::persist::migrate(&from, &to) })
                .await;
            let _ = this.update(cx, |panel, cx| {
                panel.cache_moving = false;
                match result {
                    Ok(report) => {
                        crate::persist::set_cache_root(target.clone());
                        settings.update(cx, |settings, cx| {
                            settings.set_cache_dir(target.clone(), cx);
                        });
                        panel.cache_status = Some(format!(
                            "已迁移 {} 个文件（{}）",
                            report.files,
                            human_bytes(report.bytes)
                        ));
                        panel.refresh_cache_usage(cx);
                        cx.emit(SettingsPanelEvent::CacheDirChanged);
                    }
                    Err(error) => {
                        panel.cache_status = Some(format!("迁移失败，缓存仍在原位置：{error}"));
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }
}

impl Render for SettingsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_plugin_draft(window, cx);

        let drop_overlay = self.drop_active.then(|| {
            div()
                .absolute()
                .inset(px(theme::GAP_MD))
                .rounded(px(theme::radius_lg()))
                .border_2()
                .border_color(theme::accent())
                .bg(theme::panel().opacity(0.92))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(theme::GAP_SM))
                        .child(icon(Glyph::Folder, 24., theme::accent()))
                        .child(
                            div()
                                .text_size(px(theme::FONT_SUBTITLE))
                                .font_weight(theme::WEIGHT_TITLE)
                                .text_color(theme::text())
                                .child("松开以安装主题包或插件包"),
                        )
                        .child(
                            div()
                                .text_size(px(theme::FONT_CAPTION))
                                .text_color(theme::text_muted())
                                .child("支持 .capstan-theme、.capstan-pkg 压缩包或本地目录"),
                        ),
                )
        });

        let wrap_shell = |header_el: AnyElement,
                          scroll_el: AnyElement,
                          bar_el: AnyElement,
                          cx: &mut Context<Self>| {
            div()
                .flex_1()
                .min_w_0()
                .w_full()
                .h_full()
                .relative()
                .flex()
                .flex_col()
                .on_drag_move::<ExternalPaths>(cx.listener(
                    |this, _: &DragMoveEvent<ExternalPaths>, _window, cx| {
                        cx.stop_propagation();
                        if !this.drop_active {
                            this.drop_active = true;
                            cx.notify();
                        }
                    },
                ))
                .on_file_drop_exit(cx.listener(|this, _event: &FileDropEvent, _window, cx| {
                    if this.drop_active {
                        this.drop_active = false;
                        cx.notify();
                    }
                }))
                .on_drop::<ExternalPaths>(cx.listener(
                    |this, paths: &ExternalPaths, _window, cx| {
                        cx.stop_propagation();
                        this.drop_active = false;
                        if let Some(path) = paths.paths().first() {
                            match plugins::classify_dropped_package(path) {
                                plugins::DroppedPackageKind::Plugin => {
                                    this.install_plugin_from_local_path(path, cx);
                                }
                                plugins::DroppedPackageKind::Theme => {
                                    this.install_theme_from_local_path(path, cx);
                                }
                            }
                        }
                        cx.notify();
                    },
                ))
                .child(header_el)
                .child(scroll_el)
                .child(bar_el)
                .children(drop_overlay)
        };

        if let Some(plugin_id) = self.snapshot.active_plugin_id.clone() {
            let entity = cx.entity();
            let detail_header = self
                .render_plugin_detail_header(&plugin_id, &entity)
                .into_any_element();
            let detail_body = self.render_plugin_detail_body(&plugin_id, cx);
            let scroll_area = div()
                .id("settings-plugin-detail-scroll")
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scroll()
                .track_scroll(&self.plugins.detail_scroll)
                .child(
                    div()
                        .w_full()
                        .max_w(px(CONTENT_MAX_W))
                        .mx_auto()
                        .child(detail_body),
                )
                .into_any_element();
            let bar = crate::common::scroll::scrollbar(
                &self.plugins.detail_scroll,
                "settings-plugin-detail-scrollbar",
            )
            .into_any_element();
            return wrap_shell(detail_header, scroll_area, bar, cx);
        }

        let settings_entity = self.settings.read(cx);
        let settings = settings_entity.settings();
        let catalog = settings_entity.theme_catalog().clone();
        let effective_appearance = settings_entity.effective_appearance();

        // `on_pick` 要求 `'static`，每个闭包各捕获一份句柄克隆，不能共用外层变量。
        let (for_density, for_view, for_recursive) = (
            self.settings.clone(),
            self.settings.clone(),
            self.settings.clone(),
        );
        let (for_panel, for_resume) = (self.settings.clone(), self.settings.clone());
        let (for_smooth, for_output) = (self.settings.clone(), self.settings.clone());
        let for_lyric_size = self.settings.clone();
        let (for_lyrics_auto, for_lyrics_save, for_lyrics_romaji) = (
            self.settings.clone(),
            self.settings.clone(),
            self.settings.clone(),
        );
        let (
            for_mix_enable,
            for_mix_trim,
            for_mix_len,
            for_mix_curve,
            for_mix_beat,
            for_mix_tempo,
            for_mix_low,
            for_mix_loud,
            for_mix_album,
            for_mix_bg,
        ) = (
            self.settings.clone(),
            self.settings.clone(),
            self.settings.clone(),
            self.settings.clone(),
            self.settings.clone(),
            self.settings.clone(),
            self.settings.clone(),
            self.settings.clone(),
            self.settings.clone(),
            self.settings.clone(),
        );

        let density: Picker = Rc::new(move |index: usize, cx: &mut App| {
            let value = if index == 0 {
                Density::Compact
            } else {
                Density::Comfortable
            };
            // 只写设置实体；RootView 统一广播到 shell。
            for_density.update(cx, |this, cx| this.set_density(value, cx));
        });

        // 歌词字号仅持久化；歌词页观察设置实体，并在变更后按新基准重排。
        let lyric_size: Picker = Rc::new(move |index: usize, cx: &mut App| {
            let value = LyricSize::ALL.get(index).copied().unwrap_or_default();
            for_lyric_size.update(cx, |this, cx| this.set_lyric_size(value, cx));
        });
        let lyrics_auto: Picker = Rc::new(move |index: usize, cx: &mut App| {
            for_lyrics_auto.update(cx, |this, cx| this.set_lyrics_auto_fetch(index == 0, cx));
        });
        let lyrics_save: Picker = Rc::new(move |index: usize, cx: &mut App| {
            for_lyrics_save.update(cx, |this, cx| this.set_lyrics_save_to_disk(index == 0, cx));
        });
        let lyrics_romaji: Picker = Rc::new(move |index: usize, cx: &mut App| {
            for_lyrics_romaji.update(cx, |this, cx| this.set_lyrics_show_romaji(index == 0, cx));
        });

        let view: Picker = Rc::new(move |index: usize, cx: &mut App| {
            let value = NavSection::DEFAULT_VIEWS
                .get(index)
                .copied()
                .unwrap_or(NavSection::Tracks);
            for_view.update(cx, |this, cx| this.set_default_view(value, cx));
        });

        let recursive: Picker = Rc::new(move |index: usize, cx: &mut App| {
            let value = index == 0;
            for_recursive.update(cx, |this, cx| this.set_recursive_import(value, cx));
        });

        let for_network = self.settings.clone();
        let network_proxy: Picker = Rc::new(move |index: usize, cx: &mut App| {
            for_network.update(cx, |this, cx| this.set_follow_system_proxy(index == 0, cx));
        });

        // 下面三项是启动时的偏好。改完不动当前界面，否则「收起右面板」会变成一条关不掉的设置。
        let panel: Picker = Rc::new(move |index: usize, cx: &mut App| {
            let value = match index {
                1 => Some(PanelTab::NowPlaying),
                2 => Some(PanelTab::Queue),
                _ => None,
            };
            for_panel.update(cx, |this, cx| this.set_default_panel(value, cx));
        });

        let resume: Picker = Rc::new(move |index: usize, cx: &mut App| {
            for_resume.update(cx, |this, cx| this.set_resume_position(index == 0, cx));
        });

        // 音频线程是另一条线程，落盘之外还需立即把新值发送过去。
        let smooth: Picker = Rc::new(move |index: usize, cx: &mut App| {
            let value = index == 0;
            for_smooth.update(cx, |this, cx| this.set_smooth_device_switch(value, cx));
        });

        let for_dop = self.settings.clone();
        let dop: Picker = Rc::new(move |index: usize, cx: &mut App| {
            for_dop.update(cx, |this, cx| this.set_dop(index == 1, cx));
        });
        let output: Picker = Rc::new(move |index: usize, cx: &mut App| {
            let exclusive = index == 0;
            for_output.update(cx, |this, cx| this.set_exclusive_output(exclusive, cx));
        });

        let mix_enable: Picker = Rc::new(move |index: usize, cx: &mut App| {
            let enabled = index == 0;
            for_mix_enable.update(cx, |this, cx| {
                this.edit_auto_mix(cx, |m| m.enabled = enabled);
            });
        });
        let mix_trim: Picker = Rc::new(move |index: usize, cx: &mut App| {
            let level = TrimLevel::ALL
                .get(index)
                .copied()
                .unwrap_or(TrimLevel::Light);
            for_mix_trim.update(cx, |this, cx| {
                this.edit_auto_mix(cx, |m| m.trim = level);
            });
        });
        let mix_len: Picker = Rc::new(move |index: usize, cx: &mut App| {
            let length = TransitionLength::ALL
                .get(index)
                .copied()
                .unwrap_or(TransitionLength::Medium);
            for_mix_len.update(cx, |this, cx| {
                this.edit_auto_mix(cx, |m| m.length = length);
            });
        });
        let mix_curve: Picker = Rc::new(move |index: usize, cx: &mut App| {
            let preset = CurvePreset::BUILTINS
                .get(index)
                .copied()
                .unwrap_or(CurvePreset::EqualPower);
            for_mix_curve.update(cx, |this, cx| {
                this.edit_auto_mix(cx, |m| m.curve = preset);
            });
        });
        let mix_beat: Picker = Rc::new(move |index: usize, cx: &mut App| {
            for_mix_beat.update(cx, |this, cx| {
                this.edit_auto_mix(cx, |m| m.beat_match = index == 0);
            });
        });
        let mix_tempo: Picker = Rc::new(move |index: usize, cx: &mut App| {
            for_mix_tempo.update(cx, |this, cx| {
                this.edit_auto_mix(cx, |m| m.tempo_sync = index == 0);
            });
        });
        let mix_low: Picker = Rc::new(move |index: usize, cx: &mut App| {
            for_mix_low.update(cx, |this, cx| {
                this.edit_auto_mix(cx, |m| m.low_swap = index == 0);
            });
        });
        let mix_loud: Picker = Rc::new(move |index: usize, cx: &mut App| {
            for_mix_loud.update(cx, |this, cx| {
                this.edit_auto_mix(cx, |m| m.loudness_match = index == 0);
            });
        });
        let mix_album: Picker = Rc::new(move |index: usize, cx: &mut App| {
            for_mix_album.update(cx, |this, cx| {
                this.edit_auto_mix(cx, |m| m.respect_album_continuity = index == 0);
            });
        });
        let mix_bg: Picker = Rc::new(move |index: usize, cx: &mut App| {
            for_mix_bg.update(cx, |this, cx| {
                this.edit_auto_mix(cx, |m| m.background_analyze = index == 0);
            });
        });

        // 根视图已经把「中心区是否够宽」算进快照，面板不接触外壳实体。
        let wide = self.snapshot.wide;

        let appearance_section = section("Appearance", "外观")
            .child(block_row(installed_theme_grid(
                &catalog,
                &settings.theme_id,
                settings.theme_variant.as_deref(),
                effective_appearance,
                wide,
                self.theme_install_status.as_deref(),
                &self.settings,
                &cx.entity(),
            )))
            .child(block_row(theme_config_card(
                &settings,
                &catalog,
                effective_appearance,
                &self.settings,
            )));
        let list_section = section("List", "列表").child(choice_row(
            window,
            cx,
            Glyph::List,
            "行密度",
            &[
                ("紧凑", settings.density == Density::Compact),
                ("舒适", settings.density == Density::Comfortable),
            ],
            &density,
        ));
        // 字号只影响歌词页。整列不再按窗口宽度自动降档，窄窗口靠折行消化。
        let mut lyrics_section = section("Lyrics", "歌词").child(choice_row(
            window,
            cx,
            Glyph::Lyrics,
            "字号",
            &LyricSize::ALL.map(|size| (size.label(), settings.lyric_size == size)),
            &lyric_size,
        ));
        lyrics_section = lyrics_section
            .child(choice_row(
                window,
                cx,
                Glyph::Search,
                "自动获取歌词",
                &[("开启", settings.lyrics_auto_fetch), ("关闭", !settings.lyrics_auto_fetch)],
                &lyrics_auto,
            ))
            .child(lyrics_providers_row(
                window,
                cx,
                &self.settings,
                &settings.lyrics_providers,
            ))
            .child(choice_row(
                window,
                cx,
                Glyph::Folder,
                "保存到音频旁",
                &[("开启", settings.lyrics_save_to_disk), ("关闭", !settings.lyrics_save_to_disk)],
                &lyrics_save,
            ))
            .child(choice_row(
                window,
                cx,
                Glyph::Lyrics,
                "显示罗马音",
                &[("开启", settings.lyrics_show_romaji), ("关闭", !settings.lyrics_show_romaji)],
                &lyrics_romaji,
            ))
            .child(block_row(
                div()
                    .text_size(px(theme::FONT_CAPTION))
                    .text_color(theme::text_muted())
                    .child("仅在本地没有歌词时联网搜索。搜索只发送曲名、艺术家、专辑和时长，不会上传音频文件或本地路径。"),
            ));
        let startup_section = section("Startup", "启动")
            .child(choice_row(
                window,
                cx,
                Glyph::Home,
                "默认视图",
                &NavSection::DEFAULT_VIEWS
                    .map(|section| (section.label(), settings.default_view == section)),
                &view,
            ))
            .child(choice_row(
                window,
                cx,
                Glyph::PanelRight,
                "右面板",
                &[
                    ("收起", settings.default_panel.is_none()),
                    (
                        "现在播放",
                        settings.default_panel == Some(PanelTab::NowPlaying),
                    ),
                    ("播放队列", settings.default_panel == Some(PanelTab::Queue)),
                ],
                &panel,
            ))
            .child(choice_row(
                window,
                cx,
                Glyph::Clock,
                "上次播放",
                &[
                    ("接着播", settings.resume_position),
                    ("每次从头", !settings.resume_position),
                ],
                &resume,
            ));
        let carriers = self.capabilities.as_ref().map_or_default(dop_carriers);
        let can_toggle_dop = cfg!(windows)
            && !carriers.is_empty()
            && settings.exclusive_output
            && settings.preferred_device.is_some()
            && settings.preferred_device == self.snapshot.endpoint;
        let dop_enabled = can_toggle_dop && settings.preferred_device == settings.dop_device;
        let audio_status = audio_status_card(
            &AudioStatusState {
                capabilities: self.capabilities.as_ref(),
                probing: self.probing,
                exclusive_output: self.snapshot.exclusive_output,
                output_detail: &self.snapshot.output_detail,
                can_toggle_dop,
                dop_enabled,
            },
            &carriers,
        );
        let audio_section = section("Audio", "音频")
            .child(choice_row(
                window,
                cx,
                Glyph::VolumeHigh,
                "输出模式",
                &[
                    ("独占", settings.exclusive_output),
                    ("共享", !settings.exclusive_output),
                ],
                &output,
            ))
            .child(choice_row(
                window,
                cx,
                Glyph::Devices,
                "切换输出设备",
                &[
                    ("平滑过渡", settings.smooth_device_switch),
                    ("直接切换", !settings.smooth_device_switch),
                ],
                &smooth,
            ))
            .when(can_toggle_dop, |section| {
                section.child(dop_choice_row(window, cx, dop_enabled, &dop))
            })
            .children(audio_status.map(block_row));
        let mix = &settings.auto_mix;
        let mut automix_section = section("Auto-Mix", "自动混音").child(choice_row(
            window,
            cx,
            Glyph::Shuffle,
            "启用自动混音",
            &[("开启", mix.enabled), ("关闭", !mix.enabled)],
            &mix_enable,
        ));
        if mix.enabled {
            automix_section = automix_section
                .child(super::automix::mix_style_row(mix.style, &self.settings))
                .child(choice_row(
                    window,
                    cx,
                    Glyph::SkipForward,
                    "裁剪尾奏程度",
                    &TrimLevel::ALL.map(|lvl| (lvl.label(), mix.trim == lvl)),
                    &mix_trim,
                ))
                .child(choice_row(
                    window,
                    cx,
                    Glyph::Clock,
                    "过渡长度",
                    &[
                        ("短", mix.length == TransitionLength::Short),
                        ("中", mix.length == TransitionLength::Medium),
                        ("长", mix.length == TransitionLength::Long),
                    ],
                    &mix_len,
                ))
                .child(choice_row(
                    window,
                    cx,
                    Glyph::Music,
                    "默认曲线",
                    &CurvePreset::BUILTINS.map(|p| (p.label(), mix.curve == p)),
                    &mix_curve,
                ))
                .child(block_row(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(theme::GAP_MD))
                        .child(
                            div()
                                .text_size(px(theme::FONT_CAPTION))
                                .text_color(theme::text_muted())
                                .child("曲线预览（黑/白为前曲淡出，青色为后曲淡入）"),
                        )
                        .child(crate::components::mix_editor::curve_preview(mix.curve)),
                ))
                .child(choice_row(
                    window,
                    cx,
                    Glyph::Play,
                    "对拍混音",
                    &[("开启", mix.beat_match), ("关闭", !mix.beat_match)],
                    &mix_beat,
                ))
                .child(choice_row(
                    window,
                    cx,
                    Glyph::SmartMix,
                    "变速对拍",
                    &[("开启", mix.tempo_sync), ("关闭", !mix.tempo_sync)],
                    &mix_tempo,
                ))
                .child(choice_row(
                    window,
                    cx,
                    Glyph::VolumeLow,
                    "低频交换",
                    &[("开启", mix.low_swap), ("关闭", !mix.low_swap)],
                    &mix_low,
                ))
                .child(choice_row(
                    window,
                    cx,
                    Glyph::VolumeHigh,
                    "响度匹配",
                    &[("开启", mix.loudness_match), ("关闭", !mix.loudness_match)],
                    &mix_loud,
                ))
                .child(choice_row(
                    window,
                    cx,
                    Glyph::Album,
                    "尊重专辑连续性",
                    &[
                        ("开启", mix.respect_album_continuity),
                        ("关闭", !mix.respect_album_continuity),
                    ],
                    &mix_album,
                ))
                .child(choice_row(
                    window,
                    cx,
                    Glyph::Folder,
                    "后台分析整库",
                    &[
                        ("开启", mix.background_analyze),
                        ("关闭", !mix.background_analyze),
                    ],
                    &mix_bg,
                ));
        }
        let import_section = section("Import", "导入")
            .child(choice_row(
                window,
                cx,
                Glyph::Folder,
                "文件夹",
                &[
                    ("含子目录", settings.recursive_import),
                    ("仅顶层", !settings.recursive_import),
                ],
                &recursive,
            ))
            .child(block_row(roots_block(&self.snapshot.library, window, cx)));

        let network_section = section("Network", "网络").child(choice_row(
            window,
            cx,
            Glyph::Devices,
            "系统代理（重启生效）",
            &[
                ("跟随系统", settings.follow_system_proxy),
                ("始终直连", !settings.follow_system_proxy),
            ],
            &network_proxy,
        ));

        let shown_cache_budget = self.cache_budget_drag.unwrap_or(settings.cache_budget);
        let cache_slider_active = self.cache_slider_hovered || self.cache_budget_drag.is_some();
        let body = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(theme::GAP_XL + theme::GAP_SM))
            // 右边多留一档。滚动条叠在滚动区上，不避让会压在数字和路径上。
            .p(px(theme::PAGE_PAD))
            .child(appearance_section)
            .child(plugins::plugins_section(self, &cx.entity()))
            .child(list_section)
            .child(lyrics_section)
            .child(startup_section)
            .child(audio_section)
            .child(automix_section)
            .child(import_section)
            .child(network_section)
            .child(data_section(
                &self.snapshot.library,
                CacheSectionState {
                    budget: shown_cache_budget,
                    slider_active: cache_slider_active,
                    custom_dir: settings.cache_dir.as_deref(),
                    usage: self.cache_usage,
                    moving: self.cache_moving,
                    clearing: self.cache_clearing,
                    status: self.cache_status.as_deref(),
                },
                window,
                cx,
            ))
            .child(shortcuts_section(wide, self.shortcuts_open, cx));

        // 内容比窗口高时会被裁掉且够不着，所以整块可滚；`track_scroll` 同时是滚动条读偏移量的来源。
        // 左轨与曲库、首页对齐（都从 `PAGE_PAD` 起），但整行不铺到右边缘：
        // 设置是「标签 + 控件」的行，拉满一屏之后中间会空出七八百像素，阅读负担比收窄更大。
        let scroll_area = div()
            .id("settings-scroll")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(
                div()
                    .w_full()
                    .max_w(px(CONTENT_MAX_W))
                    .mx_auto()
                    .child(body),
            )
            .into_any_element();

        let overview_header = header(&cx.entity()).into_any_element();
        let bar =
            crate::common::scroll::scrollbar(&self.scroll, "settings-scrollbar").into_any_element();
        wrap_shell(overview_header, scroll_area, bar, cx)
    }
}
