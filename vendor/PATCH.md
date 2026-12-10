# gpui-pre-windows 本地补丁

本目录只入库两件东西：`gpui-pre-windows.patch`（相对上游的四处改动）与生成脚本
`fetch_gpui_pre_windows.sh`。整份副本约一万三千行，不入库：它由脚本按根 `Cargo.toml`
钉住的版本从 crates.io 拉取、解开、套补丁，生成 `vendor/gpui-pre-windows/`，供
`[patch.crates-io]` 指向。

克隆后与 CI 构建前都要跑一次，否则 `[patch.crates-io]` 指向的路径不存在：

```bash
bash vendor/fetch_gpui_pre_windows.sh
```

脚本按上游版本和补丁内容判断是否需要重新生成，生成完成后才替换旧副本。

当前基线 `gpui-pre-windows 0.3.16`，对应 `gpui-pre =0.3.16`、`gpui-component 0.13.0`、
`gpui-base 0.13.0`，需要 rustc 1.100 以上（`gpui-pre-macros` 用了 `trim_prefix_suffix`）。

## 四处改动

1. **四边四角缩放热区**，见 `src/events.rs::handle_hit_test_msg`。上游对无标题栏窗口只注册
   顶边的缩放热区，左、右、下三边没有原生缩放能力；应用侧兜底只能走 `Window::resize`，
   而它是 `SetWindowPos(.., SWP_NOMOVE)`，原点固定，拖左边时对边移动，表现为反向拉伸。
   改法是把顶边判定扩为四条边与四个角，命中时只返回 `HT*` 码，位置、尺寸、光标形状与 DPI
   全部交给 Windows 处理。角的热区比边放宽 `CORNER_GRAB_SCALE`（2）倍，否则对角仅剩一个
   8×8 方块，偏移数像素即退化为单向边缩放。命中测试统一使用窗口坐标（屏幕坐标减
   `GetWindowRect` 原点），与窗口宽高同坐标系；上游混用 `ScreenToClient` 的客户区坐标会
   让右侧热区被客户区左缘缩进抵消，可见右边框抓不到。同时修正 `frame_x`/`frame_y` 的轴向，
   水平边框取 `SM_CXSIZEFRAME`、垂直边框取 `SM_CYSIZEFRAME`。

2. **窗口移动的合并上报**，见 `src/events.rs::handle_move_msg` 与 `report_move_settled`。
   上游每收到一条 `WM_MOVE` 就调用一次 `moved` 回调，该回调在 gpui 侧经
   `Window::bounds_changed` → `refresh()` 把整个窗口标脏，下一帧整棵树重排重画。
   拖动窗口时 `WM_MOVE` 随鼠标逐像素到达，约 113 次/秒，而窗口位置与布局无关，
   一次拖动即产生上百帧逐像素相同的重画，单核占用由空载 1.6% 升至 16~21%。
   改法是 `WM_MOVE` 只置 `move_settle_pending` 并重置一个 120 ms 单次定时器，
   定时器到点或 `WM_EXITSIZEMOVE` 时上报一次；改后拖动期间为 2.3~2.7%，与空载持平。
   `WM_CLOSE` 前也要补发一次，否则拖动后立即关窗会丢失最后一次位置。

3. **拖边缩放的合并与限帧**，见 `src/events.rs::handle_size_change`、`apply_pending_size`
   与 `draw_window`。上游对每条 `WM_SIZE` 都做两件即时的事，即 `ResizeBuffers` 重建
   swap chain，再让 `refresh()` 把整窗标脏。拖动边框时 `WM_SIZE` 为 90~110 条/秒，
   而每条 `WM_SIZE` 与每次 vsync 各引来一次 `WM_PAINT`，即 180 次绘制/秒、每次 2.5~6 ms，
   单核占用 77%。改法三条：渲染器尺寸存入 `pending_renderer_size`，由 `apply_pending_size`
   在绘制前交给渲染器，一次绘制最多重建一次 swap chain；记录 `last_size_change`，最后一次
   `WM_SIZE` 之后 `RESIZE_BURST`（200 ms）内视为拖动中；该区间内，距 `last_draw` 不足
   `RESIZE_FRAME_INTERVAL`（16 ms）的 `WM_PAINT` 直接 `ValidateRect` 返回。跳过的帧不会
   丢内容，因为 vsync 线程每拍都会 `RDW_INVALIDATE`，下一拍必然再收到一次 `WM_PAINT`。
   改后曲库页由 77% 降至 20%，歌词页由 4.3% 降至 3.5%。

4. **最大化按钮可还原**，见 `src/window.rs::PlatformWindow::zoom`。gpui 的
   `Window::zoom_window` 文档写的是「切换最大化」，但上游 Windows 实现无条件调用
   `ShowWindowAsync(SW_MAXIMIZE)`；窗口已经最大化时它是空操作，自绘标题栏的
   「还原」按钮因此点不动。改法是用 `is_maximized` 判断当前状态，已最大化时改发
   `SW_RESTORE`；隐藏窗口的初始摆放状态也在两个值之间切换。

## 换 gpui 版本时

1. 改根 `Cargo.toml` 的 `gpui`/`gpui-platform` 钉版本，同步 `gpui-component`、`gpui-base`。
2. 拉新版上游源码，脚本会把 tarball 缓存在 `target/`，也可以手动下载：
   `curl -sSL -o target/gpui-pre-windows-<ver>.crate https://static.crates.io/crates/gpui-pre-windows/gpui-pre-windows-<ver>.crate`，
   再 `tar xzf` 解开。
3. 对新版做三方合并，`ours` 取旧版打完补丁的 `src/*.rs`，`base` 取旧版上游，`theirs` 取新版上游：

   ```bash
   git merge-file -p --diff3 <ours> <base> <theirs> > merged.rs
   ```

4. 解决冲突后重新生成补丁，替换 `vendor/gpui-pre-windows.patch`：

   ```bash
   diff -urN --label a/src/events.rs --label b/src/events.rs <上游>/src/events.rs <合并后>/src/events.rs
   ```

5. 重跑 `vendor/fetch_gpui_pre_windows.sh`，再用 `cargo check --locked -p capstan-app` 验证。

## 迁到 0.3.16 时踩到的点

上游在这一版有三处签名变化，合并时按新事实改，不要照抄旧补丁：

- `handle_close_msg` 拆成「询问 + 发 close 回调」，原生销毁交给 `WindowsWindow::drop`；
  本地的 `report_move_settled` 调用要插在询问之前。
- `renderer.resize()` 不再返回 `Result`，`invalidate_devices` 字段整体删除，
  `apply_pending_size` 里原来的错误分支要删掉。
- 窗口句柄字段由 `self.0.hwnd` 改为 `self.inner.hwnd`，`zoom` 里两处都要跟着换。

## 许可

上游 Apache-2.0，见生成目录里的 `LICENSE-APACHE`。本地修补不改变许可。
