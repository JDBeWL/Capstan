# Capstan

基于 [GPUI](https://gpui.rs) 的桌面音乐播放器。

![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)

## 功能

- **播放**：播放 / 暂停、上下曲、拖动跳转与悬停预览落点、音量与静音。随机与循环为两条独立轴，组合出四种行为。播放失败与输出降级均有提示，不会只出现在收起的面板中
- **智能混排**：按 BPM（含倍速 / 半速）、Camelot 调性、能量走势与响度接近度主动编排播放队列，兼顾艺人与专辑多样性；与随机互斥，混排顺序单独存入 `queue-order.json`，原队列不被覆盖
- **自动混音（可选）**：离线分析 BPM、节拍网格、小节线、乐句边界、能量包络、BS.1770 响度与调性；支持共享与 WASAPI 独占双轨混音、低频交换、响度匹配与尾奏裁剪。可视化过渡编辑器可按歌曲对微调切点、曲线、增益、三段 EQ、滤波与回声发送
- **队列**：来源于当前浏览的列表 —— 在歌单 / 专辑 / 艺术家中点歌，队列即该列表。面板显示实际播放顺序，点击任意曲目可直接跳播，也可将曲目拖拽到队列任意位置。执行下一首播放 / 加入队列 / 从队列移除 / 拖拽等手动编辑后，队列固化为显式列表，直到重新点歌
- **曲库**：原生文件对话框、拖放、命令行路径三种导入方式。导入过的文件夹记为曲库根，其中新增曲目在每次启动时自动补入，也可在设置中手动重扫。同一路径重复导入只刷新标签，不重复入库。收藏、关注与自建歌单支持拖拽排序、指定封面，按加入时间倒序排列，曲目可直接拖入
- **浏览**：虚拟化曲目列表与专辑 / 艺术家网格，网格支持点击下钻和面包屑返回。多艺术家按 `/` `,` 拆分为独立条目；搜索多词以 AND 收窄，支持中文输入法。列表可启用「跟随播放」，自动切歌时将当前曲目滚动到可视区域
- **歌词**：本地 `.lrc` 支持 UTF-8 / UTF-16 BOM / GBK / GB18030 编码，另有 `.ass` / `.ssa`；双语按「同一时刻两行」排布，ASS 的 `{\kf}` 驱动逐字卡拉OK。可多源搜索，按标题、艺术家、专辑与时长匹配，先试听再替换；自动获取可设源顺序与是否落盘，保存时写回同名 `.lrc` 或 `.ass`，并支持罗马音。`L` 展开全屏遮罩
- **插件与音源**：WASM 组件模型插件提供音源、搜索、歌词与页面能力；清单门控声明式权限，HTTP 走宿主代理并受 SSRF 守卫约束，密钥存系统凭据库，插件存储有配额与资源上限
- **流缓存**：远程音频渐进下载，边下边放并缓存到磁盘；切歌、退出可取消，缓存按预算自动清理
- **主题包**：内置默认 / 工业 / 贴图三套风格，可安装第三方主题包；支持明暗变体与资产回退，主题字体热更新，加载前做对比度校验
- **安全模式**：连续异常退出时自动停用全部第三方插件，仅保留本地播放；`--safe-mode` 可显式进入，稳定运行后自动清零崩溃计数
- **任务栏**：Windows 悬停缩略图显示封面与上一曲 / 播放暂停 / 下一曲 / 收藏，窗口标题随当前歌曲变化
- **续播**：退出时记录曲目与播放秒数，下次启动恢复到同一位置，不自动开播
- **可撤销**：删除与清空在 6 秒内可撤销
- 三档响应式断点，侧栏 / 主区 / 右面板各自折叠。25 条快捷键可在设置页查看

## 技术栈

- **语言**：Rust edition 2024，MSRV 1.99.1
- **UI**：`gpui-pre` 0.3.10，Zed main 的快照分叉，配 `gpui-component` 0.8.1 提供输入框 / 菜单 / 浮层
- **音频输出**：`cpal` 共享输出 + `wasapi` 独占输出，自建无锁采样环与推流线程
- **解码**：`symphonia` 0.6 为主，`ape-decoder` / `opus-pure` / `oxideav-wavpack` 补齐 APE / Opus / WavPack；`rubato` 重采样
- **标签与歌词**：`lofty` 读写标签；`.lrc` 编码嗅探用 `encoding_rs`；在线歌词由 `capstan-lyrics` 经 `reqwest` + rustls 获取
- **数据**：`rusqlite`（bundled SQLite）存曲库与分析缓存，`serde` / `serde_json` 存小状态，`walkdir` 扫目录

## 技术路线

- **分层**：`capstan-core` 是纯领域逻辑，不依赖 UI 与音频，可脱离窗口和声卡单测；`capstan-store` 收拢 SQLite 与 JSON 持久化，`capstan-lyrics` 独立处理在线歌词，两者都不依赖 GPUI。音频对象位于 `capstan-audio`，视图与状态位于 `capstan-ui`，`capstan-app` 只保留入口与键位绑定。
- **音频独占线程**：cpal 的 `Stream` 不实现 `Send`，音频对象只能存在于专属线程的函数体内。UI 通过 `PlayerCommand` / `PlayerEvent` 两条单向通道与原子 `Snapshot` 通信，进度条每秒读取数十次不加锁。
- **解码链**：`Symphonia / APE / Opus / WavPack 解码器 → LockFreeSource → Rubato 重采样 → 声道转换 → 增益斜坡 / 软削波 → 无锁采样环 → cpal 回调或 WASAPI 渲染线程`。预载槽位与 `GaplessSource` 负责换曲和混音段的无缝衔接；有界队列将解码与文件 IO 隔离在实时回调线程之外；seek 重建音源时以淡入消除爆音。
- **渲染按变化频率分层**：gpui 的脏标记会传播到所有祖先，因此进度条、音量等高频组件自行订阅 `PlaybackEntity`，仅随换曲变化的部分订阅语义事件，避免跟随 10Hz 重绘。
- **布局不写死列数**：断点只决定「哪块区域在不在」，每行列数由可用宽度反推，列数与卡宽同源计算。
- **gpui 单一引入点**：全项目只有 `crates/capstan-ui/src/platform.rs` 可出现 `gpui` 名称，其余文件一律 `use crate::platform::*;`。CI 用一条 grep 断言维护该隔离，切换分叉只需改动这一处。
- **无边框窗口缩放**：上游 `gpui-pre-windows` 在隐藏标题栏后只注册了顶边热区，本仓库 vendor 并补丁其 `WM_NCHITTEST`，见 `vendor/gpui-pre-windows/PATCH.md`。
- **unsafe 隔离**：Windows 任务栏集成要调 COM、DWM 并子类化窗口过程，WASAPI 独占输出要调 Win32 音频接口，AVX2 / SSE2 内核要做未对齐向量读写；这些分别收在 `capstan-taskbar`、`capstan-audio-exclusive/src/rt.rs` 与 `capstan-audio-simd`，其余 crate 沿用 `unsafe_code = forbid`。
- **持久化**：曲库、分析缓存、收藏、关注、最近播放、自建歌单与封面索引存进一个 `capstan.db`，由单写线程按曲目 id 做增量 upsert；设置、续播、队列等小状态仍写 JSON，先写 `.tmp` 再 `rename`。读写失败只记录日志并退回默认值，数据目录损坏不会阻止播放器启动。
- **在线歌词**：每个歌词源一个适配器，统一成候选与文档；匹配按标题 / 艺术家 / 专辑 / 时长打分，请求带超时、限流与响应体上限。落盘先在音频同目录写临时文件，再原子替换 `.lrc` / `.ass`，旧侧文件默认改名备份。

## 组件

| crate | 功能 | 规模 |
|---|---|---|
| `capstan-core` | 曲目与标签模型、播放队列语义、分组、歌词解析、文件名推测、目录扫描 | ~7.4k 行 |
| `capstan-store` | SQLite 曲库、分析缓存与封面索引，JSON 数据目录，单写线程增量落盘 | ~3.4k 行 |
| `capstan-net-guard` | 出站 URL 门控、公网 DNS 复核、系统代理识别与总截止读取器 | ~0.85k 行 |
| `capstan-audio` | 解码链、播放线程、共享输出、命令 / 事件通道、进度快照、无缝与混音推流 | ~18k 行 |
| `capstan-audio-simd` | 采样转 PCM 的 AVX2 / SSE2 内核，标量兜底 | ~0.48k 行 |
| `capstan-audio-exclusive` | WASAPI 独占输出、格式协商、渲染线程与失联重建；非 Windows 平台提供显式不可用空实现 | ~3.1k 行 |
| `capstan-analysis` | 离线 BPM / 节拍 / 乐句 / 能量 / 响度 / 调性分析、智能混排与自动混音规划 | ~4.4k 行 |
| `capstan-lyrics` | 多源歌词搜索、匹配、罗马音与侧文件事务写入 | ~6.8k 行 |
| `capstan-pkg` | 插件包 / 主题包下载、校验、解压与原子安装 | ~4.6k 行 |
| `capstan-plugin-api` | 插件 WIT 契约、宿主事件与媒体模型 | ~2.3k 行 |
| `capstan-plugin-host` | 插件清单门控、HTTP 代理、存储、密钥、串行事件派发与看门狗 | ~4.7k 行 |
| `capstan-plugin-wasm` | wasmtime 运行时、组件实例缓存、宿主导入与字节流适配 | ~3.1k 行 |
| `capstan-theme` | 主题 manifest、令牌、资源包与对比度校验 | ~2.8k 行 |
| `capstan-taskbar` | Windows 任务栏缩略图与缩略图工具栏，FFI 与窗口子类化隔离在此 | ~1.0k 行 |
| `capstan-ui` | GPUI 视图与组件、播放 / 曲库 / 歌词实体、主题运行时 | ~66k 行 |
| `capstan-app` | 二进制入口、单实例互斥、全局快捷键绑定与崩溃诊断装配 | ~0.7k 行 |

## 快速上手开发

需要 Rust 1.99.1 以上。首次构建需编译约 900 个包的完整 GPUI 依赖树，耗时数分钟，此后增量构建较快。

```bash
cargo run -p capstan-app                # 启动
cargo run -p capstan-app -- <path-to-file>    # 启动并导入这个文件 / 目录
```

Rust 无代码级热更新，修改 `.rs` 后需重新编译并重启；Windows 下运行中的 exe 会被锁定。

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

CI 另有三类门禁：`gpui` 只允许出现在 `crates/capstan-ui/src/platform.rs` 的 grep 断言；
Windows 上完整跑 fmt / clippy / test；Ubuntu、macOS、Windows 三平台矩阵执行
`cargo check --workspace`、`cargo clippy --workspace --all-targets -- -D warnings`、平台敏感 crate 测试
与带 broken-intra-doc-links 检查的 `cargo doc --workspace --no-deps`；另有 `cargo-audit` 依赖漏洞门禁。
打 `v*` 标签会触发 Release 工作流，Windows 分发包包含 `capstan.exe` 与用于崩溃行号的 `capstan.pdb`。

Capstan 是单实例程序：同一数据目录只允许一个主进程。再次启动时，命令行路径会转发给
已运行的窗口并直接退出，不会并发写 SQLite 或 JSON 状态。

其他常用命令：

```bash
cargo doc --workspace --no-deps                    # 本地检查 Rustdoc；CI 会在三平台执行
CAPSTAN_DEBUG_IMPORT="<path-to-file>" cargo run -p capstan-app   # 指定另一批测试素材
CAPSTAN_LOG=debug cargo run -p capstan-app         # 调整日志级别（off/error/warn/info/debug/trace）
```

用户数据位于 `%APPDATA%\Capstan\`，macOS 为 `~/Library/Application Support/Capstan`，Linux 为 `$XDG_DATA_HOME/Capstan`：
`capstan.db` 存曲库、分析缓存、收藏、关注、最近播放、自建歌单与封面索引；`settings.json` `resume.json` `queue.json` `queue-order.json` `plugin-queue.json` `mix_overrides.json` `roots.json` `search-history.json` 存小状态；
外加 `covers/`、`logs/`、`plugins/`（已安装插件）、`plugins-data/`（插件配置与存储）、`themes/`（第三方主题）与 `import-queue/`（单实例参数转发）。
日志写入 `logs/app.log`，单文件 5 MiB、保留三份历史；只记录本项目 crate 的日志，避免依赖日志刷掉历史；panic 的位置与 backtrace 追加到 `logs/crash.log`。如需重建数据目录，删除该目录即可。

## 平台支持

- **Windows**：完整功能，包括 WASAPI 独占输出、任务栏缩略图与工具栏、无边框窗口缩放。
- **macOS / Linux**：workspace 纳入 `cargo check` 矩阵；共享输出可用，WASAPI 独占后端返回“不支持”并自动回退。任务栏集成使用空实现。
- 音源、插件与主题包格式跨平台一致；平台差异集中在 `capstan-taskbar`、`capstan-audio-exclusive` 和 GPUI 平台层。

## 许可

MIT OR Apache-2.0 双许可，全文见 [LICENSE-MIT](LICENSE-MIT) 与 [LICENSE-APACHE](LICENSE-APACHE)。
Copyright 2026 JDBeWL。

第三方组件保留各自许可：`gpui-pre` / `gpui-component` / `gpui-base` / `cpal` / `lyrics-helper` 为 Apache-2.0；
`wasmtime` 为 Apache-2.0 WITH LLVM-exception；
`lofty` / `crossbeam` / `serde` / `reqwest` / `rubato` / `image` / `ape-decoder` / `sha2` / `chrono` / `rustfft` / `keyring` 为 MIT OR Apache-2.0；
`rusqlite` / `wasapi` / `wana_kana` / `oxideav-wavpack` / `zip` 为 MIT，`opus-pure` 为 BSD-3-Clause；
`symphonia` 为 MPL-2.0，`walkdir` 为 Unlicense OR MIT。内嵌图标数据派生自 Lucide v0.544.0，采用 ISC 许可；
界面字体 Saira 为 SIL OFL 1.1，许可全文见 `crates/capstan-ui/assets/fonts/Saira-OFL.txt`。
