//! 导入流程，开对话框 → 记下曲库根 → 起扫描线程 → 分批读标签 → 入队。
//! 扫描在后台线程跑，主线程每 `SCAN_FLUSH_INTERVAL` 收一批、每拍只 `notify` 一次。
//! 补扫走同一条路，只是先按库里已有的 id 筛一遍，已有的曲目不再读标签。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use capstan_core::{
    CachedStamp, Playlist, ScanContext, Track, TrackId, TrackSource, artist_key, plan_scan,
    scan_plan_into_tracks_with, sibling_index,
};

use crate::platform::*;

use super::{LibraryEntity, LibraryEvent};

/// 扫描过程中每批之间回主线程的间隔。
const SCAN_FLUSH_INTERVAL: Duration = Duration::from_millis(80);
/// 扫描期间分组与检索缓存的最短失效间隔。每批失效意味着整库重分组与小写化，
/// 48k 曲单批的派生开销可达 50 ms；节流后派生视图最多滞后一个间隔，结束强制失效兜底。
pub(super) const IMPORT_INVALIDATE_INTERVAL: Duration = Duration::from_millis(500);
/// 每读多少首回传一批。
const SCAN_CHUNK: usize = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScanProgress {
    /// 已经读完标签的曲目数。
    pub found: usize,
    /// 这一轮真正要读的曲目数，即进度分母。`0` 表示目录还没走完、分母还不明。
    /// 不能用 `total_files`。补扫时磁盘上有 1200 首、库里已有 1195 首，
    /// 分母写 1200 会被读成「还剩 1195 首没处理」。
    pub total: usize,
}

/// 后台线程回主线程的三条消息。
enum ScanTick {
    /// 目录走完了，一共这么多音频文件（含已经在库的）。总数先报，界面才知道规模。
    Found(usize),
    /// 筛掉库里已有的之后，这一轮实际要读的份数，即进度分母。
    ToRead(usize),
    /// 补扫走完目录后发现已经不在磁盘上的曲目。用这一趟目录遍历一并核对，
    /// 不再对整库逐条 stat。
    Vanished(Vec<TrackId>),
    Tracks(Vec<Track>),
}

/// 一次扫描的意图。
struct ScanRequest {
    /// 要扫的路径。目录递归展开，文件按单首收。
    inputs: Vec<PathBuf>,
    /// 只读库里没有的文件。补扫用，已经入库的不再读一遍标签。
    fresh_only: bool,
    /// 不看文件指纹，每一首都重读。只由「重读全部标签」置位。
    /// 文件没动但标签被外部编辑器改过时，只有这条路能把改动带回来。
    force: bool,
    /// 启动补扫，没有新增就不打扰用户。
    quiet: bool,
}

impl LibraryEntity {
    pub fn set_recursive(&mut self, recursive: bool, cx: &mut Context<Self>) {
        if self.catalog_state.recursive.get() != recursive {
            self.catalog_state.recursive.set(recursive);
            self.emit_catalog(cx);
        }
    }

    pub fn recursive(&self) -> bool {
        self.catalog_state.recursive.get()
    }

    pub fn scanning(&self) -> Option<ScanProgress> {
        *self.catalog_state.scanning.borrow()
    }

    /// 已记住的音乐目录。设置页要列出来，重扫从这里出发。
    pub fn roots(&self) -> Vec<PathBuf> {
        self.catalog_state.roots.borrow().items().to_vec()
    }

