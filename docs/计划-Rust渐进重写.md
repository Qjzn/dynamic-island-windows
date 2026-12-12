# 计划：Rust 渐进重写（岛体先行 · 每步可回退）

> 2026-12-11 · 基线 `E:/zdwork/Verjot-Island` @ `0ac7174` / 2.0.7
> 配套评估见 `docs/评估-Rust重写-2026-12-11.md`

## 进度

| 阶段 | 状态 | 数字 |
| --- | --- | --- |
| P0 准备 | **完成 2026-12-11** | rustc 1.100.1（gnu host，无需 VS）；workspace + 探针跑通；release exe **0.27 MB** |
| P1 空壳 | **机器可验项全通过 2026-12-11（余 5 项需真人）** | 首帧 **39–47 ms**、空闲 WS **18.8 MB**、70 秒 2,760 帧稳在 20.0 MB（GDI/USER 恒定 11/6）；分层窗口/抗锯齿/阴影/中文排版/IME 上下文/PerMonitorV2（合成 144 dpi → 1.5× 正确）/点击穿透（NCHITTEST 断言）/全屏隐藏（真全屏窗口验证）/单实例互斥（与 WPF 版对撞）/托盘图标/Ctrl+Alt+J（冲突与注册双向验证）全部落地。**2026-12-12 桌面实测：--regress 60/60 全通过**（真实鼠标键盘驱动运行中的岛，覆盖窗口壳层/命中/热键/鼠标/右键菜单含键盘导航/托盘/全屏/DPI 144+216/像素/单实例/泄漏/退出）。本机实为 225% 单屏 2560×1600。余 1 项需真人：把托盘图标从溢出浮出框拖到任务栏固定后测左右键 |
| P2 视觉 | **进行中：超采样 / 内容宽度 / 休息条 / 截图排除已落地并像素闭环** | 2× 超采样 + 2×2 盒式降采样；alpha 传递函数校正后 alpha=181、预乘 (14,14,17)，桌面像素 = 预测合成逐通道相等。内容驱动宽度复刻 `CompactWidth`（含两遍布局与 Collapsed Margin 语义）；空闲 2.5 s 折叠为 72×7 横条、alpha 235、工作集 **35.2 → 2.5 MB**、空闲零重绘；`WDA_EXCLUDEFROMCAPTURE` + `CaptureHidden ?? !NvidiaRecorderRunning()` + 30 s 复查 + 菜单开关。**2026-12-12 桌面实测：--regress 125/125 全通过**（M 内容宽度与文字排版 24 / N 休息条 20 / O 截图排除 21；修掉时钟 DIP→设备缩放缺失与双重居中两个真实渲染缺陷，并统一绘制/导出尺寸口径）。余：展开态尺寸与形变动画（G2：50 次展开 WS 增幅 ≤ 2 MB） |

实测见 `docs/日志-Rust探针.md`，代码在 `island/`。

## 0. 四条铁律

1. **一次只赌一个能力。** 每周只动一个子系统，周五必须有一个能双击运行的快照。
2. **任何阶段都能回去。** 安装包同时带新旧两个 exe，`daoji.exe --classic` 启动 WPF 全量；新岛连续 3 次启动崩溃自动写 marker 并回退。
3. **数据格式不动。** `Documents\Verjot\settings.json` 与 `速记\*.md` 是契约，两个实现读写同一份文件。
4. **每阶段复测同一组数字。** 变差就停在本阶段，不带病前进。

## 1. 目标与验收线

| 指标 | 现状（实测） | 目标 | 怎么测 |
| --- | --- | --- | --- |
| 折叠空闲 WS | ~90 MB（展开后 145–197） | **≤ 50 MB**，展开峰值 ≤ 90 MB | 启动静置 60s 取中位数 |
| 冷启动到可见 | 秒级 | **≤ 400 ms** | `--probe-start` 打点 |
| 安装包 | 52.9 MB | **≤ 10 MB** | ISCC 产物 |
| 稳态 CPU | 0.3–0.5% | ≤ 0.3% | PerfMon 60s 均值 |
| 稳定性 | 展开 50 次后 WS 增幅未知 | **≤ 2 MB** | `--probe-soak 50` |
| 中文输入 | 系统原生 | 不打折 | 微软拼音 20 字 + 候选窗定位 |

## 2. 架构与目录

