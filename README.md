# Capstan

基于 [GPUI](https://gpui.rs) 的桌面音乐播放器。

![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)

<div align="center">
    <img src="docs/1.png" width="45%">
    <img src="docs/2.png" width="45%">
</div>

> BPM分析是纯纯的compute出来的一个大概的固定值而不是溜溜梅模型给出的带浮点的，现在也不给出一个大的动态范围，比如像是millsage的《Odd Dice》的数学摇滚与钉鞋与前卫。

## 技术栈

- **语言**：Rust edition 2024，MSRV 1.100.1
- **UI**：`gpui-pre` 0.3.16，Zed main 的快照分叉，配 `gpui-component` 0.13.0 提供输入框 / 菜单 / 浮层
- **音频输出**：`cpal` 共享输出 + `wasapi` 独占输出，自建无锁采样环与推流线程
- **解码**：以 Symphonia 0.6 为主，另支持 APE、Opus、WavPack、TTA 和 Musepack（SV7 / SV8）。TAK 使用可选 WASM 插件。
- **DSD**：DSF、DSDIFF（含 DST）默认经 FIR 滤波转换为 PCM。Windows 下可在播放栏指定 DAC，选择「设置 → 音频 → 输出模式 → 独占」，再将「当前设备的 DSD 输出」切换为 DoP。仅在确认 DAC 支持 DoP 后开启，请先调低硬件音量，避免误解码噪声。直通时软件音量只响应静音，关闭混音与重采样。设置页当前独占格式显示 DoP 时表示正在发送封装数据。
  - 仅对指定设备的本地双声道整轨生效。DSD64/128/256 分别要求 176.4/352.8/705.6 kHz 的 24 或 32 位整数独占输出。跟随默认设备、格式协商失败、共享输出或混音预览使用 PCM。驱动接受高采样率不代表 DAC 支持 DoP。未实现 Native DSD。
  - 进入「设置 → 音频」或切换设备时，后台查询驱动报告的双声道独占格式。24/32 表示 32 位容器中的 24 位有效数据。缺少标准载波时，设置页显示原因并隐藏 DoP 开关。设备只支持部分载波时，超出范围的曲目自动转 PCM。
  - 独占播放本地 DSD 整轨时，设置页显示音源、PCM 抽取及实际输出格式。例如 DSD128 优先转为 176.4 kHz，设备仅支持相邻的 192 kHz 时再重采样至 192 kHz。共享输出及混音预览沿用常规 PCM 管线。
- **WMA**：Windows 通过系统 Media Foundation 播放本地 WMA / ASF 音频。实际支持的编码取决于系统安装的媒体组件。
- **歌本编码**：`chardetng` 统计检测 + `encoding_rs` 解码，覆盖 Shift-JIS / GB18030 / BIG5 / EUC-JP
- **标签与歌词**：`lofty` 读写标签；`.lrc` 编码嗅探用 `encoding_rs`；在线歌词由 `capstan-lyrics` 经 `reqwest` + rustls 获取
- **数据**：`rusqlite`（bundled SQLite）存曲库与分析缓存，`serde` / `serde_json` 存小状态，`walkdir` 扫目录

## 组件

| crate | 功能 |
|---|---|
| `capstan-core` | 曲目与标签模型、播放队列语义、分组、歌词解析、文件名推测、目录扫描、CUE 解析、TTA/TAK 读头 |
| `capstan-store` | SQLite 曲库、分析缓存与封面索引，JSON 数据目录，单写线程增量落盘 |
| `capstan-net-guard` | 出站 URL 门控、公网 DNS 复核、系统代理识别与总截止读取器 |
| `capstan-audio` | 解码链、播放线程、共享输出、命令 / 事件通道、进度快照、无缝与混音推流 |
| `capstan-wma` | Windows 本地 ASF 音频读取，隔离 COM 和 Media Foundation 调用 |
| `capstan-audio-simd` | PCM 归一化、声道交错、软削波和独占输出的格式转换，按平台使用 AVX2、SSE2、NEON 或标量实现 |
| `capstan-audio-exclusive` | WASAPI 独占输出、格式协商、渲染线程与失联重建；非 Windows 平台提供显式不可用空实现 |
| `capstan-analysis` | 离线 BPM / 节拍 / 乐句 / 能量 / 响度 / 调性分析、智能混排与自动混音规划 |
| `capstan-lyrics` | 多源歌词搜索、匹配、罗马音与侧文件事务写入 |
| `capstan-pkg` | 插件包 / 主题包下载、校验、解压与原子安装 |
| `capstan-plugin-api` | 插件 WIT 契约、宿主事件与媒体模型 |
| `capstan-plugin-host` | 插件清单门控、HTTP 代理、存储、密钥、串行事件派发与看门狗 |
| `capstan-plugin-wasm` | wasmtime 运行时、组件实例缓存、宿主导入与字节流适配 |
| `capstan-theme` | 主题 manifest、令牌、资源包与对比度校验 |
| `capstan-taskbar` | Windows 任务栏缩略图与缩略图工具栏，FFI 与窗口子类化隔离在此 |
| `capstan-ui` | GPUI 视图与组件、播放 / 曲库 / 歌词实体、主题运行时 |
| `capstan-app` | 二进制入口、单实例互斥、全局快捷键绑定与崩溃诊断装配 |

## 快速上手开发

需要 Rust 1.100.1 以上。Windows 需要 Visual Studio Build Tools 的「使用 C++ 的桌面开发」工作负载，并在 Git Bash 中执行下面的命令。macOS 需要 Xcode Command Line Tools。Ubuntu / Debian 需要安装与 [CI](.github/workflows/ci.yml) 相同的窗口和音频开发包：

```bash
sudo apt-get update
sudo apt-get install libasound2-dev libdbus-1-dev libfontconfig1-dev libfreetype6-dev \
  libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libx11-xcb-dev libvulkan-dev pkg-config
```

在仓库根目录先运行初始化脚本，下载并应用 [GPUI 补丁](vendor/PATCH.md)。Cargo 在所有平台都会解析这个本地补丁，首次构建前都需要执行。更换 GPUI 版本或更新补丁后可直接重跑脚本。

```bash
bash vendor/fetch_gpui_pre_windows.sh
cargo run --locked -p capstan-app
```

首次构建需编译完整 GPUI 依赖树。要在启动时导入文件或目录，可以追加 `-- "路径"`。

~~byd这cargo包越多构建的越慢，我感觉不如直接用C#或者用Flutter开发那样编译够快~~

在 Windows x64 上，可以用 GPUI 的 `hot-reload` feature 调试界面。从仓库根目录运行下面的命令。

```powershell
pwsh -File vendor/windows-hot-reload.ps1
```

脚本首次运行会在 `target/capstan-dx` 构建项目专用的 Dioxus CLI 0.7.10。补丁处理了 Cargo 的长参数和构建缓存、Windows 热补丁的跳转和线程局部存储，以及资源重复链接。[长参数修正](https://github.com/DioxusLabs/dioxus/pull/6155) · [Windows x64 跳转修正](https://github.com/DioxusLabs/dioxus/pull/5967)

可以在播放时保存 `capstan-ui` 的渲染修改。涉及已有状态结构体字段的更改需要重启。连接和补丁结果记录在 `%APPDATA%\Capstan\logs\app.log`。

也可以用文件监听器在保存后自动重新编译并重启。

```bash
cargo install cargo-watch --locked
cargo watch -x "run -p capstan-app"
```

提交前执行 CI 的三项 Rust 检查，别名定义在 `.cargo/config.toml`：

```bash
cargo f    # fmt --all -- --check
cargo c    # clippy --workspace --all-targets -- -D warnings
cargo t    # test --workspace
```

Windows CI 完整运行 fmt、Clippy 和测试，并检查 GPUI 导入边界。三平台矩阵运行 `cargo check`、Clippy、平台敏感 crate 的测试，以及 Rustdoc 链接检查。`cargo audit` 扫描 `Cargo.lock`，发现已知漏洞时使审计任务失败，维护状态等信息仍以警告报告。

打 `v*` 标签会触发 Release 工作流。工作流将 `capstan.exe` 和用于崩溃行号的 `capstan.pdb` 打包，在隔离的数据目录中启动 ZIP 解压出的程序并等待启动健康检查通过，再上传同一份 ZIP。

Capstan 是单实例程序：同一数据目录只允许一个主进程。再次启动时，命令行路径会转发给
已运行的窗口并直接退出，不会并发写 SQLite 或 JSON 状态。

其他常用命令：

```bash
cargo doc --workspace --no-deps                    # 本地检查 Rustdoc
cargo bench -p capstan-audio-simd --bench pcm -- decode  # 测量解码侧 PCM 转换与软削波
cargo run --release -p capstan-audio --example decode_baseline -- "<音频文件>" 48000  # 至少 30 秒，无需声卡
CAPSTAN_DEBUG_IMPORT="<path-to-file>" cargo run -p capstan-app   # 指定另一批测试素材
CAPSTAN_LOG=debug cargo run -p capstan-app         # 调整日志级别（off/error/warn/info/debug/trace）
```

用户数据位于 `%APPDATA%\Capstan\`，macOS 为 `~/Library/Application Support/Capstan`，Linux 为 `$XDG_DATA_HOME/Capstan`：
`capstan.db` 存曲库、分析缓存、收藏、关注、最近播放、自建歌单与封面索引；`settings.json` `resume.json` `queue.json` `queue-order.json` `plugin-queue.json` `mix_overrides.json` `roots.json` `search-history.json` 存小状态；
外加 `covers/`、`logs/`、`plugins/`（已安装插件）、`plugins-data/`（插件配置与存储）、`themes/`（第三方主题）与 `import-queue/`（单实例参数转发）。
日志写入 `logs/app.log`，单文件 5 MiB、保留三份历史；只记录本项目 crate 的日志，避免依赖日志刷掉历史；panic 的位置与 backtrace 追加到 `logs/crash.log`。如需重建数据目录，删除该目录即可。

## 平台支持

- **Windows**：完整功能，包括 WASAPI 独占输出、任务栏缩略图与工具栏、无边框窗口缩放。
- **macOS / Linux**：workspace 纳入 `cargo check` ；共享输出可用，WASAPI 独占后端返回“不支持”并自动回退。任务栏集成使用空实现。
- 插件与主题包格式跨平台一致；平台差异集中在 `capstan-wma`、`capstan-taskbar`、`capstan-audio-exclusive` 和 GPUI 平台层。

## 许可

MIT OR Apache-2.0 双许可，全文见 [LICENSE-MIT](LICENSE-MIT) 与 [LICENSE-APACHE](LICENSE-APACHE)。
Copyright 2026 JDBeWL。

DSD 解码组件采用 MIT OR Apache-2.0，oxideav-musepack 采用 MIT。发布包附带[新增音频组件的版权和许可声明](AUDIO-LICENSES.txt)。

第三方组件保留各自许可：`gpui-pre` / `gpui-component` / `gpui-base` / `cpal` / `lyrics-helper` 为 Apache-2.0；
`wasmtime` 为 Apache-2.0 WITH LLVM-exception；
`lofty` / `crossbeam` / `serde` / `reqwest` / `rubato` / `image` / `ape-decoder` / `sha2` / `chrono` / `rustfft` / `keyring` 为 MIT OR Apache-2.0；
`rusqlite` / `wasapi` / `wana_kana` / `oxideav-wavpack` / `zip` 为 MIT，`opus-pure` 为 BSD-3-Clause；
`symphonia` 为 MPL-2.0，`walkdir` 为 Unlicense OR MIT。内嵌图标数据派生自 Lucide v0.544.0，采用 ISC 许可；
界面字体 Saira 为 SIL OFL 1.1，许可全文见 `crates/capstan-ui/assets/fonts/Saira-OFL.txt`。