    pub fn open_dialog(&mut self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: true,
            multiple: true,
            // 这个串是确定按钮的文案（Windows 走 `SetOkButtonLabel`）。
            // 写长了整颗按钮被撑满一行；Windows 的目录选择器本来也只能一次选一个。
            prompt: Some(SharedString::from("导入")),
        });

        cx.spawn(async move |this, cx| {
            // 外层 Result 是「对话框能不能开」，内层是「用户选了什么」
            let Ok(result) = receiver.await else {
                return;
            };
            match result {
                Ok(Some(paths)) if !paths.is_empty() => {
                    this.update(cx, |this, cx| this.import(paths, cx)).ok();
                }
                Ok(_) => {}
                Err(err) => {
                    let message = format!("打开文件选择器失败：{err}");
                    this.update(cx, |_, cx| cx.emit(LibraryEvent::Failed(message)))
                        .ok();
                }
            }
        })
        .detach();
    }

    /// 导入一批路径（对话框、拖放、命令行）。目录同时记录为曲库根，后续补扫从这里出发。
    pub fn import(&mut self, inputs: Vec<PathBuf>, cx: &mut Context<Self>) {
        if inputs.is_empty() {
            return;
        }
        self.remember_roots(&inputs);
        self.start_scan(
            ScanRequest {
                inputs,
                fresh_only: false,
                force: false,
                quiet: false,
            },
            cx,
        );
    }

    /// 重读全部曲目的标签。与 [`Self::rescan`] 不同。后者只补入新文件，已在库的曲目不动；
    /// 这里不看指纹，每首重新解析容器。标签在 Capstan 之外被修改（其它编辑器、脚本、重新下载）时，只有这里能把改动带回来。
    /// 手改过的字段不受影响，见 [`capstan_core::Track::keep_manual`]。
    pub fn refresh_tags(&mut self, cx: &mut Context<Self>) {
        // 首屏还在后台读盘时曲库是空的，这时候刷新等于什么都没做。
        if self.catalog_state.loading.get() {
            return;
        }
        // CUE 子轨要刷新的是它所属的 `.cue`，而不是共用的音频文件：
        // 把音频路径传下去会被当成「整轨一首」，在子轨旁边多出一份整轨。
        let mut seen = HashSet::new();
        let paths: Vec<PathBuf> = self
            .playlist
            .tracks()
            .iter()
            .filter_map(|track| {
                let target = track.cue_path().unwrap_or(&track.path).to_path_buf();
                seen.insert(target.clone()).then_some(target)
            })
            .collect();
        if paths.is_empty() {
            return;
        }
        self.start_scan(
            ScanRequest {
                inputs: paths,
                fresh_only: false,
                force: true,
                quiet: false,
            },
            cx,
        );
    }

    /// 重新扫描全部曲库根。只读新文件的标签，已在库的原样留着，
    /// 所以重扫一个大目录也只遍历文件系统，不会重读整个曲库。
    pub fn rescan(&mut self, cx: &mut Context<Self>) {
        self.rescan_with(false, cx);
    }

    /// 启动补扫。上一次退出之后新增的曲目在这里补进来，没有新增就不弹提示。
    pub fn rescan_quietly(&mut self, cx: &mut Context<Self>) {
        self.rescan_with(true, cx);
    }

    /// 移除一个曲库根。只停止跟踪，不动已经入库的曲目。
    /// 在移除目录时一并删除曲目是另一回事，不能藏在「移除文件夹」按钮里。
    pub fn forget_root(&mut self, path: &Path, cx: &mut Context<Self>) {
        if self.catalog_state.roots.borrow_mut().remove(path) {
            crate::roots_store::save(&self.catalog_state.roots.borrow());
            self.emit_catalog(cx);
        }
    }

    fn rescan_with(&mut self, quiet: bool, cx: &mut Context<Self>) {
        if self.catalog_state.roots.borrow().is_empty() {
            if !quiet {
                cx.emit(LibraryEvent::Failed("请先导入音乐文件夹".to_owned()));
            }
            return;
        }
        let inputs = self.catalog_state.roots.borrow().items().to_vec();
        self.start_scan(
            ScanRequest {
                inputs,
                fresh_only: true,
                force: false,
                quiet,
            },
            cx,
        );
    }

    /// 目录入册为曲库根；单个文件不入册，它只是「这一首」。
    fn remember_roots(&mut self, inputs: &[PathBuf]) {
        let mut changed = false;
        for input in inputs {
            if input.is_dir() && self.catalog_state.roots.borrow_mut().add(input.clone()) {
                changed = true;
            }
        }
        if changed {
            crate::roots_store::save(&self.catalog_state.roots.borrow());
        }
    }

    /// 起一轮扫描。同一时刻只有一轮，新任务到来时先停止旧任务。
    // `_scan` 只写不读，作用是在 Drop 时取消扫描。
    #[allow(clippy::used_underscore_binding)]
    fn start_scan(&mut self, request: ScanRequest, cx: &mut Context<Self>) {
        // 旧任务的接收端马上会被换掉，先设置停止标志，避免读取无效标签。
        if let Some(cancel) = self.catalog_state.scan_cancel.borrow_mut().take() {
            cancel.store(true, Ordering::Relaxed);
        }

        *self.catalog_state.scanning.borrow_mut() = Some(ScanProgress::default());
        self.emit_catalog(cx);

        // 已在库的曲目连同文件指纹一并取走。补扫据此判定「无需读取」，整目录重导据此判定
        // 「文件未变更则不再读取标签」。CUE 子轨还要额外记住 `.cue` 的指纹：
        // 只改歌本而音频没动时也必须刷新。
        let cached: HashMap<TrackId, CachedStamp> = self
            .playlist
            .tracks()
            .iter()
            .map(|track| {
                (
                    track.id,
                    CachedStamp {
                        audio: track.stamp,
                        cue: track.source.cue_stamp(),
                    },
                )
            })
            .collect();
        // 补扫要知道「哪些已经在库里」。这份快照在后台线程里用，所以带走一份 id 集合。
        let known: HashSet<TrackId> = if request.fresh_only {
            cached.keys().copied().collect()
        } else {
            HashSet::new()
        };
        // 同一批路径也带下去，目录走完后直接按「找到的文件」核对幽灵行。
        // 只收整轨本地曲目。CUE 子轨多条共用一个音频路径，按路径建表会互相覆盖。
        let known_paths: HashMap<PathBuf, TrackId> = if request.fresh_only {
            let roots = self.catalog_state.roots.borrow();
            self.playlist
                .tracks()
                .iter()
                .filter(|track| matches!(track.source, TrackSource::Local))
                // 只核对确实在这些根之下的曲目。单独导入的文件不在这趟目录遍历里，
                // 由 `verify_files_outside_roots` 单独核对。
                .filter(|track| {
                    roots
                        .items()
                        .iter()
                        .any(|root| track.path.starts_with(root))
                })
                .map(|track| (track.path.clone(), track.id))
                .collect()
        } else {
            HashMap::new()
        };
        // 每个 `.cue` 名下已入库的子轨。歌本被删掉时要整组剔除，
        // 只按音频路径核对会把这些子轨变成永远删不掉的幽灵行。
        let known_cues: HashMap<PathBuf, Vec<TrackId>> = if request.fresh_only {
            let mut map: HashMap<PathBuf, Vec<TrackId>> = HashMap::new();
            for track in self.playlist.tracks() {
                if let Some(cue) = track.cue_path() {
                    map.entry(cue.to_path_buf()).or_default().push(track.id);
                }
            }
            map
        } else {
            HashMap::new()
        };
        // 「重读全部标签」的输入就是曲库里的每一首，读完要拿这份名单对账：
        // 一首都没读回来的路径说明文件已经改名或删除，那几行是幽灵，必须连带清掉。
        let expected: HashSet<TrackId> = if request.force {
            cached.keys().copied().collect()
        } else {
            HashSet::new()
        };
        // 「重读全部标签」故意不带指纹，带了就等于什么都没做。
        let cached = (!request.force).then_some(cached);

        // 库里已有的艺术家名单。文件名推断拿它定方向。首次导入时是空的，只能靠目录结构。
        let artists = known_artists(self.playlist.tracks());

        let (tx, rx) = async_channel::unbounded::<ScanTick>();
        // `background_executor()` 返回借用，要 clone 出所有权值才能带进 'static 任务。
        let executor = cx.background_executor().clone();
        // 后台任务拿不到实体，开关按值带进去。
        let recursive = self.catalog_state.recursive.get();
        let cancel = Arc::new(AtomicBool::new(false));
        *self.catalog_state.scan_cancel.borrow_mut() = Some(Arc::clone(&cancel));

        // 展开目录 → 读标签 → 分批发送；`tx` drop 后的 `Disconnected` 就是扫完了。
        // 用专用 OS 线程而不是 `executor.spawn`。整段阻塞、没有一个 `await`，会长时间占住共享池里的一个 worker。
        let scan = std::thread::Builder::new()
            .name("mp-scan".to_owned())
            .spawn(move || {
                run_scan(
                    request.inputs,
                    recursive,
                    known,
                    known_paths,
                    known_cues,
                    artists,
                    cached,
                    cancel,
                    tx,
                );
            });

        if let Err(err) = scan {
            // 线程无法启动。必须清除 `scanning` 以结束扫描状态，并发出 `Failed` 报告失败。
            let message = format!("扫描启动失败：{err}");
            log::error!("{message}");
            *self.catalog_state.scanning.borrow_mut() = None;
            cx.emit(LibraryEvent::Failed(message));
            self.emit_catalog(cx);
            return;
        }

        let quiet = request.quiet;
        let refresh = request.force;
        // 用户点的补扫（不是开机的静默补扫，也不是单首导入）走完了目录的全貌，
        // 收尾时一并核对幽灵行，改名之后旧路径不会自动从库里消失。
        let task = cx.spawn(async move |this, cx| {
            // 三个计数各有用处。`scanned` 是扫到的文件数（含已在库的），`added` 是新入库的，
            // `refreshed` 是重读过标签的。只报 `added` 的话，空目录和「全都已在库」都是 0。
            let mut scanned = 0usize;
            let mut added = 0usize;
            let mut refreshed = 0usize;
            let mut to_read: Option<usize> = None;
            // 收尾是否已经跑过。通道提前判定关闭时会绕过循环内的收尾，循环后据此补跑。
            let mut finished = false;
            // 目录遍历一并核对出的幽灵行。比逐条 stat 少一整趟文件系统访问。
            let mut vanished: Vec<TrackId> = Vec::new();
            // 这一轮真正读回来了哪些 id。与 `expected` 对账就知道哪些文件已经不在了。
            let mut seen: HashSet<TrackId> = HashSet::new();
            loop {
                // 先等第一条，再留一个合并窗口把生产者这一批写齐；空闲时协程挂起，不空转。
                let Ok(first) = rx.recv().await else {
                    break;
                };
                executor.timer(SCAN_FLUSH_INTERVAL).await;

                let mut ticks = vec![first];
                while let Ok(tick) = rx.try_recv() {
                    ticks.push(tick);
                }
                let done = rx.is_closed();

                let mut batch = Vec::new();
                for tick in ticks {
                    match tick {
                        ScanTick::Found(total) => scanned = total,
                        ScanTick::ToRead(count) => to_read = Some(count),
                        ScanTick::Vanished(ids) => vanished.extend(ids),
                        ScanTick::Tracks(tracks) => batch.extend(tracks),
                    }
                }

                let alive = this
                    .update(cx, |this, cx| {
                        // 分母要尽早确定，界面才知道当前读取进度。
                        if let Some(count) = to_read.take()
                            && let Some(progress) =
                                this.catalog_state.scanning.borrow_mut().as_mut()
                        {
                            progress.total = count;
                        }
                        if !batch.is_empty() {
                            let read = batch.len();
                            refreshed += read;
                            // 同一个 id 这回拿到了不同的指纹，说明磁盘上那份音频被换过。
                            // 旧的分析结果属于上一份文件，不丢掉的话它会被当成「已分析」一直留着。
                            let stale = replaced_tracks(&this.playlist, &batch);
                            seen.extend(batch.iter().map(|track| track.id));
                            // 扫描期间只追加。排序在节流点与结束时各做一次，避免每 80ms
                            // 一批就整库重排。
                            let batch_added = this.playlist.push_bulk(batch);
                            added += batch_added;
                            if !stale.is_empty() {
                                this.playlist.forget_analyzed_bpms(&stale);
                                cx.emit(LibraryEvent::AnalysisDropped(stale));
                            }
                            if let Some(progress) =
                                this.catalog_state.scanning.borrow_mut().as_mut()
                            {
                                progress.found += read;
                            }
                            // 重导只刷新标签时也要失效分组与检索字段缓存，否则搜索还按旧标题匹配。
                            // 带过滤条件时新曲目也要按条件进投影，否则导入时列表看起来没有变化。
                            // 两者都按 IMPORT_INVALIDATE_INTERVAL 节流，因为每批都做即整库二次成本。
                            if this.catalog_state.import_invalidate_at.get().elapsed()
                                >= IMPORT_INVALIDATE_INTERVAL
                            {
                                this.invalidate();
                                if this.queue_state.sort.get() != capstan_core::SortKey::ImportOrder
                                {
                                    this.playlist.apply_current_sort();
                                }
                                this.catalog_state
                                    .import_invalidate_at
                                    .set(std::time::Instant::now());
                                if this.is_filtering() {
                                    this.recompute_visible(cx);
                                }
                            }
                        }
                        if done {
                            this.finish_scan(
                                cx, &expected, &seen, &vanished, scanned, added, refreshed, quiet,
                                refresh,
                            );
                            finished = true;
                        }
                        this.emit_catalog(cx);
                    })
                    .is_ok();

                if !alive || done {
                    break;
                }
            }
            // 兜底时，若最后一批被 `try_recv` 取空而 `done` 还是 false，随后生产者 drop `tx`，
            // 下一轮 `recv().await` 直接返回 `Err` 提前 break，会把上面的收尾整个跳过。
            // 这里统一补一次，确保 `scanning` 置空、落盘与通知一定发生。
            if !finished {
                this.update(cx, |this, cx| {
                    this.finish_scan(
                        cx, &expected, &seen, &vanished, scanned, added, refreshed, quiet, refresh,
                    );
                    this.emit_catalog(cx);
                })
                .ok();
            }
        });

        *self.catalog_state._scan.borrow_mut() = Some(task);
    }

    /// 扫描收尾。对账、落盘与通知集中到一处，循环内判定 `done` 时和循环外兜底都走这里。
    /// 不抽出来的话，通道被 `recv` 提前判定关闭时会绕过收尾，`scanning` 永远置不空。
    #[allow(clippy::too_many_arguments)]
    fn finish_scan(
        &mut self,
        cx: &mut Context<Self>,
        expected: &HashSet<TrackId>,
        seen: &HashSet<TrackId>,
        vanished: &[TrackId],
        scanned: usize,
        added: usize,
        refreshed: usize,
        quiet: bool,
        refresh: bool,
    ) {
        let mut dropped = 0usize;
        // 与 `expected` 对账，请它读却一首都没读回来的，就是已经改名或删掉的文件。
        // 留着它们，重新扫到的新条目会和这些幽灵并排显示成同一曲目的两份。
        let missing = vanished_tracks(expected, seen);
        if !missing.is_empty() {
            dropped += self.forget_tracks(&missing, cx).len();
        }
        // 目录遍历已经确认不存在的行；与 `expected` 的名单合并去重。
        if !vanished.is_empty() {
            dropped += self.forget_tracks(vanished, cx).len();
        }
        // 节流的兜底。结束时必须让分组、检索与派生视图看到最终集合。
        if added > 0 || refreshed > 0 || dropped > 0 {
            self.invalidate();
            if self.queue_state.sort.get() != capstan_core::SortKey::ImportOrder {
                self.playlist.apply_current_sort();
            }
        }
        // 集合或元数据有变时必须重算投影，否则筛选、作用域视图的可见行仍指向旧下标，
        // 排序非 `ImportOrder` 时会显示错位曲目，`ImportOrder` 下新增项也不会出现。
        if (added > 0 || refreshed > 0 || dropped > 0) && self.is_filtering() {
            self.recompute_visible(cx);
        }
        *self.catalog_state.scanning.borrow_mut() = None;
        // 有新增或剔除才写盘。整库重写一遍不便宜，启动补扫天天跑。
        if added > 0 || dropped > 0 || !quiet {
            self.persist();
        }
        // 进度条消失是唯一的结束信号，空目录时更是全程无反馈，所以这里必须发事件。
        if refresh {
            // 用户主动点的一次刷新，文案不该说「已在曲库里」
            cx.emit(LibraryEvent::Refreshed {
                count: refreshed,
                dropped,
            });
        } else {
            cx.emit(LibraryEvent::Imported {
                scanned,
                added,
                refreshed,
                quiet,
            });
        }
    }
}