```
island/                        cargo workspace
├─ Cargo.toml
├─ crates/
│  ├─ daoji-core/              纯逻辑，无窗口：活动队列、通知模型、设置、数据路径、管道协议
│  ├─ daoji-win/               Win32 封装：分层窗口、D2D 渲染器、托盘、热键、剪贴板、IME
│  ├─ daoji-island/            bin：常驻岛主程序
│  ├─ daoji-probe/             bin：探针（G1–G4 验收都在这里先跑通）
│  └─ daoji-audio/             wasapi loopback + MP3（P3 才加）
└─ xtask/                      构建、打包、签名、发版
```

现有代码 → Rust 落点（谁搬、谁留）：

| 现有文件 | 落点 | 阶段 |
| --- | --- | --- |
| `MainWindow.Activity.cs`（活动队列） | `daoji-core::activity` | P1 |
| `Services/Settings.cs`（439 行） | `daoji-core::settings` | P1 |
| `Services/VerjotFiles.cs`（259 行，数据目录/速记） | `daoji-core::store` | P1 |
| `Services/TrayMenu.cs` / `Hotkeys.cs` / `Native.cs` | `daoji-win::tray` / `::hotkey` | P1 / P3 |
| `MainWindow.xaml.cs` + `Glass`/`Liquid`/`LiquidGlass`（3.1k 行） | `daoji-win::window` + `::render` | P1–P2 |
| `Views/*`（2.8k 行自绘控件） | `daoji-win::widgets` | P2 |
| `MainWindow.Alerts.cs` + `Views/NotificationStack.cs` | `daoji-core::notice` + `::widgets` | P3 |
| `Services/AudioService.cs` + `Verjot/Services/MeetingRecorder.cs` | `daoji-audio` | P3 |
| `MainWindow.Tools.cs`（剪贴板） | `daoji-core::clip` | P3 |
| `Verjot/StickyNote/*`（3.5k 行 RichEdit） | **保留 WPF**，P4 走管道 | P4 |
| `Services/Updater.cs` | 保留 WPF 版，Rust 侧 P5 调它 | P5 |
| `MainWindow.*Check.cs`（~2k 行调试） | 换 `cargo test` + `daoji-probe` | 全程 |

### 进程模型

```
daoji-island.exe (Rust, 常驻, ~40MB)
   │  \\.\pipe\daoji.v1  ·  JSON Lines  ·  每行一个事件
   ▼
daoji-notes.exe (WPF, 按需, 打开便签/设置才启动)
```

协议 v1（先定死，后面只加版本号）：

| 方向 | 事件 | 载荷 |
| --- | --- | --- |
| 岛 → 便签 | `notes.open` | `{file?: string}` |
| 岛 → 便签 | `settings.open` | `{page?: string}` |
| 岛 → 便签 | `theme.changed` | `{dark: bool, accent: string}` |
| 便签 → 岛 | `note.appended` | `{file: string, text: string}` |
| 便签 → 岛 | `settings.saved` | `{changed: string[]}` |
| 便签 → 岛 | `window.closed` | `{}` |

### 数据契约（最容易出事的地方）

- `settings.json` 是 .NET `JsonSerializer` 默认序列化：**PascalCase、区分大小写、缩进 2 空格**。Rust 侧必须 `#[serde(rename_all = "PascalCase")]` **加上** `#[serde(flatten)] extra: Map<String, Value>` —— 不认识的新字段原样写回，否则旧版升级到新版再回退会丢设置。
- 写入必须原子：写 `settings.json.tmp` → `rename`。旧版是直接覆盖，新版不能比它差。
- 速记 md **只追加不改写**（`VerjotFiles.AppendNote` 的语义），图片目录 `速记\图片\`。
- 单实例互斥名沿用 `Verjot.SingleInstance`，新旧实现互斥——这正好防止两个岛同时跑。

## 3. 阶段表

| 阶段 | 周期 | 做什么 | 门禁（全过才进下一阶段） | 回退 |
| --- | --- | --- | --- | --- |
| **P0 准备** | 1 周 | 装 rustup + MSVC Build Tools；建 workspace 骨架；`xtask build/pack`；探针窗口能显示一张抗锯齿半透明圆角 | 探针 exe ≤ 15MB，能跑在干净 Win10 上 | 无（不影响主线） |
| **P1 空壳** | 2 周 | 分层窗口 + D2D 软件渲染 + 帧时钟 + 托盘 + 热键 + 单实例 + 读设置 + 只画一个空胶囊 | **G1**：WS ≤ 45MB / 启动 ≤ 300ms / 100%+150% DPI 与双屏正确 / 全屏自动隐藏 / 形状外穿透 / 置顶自愈 | `--classic` |
| **P2 视觉** | 3 周 | 胶囊形态、呼吸、弹簧展开收起、菜单形变、玻璃质感、10 套主题读入 | **G2**：与 WPF 版并排 10 张截图评审"不输"；展开 50 次增幅 ≤ 2MB；拖动不掉帧 | `--classic` |
| **P3 能力** | 2.5 周 | 录音（loopback + MP3）、电平、计时、剪贴板历史、通知 + 任务栏闪动兜底、活动队列 | **G3**：连录 60 分钟不丢样本；MP3 可播；电平与旧版差 ≤ 1dB；剪贴板预算生效 | 能力级开关：录音可回落旧版 |
| **P4 便签交接** | 2 周 | WPF 降级为 `daoji-notes.exe`（`--pipe` 模式），由岛按需拉起 | **G4**：断线自动重连；交替用新旧版各 20 次，md 与 settings 无差异 | `--classic` |
| **P5 切换默认** | 1 周 | 默认启动 Rust；旧版留 `--classic`；升级器处理双 exe；发 3.0.0-beta | **G5**：包 ≤ 10MB；旧→新、新→旧升级各走一遍；崩溃回退真实触发一次 | 分发改回 2.0.x 安装包 |

合计约 **11.5 周**。P1 末就能发一个"只有壳"的内测版收集稳定性数据，不必等全部做完。

## 4. 每周节奏

- **周一**：只开一个能力，写下本周验收数字（照 §1 表填目标值）。
- **周三**：出第一版能跑的样子，自己用 15 分钟（打中文、切主题、开全屏视频）。
- **周五**：跑一次 §5 的度量，把数字贴进当周 commit message；不达标不进下一项。
- **禁止**：同一周同时改视觉和音频；同时改协议和数据格式。

## 5. 每阶段复测（一条命令）

```bash
cargo run -p daoji-probe -- --report          # WS / 峰值 / 启动 / 句柄 / 展开50次增幅
daoji-island.exe --probe-soak 50              # 展开压力
```

产出一行粘进 commit：

```
P2 空闲 42.1MB 峰值 78.4MB 启动 268ms 包 6.8MB soak+1.2MB
```

## 6. 风险与对策

| 风险 | 触发信号 | 对策 |
| --- | --- | --- |
| 中文 IME 候选窗错位 | P1 探针打拼音就发现 | 输入代理改为隐藏 RichEdit 子窗口，只借它的 IME 通道 |
| 玻璃质感做不回 | G2 截图评审不过 | 降级为 DWM 系统背景 + 纯色胶囊；不要为了质感加 GPU 依赖 |
| 双 exe 升级打架 | 旧版升级时锁文件 | 升级前先发管道 `app.quit`，等 3s；失败则提示重启 |
| 设置字段丢失 | G4 交替读写比对不过 | `serde(flatten)` 保留未知字段 + 单测锁死"读入→写回字节级等价" |
| 通知权限 | G3 拿不到 `Allowed` | 维持闪动兜底；读正文做成可选组件，不阻塞主线 |
| DPI/多屏回归 | G1 在 150% 笔记本上错位 | 只信 PerMonitorV2 + 每次都用 `GetDpiForWindow`，禁止缓存 DPI |
| 工期超支 | 任一阶段超 1.5 倍 | 砍 P2 的特效档位（先只做深色胶囊），不砍 P3 的录音 |

## 7. 第一周可执行清单

1. 装工具链：`rustup`（stable）+ VS Build Tools（C++ 桌面工作负载）→ `cargo -V` 能出版本。
2. `cargo new crates/daoji-probe` → 探针只做一件事：**一个 460×118 的分层窗口，D2D 画 24px 圆角 + 2px 内描边 + 外阴影，跟着鼠标不抢焦点**。
3. 同窗口加一个自绘输入框，用微软拼音打"今天下午三点开会"，检查候选窗贴不贴光标、退格是否丢字。
4. 加 `RegisterHotKey` + `tray-icon` + `CreateMutexW("Verjot.SingleInstance")`，验证和现有 WPF 版互斥。
5. 用 `--probe-soak 50` 量第一次 WS：目标 ≤ 45MB；把数字写进 `docs/日志-Rust探针.md`。

## 8. 明确不做

- ❌ 第一阶段引 egui / windows-reactor 当基石（一个 IME 弱、一个 API 还在变）。
- ❌ 一次性删 WPF 代码：P4 之前 `Verjot/` 目录一行不动。
- ❌ 改数据格式或目录结构：迁移成本远大于收益。
- ❌ 追 Windows 11 专属 API：目标仍是 Win10 1809+。