/// 后台线程。展开目录 → 挑出库里没有的 → 逐首读标签，一批一批发回去。
/// 参数按值传入。这是线程入口，所有参数都由 `start_scan` 提供。
#[allow(clippy::needless_pass_by_value, clippy::too_many_arguments)]
fn run_scan(
    inputs: Vec<PathBuf>,
    recursive: bool,
    known: HashSet<TrackId>,
    known_paths: HashMap<PathBuf, TrackId>,
    known_cues: HashMap<PathBuf, Vec<TrackId>>,
    artists: HashSet<String>,
    cached: Option<HashMap<TrackId, CachedStamp>>,
    cancel: Arc<AtomicBool>,
    tx: async_channel::Sender<ScanTick>,
) {
    // 目录级清单。先认领歌本，再把剩余音频当单首。
    let plan = plan_scan(&inputs, recursive);
    let mut vanished = vanished_paths(&plan.audio, &plan.claimed, &known_paths);
    // 歌本被删掉或改名时，它名下的子轨要整组剔除。
    let found_cues: HashSet<&Path> = plan.cues.iter().map(PathBuf::as_path).collect();
    for (cue, ids) in &known_cues {
        if !found_cues.contains(cue.as_path()) {
            vanished.extend(ids.iter().copied());
        }
    }
    // 音频被歌本认领后，原先那一条整轨要么已被剔除，要么还没入库；
    // 库里若仍有它的整轨行，这里一并去掉，避免出现「整轨 + 分轨」两份。
    for path in &plan.claimed {
        if let Some(id) = known_paths.get(path) {
            vanished.push(*id);
        }
    }
    if !vanished.is_empty() && tx.send_blocking(ScanTick::Vanished(vanished)).is_err() {
        return;
    }
    // 总数先报。界面据此知道这次扫到了多少，也才知道「一首新的都没有」是正常结果。
    let found_total = plan.audio.len() + plan.cues.len();
    if tx.send_blocking(ScanTick::Found(found_total)).is_err() {
        return;
    }

    // 重复段统计对全部发现的音频算一次，含已知曲目，因此预切片与补扫只传新增文件
    // 都不会割裂同目录信号。纯字符串统计，不访问磁盘。
    let siblings = sibling_index(&plan.audio);
    let fresh = fresh_plan(plan, &known, &known_cues);
    // 进度分母。用真正要读的份数，磁盘上找到多少首由 `Found` 报给结果汇总，两者不是一回事。
    let to_read = fresh.audio.len() + fresh.cues.len();
    if tx.send_blocking(ScanTick::ToRead(to_read)).is_err() {
        return;
    }
    let context = ScanContext {
        known_artists: Some(&artists),
        cached: cached.as_ref(),
        siblings: Some(&siblings),
    };

    // 分片读，每片之间检查停止标志；换扫描目标时，剩余的标签不必再读完。
    let slices: Vec<capstan_core::ScanPlan> = chunk_plan(fresh, SCAN_CHUNK);
    for slice in slices {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        scan_plan_into_tracks_with(&slice, SCAN_CHUNK, context, |chunk| {
            let _ = tx.send_blocking(ScanTick::Tracks(chunk));
        });
    }
}

/// 把清单按 `size` 切成若干片。歌本与音频分开计数，切出来的每一片都不超过 `size`。
fn chunk_plan(plan: capstan_core::ScanPlan, size: usize) -> Vec<capstan_core::ScanPlan> {
    let size = size.max(1);
    let mut out = Vec::new();
    let mut cues = plan.cues.into_iter().peekable();
    let mut audio = plan.audio.into_iter();
    loop {
        let mut slice = capstan_core::ScanPlan {
            audio: Vec::new(),
            cues: Vec::new(),
            claimed: HashSet::new(),
        };
        for _ in 0..size {
            match cues.next() {
                Some(cue) => slice.cues.push(cue),
                None => break,
            }
        }
        while slice.audio.len() + slice.cues.len() < size {
            match audio.next() {
                Some(path) => slice.audio.push(path),
                None => break,
            }
        }
        if slice.cues.is_empty() && slice.audio.is_empty() {
            break;
        }
        out.push(slice);
    }
    out
}

/// 库里出现过的艺术家名，折成可比较的形式。多人的字段按分隔符拆开。
/// `周杰伦/费玉清` 里的两位都算认识，否则这类合作曲目的文件名推不出来。
fn known_artists(tracks: &[Track]) -> HashSet<String> {
    tracks
        .iter()
        .filter_map(|track| track.artist.as_deref())
        .flat_map(|artist| artist.split(['/', ',']))
        .map(artist_key)
        .filter(|key| !key.is_empty())
        .collect()
}

/// 目录里已经找不到的曲目 id。`known_paths` 为空表示这次不核对（整目录导入只处理输入路径，
/// 不能拿局部目录的结果去判整库）。
fn vanished_paths(
    audio: &[PathBuf],
    claimed: &HashSet<PathBuf>,
    known_paths: &HashMap<PathBuf, TrackId>,
) -> Vec<TrackId> {
    if known_paths.is_empty() {
        return Vec::new();
    }
    // 被歌本认领的音频同样是「还在磁盘上」，不能算消失；它的整轨行由调用方单独剔除。
    let found: HashSet<&Path> = audio
        .iter()
        .chain(claimed.iter())
        .map(PathBuf::as_path)
        .collect();
    let vanished: Vec<TrackId> = known_paths
        .iter()
        .filter(|(path, _)| !found.contains(path.as_path()))
        .map(|(_, id)| *id)
        .collect();
    // 一首都没找到是盘没挂载或整个根不可访问，照常剔会清空曲库。
    if vanished.len() == known_paths.len() {
        return Vec::new();
    }
    vanished
}

/// 挑出库里还没有的音频文件。`known` 为空表示这次不筛（整目录导入要刷新已有曲目的标签）。
///
/// 歌本一律保留。要知道它有没有变化，必须先解析；解析之后由 `CachedStamp` 逐轨判定是否跳过，
/// 未变的子轨不会产出、也不会计入「已刷新」。
fn fresh_plan(
    plan: capstan_core::ScanPlan,
    known: &HashSet<TrackId>,
    _known_cues: &HashMap<PathBuf, Vec<TrackId>>,
) -> capstan_core::ScanPlan {
    if known.is_empty() {
        return plan;
    }
    let audio = plan
        .audio
        .into_iter()
        .filter(|path| !known.contains(&TrackId::from_path(path)))
        .collect();
    capstan_core::ScanPlan {
        audio,
        cues: plan.cues,
        claimed: plan.claimed,
    }
}

/// 挑出库里还没有的文件。`known` 为空表示这次不筛（整目录导入要刷新已有曲目的标签）。
/// 生产路径已改走 [`fresh_plan`]（歌本要保留整套再按指纹判定），这里只服务于单测。
#[cfg(test)]
fn fresh_paths(files: Vec<PathBuf>, known: &HashSet<TrackId>) -> Vec<PathBuf> {
    if known.is_empty() {
        return files;
    }
    files
        .into_iter()
        .filter(|path| !known.contains(&TrackId::from_path(path)))
        .collect()
}

/// 这一批里换了文件的曲目，同一个 id，指纹却对不上，说明磁盘上那份音频已经被替换。
/// 它们原有的分析结果属于上一份文件，必须一并作废。
fn replaced_tracks(playlist: &Playlist, batch: &[Track]) -> Vec<TrackId> {
    batch
        .iter()
        .filter(|track| {
            playlist
                .by_id(track.id)
                .is_some_and(|old| old.stamp.replaced_by(&track.stamp))
        })
        .map(|track| track.id)
        .collect()
}

/// 「请它读了却没读回来」的 id，就是这一轮发现已经不在磁盘上的曲目。
/// 一首都没读回来是盘没挂载或整个目录不可访问，这时一条都不报，
/// 与首屏核对 [`crate::library_store::gone`] 的判据一致，宁可留几行幽灵，也不能清空曲库。
fn vanished_tracks(expected: &HashSet<TrackId>, seen: &HashSet<TrackId>) -> Vec<TrackId> {
    if expected.is_empty() {
        return Vec::new();
    }
    let vanished: Vec<TrackId> = expected.difference(seen).copied().collect();
    if vanished.len() == expected.len() {
        return Vec::new();
    }
    vanished
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};

    use capstan_core::TrackId;

    use super::fresh_paths;

    fn paths(items: &[&str]) -> Vec<PathBuf> {
        items.iter().map(PathBuf::from).collect()
    }

    fn known(items: &[&str]) -> HashSet<TrackId> {
        items
            .iter()
            .map(|path| TrackId::from_path(Path::new(path)))
            .collect()
    }

    /// 「新增的曲目会不会被扫到」全靠这一层筛。在库的要排除，不在库的要保留。
    #[test]
    fn 补扫只挑库里没有的() {
        let found = fresh_paths(
            paths(&["/m/a.flac", "/m/b.flac", "/m/c.flac"]),
            &known(&["/m/a.flac", "/m/c.flac"]),
        );
        assert_eq!(found, paths(&["/m/b.flac"]));
    }

    /// 整目录导入不筛。已经在库的曲目要重读标签，`push` 会按 id 替换旧条目。
    #[test]
    fn 没有已知集合时原样返回() {
        let files = paths(&["/m/a.flac", "/m/b.flac"]);
        assert_eq!(fresh_paths(files.clone(), &HashSet::new()), files);
    }

    /// 重读全部标签时，「请它读了却没读回来」的路径就是改名或删除之后的幽灵行。
    /// 留着它们，重新扫到的新条目会和它们并排显示成同一曲目的两份。
    #[test]
    fn 读不回来的路径才算幽灵() {
        let a = TrackId::from_path(Path::new("/m/a.flac"));
        let b = TrackId::from_path(Path::new("/m/c.flac"));
        let expected: HashSet<TrackId> = [a, b].into_iter().collect();
        let seen: HashSet<TrackId> = [b].into_iter().collect();

        assert_eq!(super::vanished_tracks(&expected, &seen), vec![a]);
        assert!(
            super::vanished_tracks(&expected, &expected).is_empty(),
            "全读回来了就没有幽灵"
        );
    }

    /// 一首都没读回来是盘没挂载，这时剔掉等于清空曲库。
    #[test]
    fn 全都读不回来时一条都不剔() {
        let expected: HashSet<TrackId> = ["/m/a.flac", "/m/b.flac"]
            .iter()
            .map(|path| TrackId::from_path(Path::new(path)))
            .collect();
        assert!(super::vanished_tracks(&expected, &HashSet::new()).is_empty());
        assert!(
            super::vanished_tracks(&HashSet::new(), &HashSet::new()).is_empty(),
            "补扫本来就没有名单可对"
        );
    }

    /// 指纹对不上才算换了一份文件；缺指纹（老存档）只说明拿不准，不该把分析结果全作废。
    #[test]
    fn 只有指纹变了才算换了文件() {
        use capstan_core::{FileStamp, Playlist, Track};

        fn stamped(path: &str, modified: u64, size: u64) -> Track {
            let mut track = Track::fallback(Path::new(path));
            track.stamp = FileStamp {
                modified: Some(modified),
                size: Some(size),
            };
            track
        }

        let old = stamped("/m/a.flac", 1_000, 10);
        let id = old.id;
        let mut playlist = Playlist::new();
        playlist.push([old]);

        assert!(super::replaced_tracks(&playlist, &[stamped("/m/a.flac", 1_000, 10)]).is_empty());
        assert_eq!(
            super::replaced_tracks(&playlist, &[stamped("/m/a.flac", 2_000, 20)]),
            vec![id]
        );
        assert!(
            super::replaced_tracks(&playlist, &[Track::fallback(Path::new("/m/a.flac"))])
                .is_empty(),
            "读不到指纹时保守处理，不动已有分析结果"
        );
        assert!(
            super::replaced_tracks(&playlist, &[stamped("/m/x.flac", 5, 5)]).is_empty(),
            "库里没有的曲目谈不上替换"
        );
    }
}
