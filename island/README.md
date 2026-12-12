# island — 岛记 Rust 侧工作区

P0/P1 探针阶段。目标是用 Win32 分层窗口 + Direct2D 软件渲染，替换 WPF 的岛体，把常驻内存从 ~90MB 压到 50MB 以内。

## 构建

```bash
# 工具链（已装在本机，PATH 未改）
export PATH="/c/Users/Admin/.cargo/bin:$PATH"

cargo build --release           # target/release/daoji-probe.exe
```

## 运行

```bash
./target/release/daoji-probe.exe              # 胶囊 + 托盘 + Ctrl+Alt+J
./target/release/daoji-probe.exe --force      # 已有实例（含 WPF 版）在跑时强制再起一个
./target/release/daoji-probe.exe --selftest   # 不用鼠标键盘，把命中测试/显隐/热键/托盘逐项打出来
./target/release/daoji-probe.exe --fullscreen-test  # 造一个真全屏窗口，验自动隐藏与恢复
./target/release/daoji-probe.exe --icon E:/zdwork/tmp/icon.ppm   # 导出托盘图标位图
./target/release/daoji-probe.exe --dump E:/zdwork/tmp/cap.ppm    # 导出胶囊最终位图（灰底合成）
./target/release/daoji-probe.exe ime          # 输入：DirectWrite 中文 + IME 上下文，打字后 Esc 退出
./target/release/daoji-probe.exe --regress    # 对正在运行的岛发真实鼠标键盘，125 项逐条 PASS/FAIL
./target/release/daoji-probe.exe --no-ss      # 关掉 2x 超采样，用于 A/B 比像素
./target/release/daoji-probe.exe --scale 1.5  # 假装监视器是别的缩放，便于在 225% 机器上验 100%
./target/release/daoji-probe.exe --text "00:07 · 录制中"  # 以一条活动文本启动（占据中心槽，时钟不覆盖）
./target/release/daoji-probe.exe --no-char    # 关掉左侧角色（settings.Character = "none"）
./target/release/daoji-probe.exe --no-rest    # 关掉空闲折叠（settings.RestMode = "always"）
./target/release/daoji-probe.exe --capture    # 强制排除截图/录屏；--no-capture 强制可被截；默认自动
```

胶囊交互：左键点岛体=隐藏，右键=菜单（显示/隐藏、导出位图、截图与录屏中隐藏、退出）；托盘左键=切换、右键=同菜单；`Ctrl+Alt+J`=切换。
空闲 2.5 秒自动折叠成 72x7 横条（鼠标掠过或点它唤醒）；胶囊宽度按内容测量，`clamp(内容+8, 200, 440)`。
两者都按 DIP 设计、按监视器缩放绘制。**默认排除截图/录屏**（无 NVIDIA 录制进程时），所以位图自检必须用 `--dump`——`--shot` / `--shotwin` 抓不到岛是正确行为。

## 代码

| 文件 | 作用 |
| --- | --- |
| `crates/daoji-probe/src/main.rs` | 分层窗口 + 32 位 DIB + `ID2D1DCRenderTarget` + `UpdateLayeredWindow`；每秒打印内存与句柄；自检/全屏测试入口 |
| `crates/daoji-probe/src/ime.rs` | 可获焦点的分层窗口：DirectWrite 中文排版、`WM_IME_*`、候选窗定位（`ImmSetCompositionWindow` CFS_POINT） |
| `crates/daoji-probe/src/shell.rs` | 单实例互斥（与 WPF 版同名 `Verjot.SingleInstance`）、托盘图标（代码画，不带 .ico）、`TrackPopupMenu` 菜单、`Ctrl+Alt+J` 注册；测试钩子 `WM_APP+2` 导出位图 / `+3` 改缩放 / `+4` 报几何 / `+5` 换文本 / `+6` 折叠唤醒 / `+7` 截图排除。**带数据的钩子走 `%TEMP%` 文件交换**（见下） |

所有模式共用一条渲染路径：内容画进顶朝下的 BGRA DIB，整帧交给 `UpdateLayeredWindow`。没有 `Region`、没有子控件、没有 GPU 设备、没有 XAML。

## 全量回归（2026-12-12）

`--regress` 在**另一个进程**里驱动正在跑的岛：真实 `SetCursorPos` + `mouse_event` + `keybd_event`，
读菜单项矩形点菜单、按 Down/Down/Enter 走键盘、造真全屏窗口、注入缩放、三次取样做像素闭环。

**125 项全通过（2026-12-12，单屏 1920x1080 / DPI 96）。** 分组：
A 窗口壳层 4 / B 命中与激活 4 / C 热键 3 / D 鼠标 6 / E 右键菜单 11 / F 托盘 1（+3 SKIP，见下）/
G 全屏 3 / H DPI 8 / I 像素 10 / **M 内容驱动宽度与文字排版 24** / **N 空闲休息条 20** / **O 截图排除 21** /
J 单实例 2 / K 泄漏 4 / L 退出 4。完整输出见 `probe/regress-125-2026-12-12.txt`。

**M18–M21 是文字的位置与字号断言**（水平居中于星号列 ±2px、垂直居中 ±2px、墨迹高度对得上 FontSize 13、
墨迹宽度对得上 `text_w`）。之前 M15/M16 只问「有没有亮像素」，所以放过了「时钟被推到最右缘、字号只有一半」
这个真实缺陷——**「有墨迹」不等于「墨迹在正确的地方、正确的大小」**。

跑法：先 `daoji-probe.exe` 起岛，再 `daoji-probe.exe --regress`。退出码 = 失败数。
岛会自己折叠，所以驱动附着时若发现它在休息态，先唤醒再跑胶囊相关分组。

**跨进程消息的三条铁律**（都实测确认，写在 `shell.rs` 注释里）：

1. UIPI 丢弃跨进程的**系统消息**（`WM_DPICHANGED`）；
2. UIPI **也丢弃 `WM_COPYDATA`**；
3. 对 `>= WM_APP` 的消息，系统把 `lparam` 当**可能的 HWND** 校验，传缓冲区指针会被拒。

⇒ 只有「整数 `wparam` + `lparam = 0`」的自定义消息可通；带数据的钩子一律走 `%TEMP%` 文件交换。

## 已测数字

| 指标 | 值 |
| --- | --- |
| release exe | **0.49 MB**（513,024 字节，含回归驱动） |
| 环境会变（断言不写死像素） | 上一轮 **2560x1600 / DPI 216**，本轮 **1920x1080 / DPI 96**；DPI 断言改为从岛查询到的几何反推期望值，两种环境同一份回归都通过 |
| 折叠后工作集 | **35.2 → 2.5 MB**（`TrimWorkingSet`），休息态帧定时器直接返回 ⇒ **空闲零重绘** |
| 休息条像素 | **646 个着色像素、bbox 74x9**（规格 72x7 + 0.8 描边）；中心 alpha **235** = round(0.92x255) |
| 225% 首帧 | **45 ms / 28.5 MB**，稳态 **29.9 MB，GDI 13 / USER 6** |
| 40 次热键显隐前后 | 46.8 → 46.9 MB，GDI 21→21，USER 23→23（**零增长**） |
| 进程入口 → 首帧可见 | **39–47 ms**（多次） |
| 空闲 WS（首帧） | **18.8 MB** |
| 70 秒压测（2,760 帧） | 18.9 → 20.0 MB 后走平，GDI/USER 句柄恒定 **11 / 6** |
| 5 分钟压测（11,880 帧，加托盘前） | 18.4 MB 走平，句柄恒定 4 / 4 |
| IME 上下文 | `ImmGetContext` 返回有效 |

对照 WPF 版：空闲 86–90 MB / 安装包 52.9 MB / publish 182.6 MB。

## 已落地 / 待验证

已落地并**机器验证**：

| 项 | 证据 |
| --- | --- |
| PerMonitorV2 DPI | 启动前设定，尺寸 = DIP × `dpi/96`，DIB 按 2× 预分配一次；`WM_DPICHANGED` 重排重绘 |
| 形状外穿透 | `SendMessage(WM_NCHITTEST)` → 岛体 **1**（HTCLIENT）、阴影边距 **-1**（HTTRANSPARENT）、`WM_MOUSEACTIVATE` → **3**（MA_NOACTIVATE） |
| 全屏自动隐藏 | 500 ms 比对前台窗口矩形与监视器矩形：真全屏窗口前置 → 隐藏；关闭 → 恢复 |
| 单实例互斥 | WPF `Verjot.exe` 在跑时，探针直接退出并说明原因；`--force` 可绕开 |
| 全局热键 | `Ctrl+Alt+J` 被 WPF 版占用 → 明确报“已被占用”；换 `Ctrl+Alt+F10` 注册成功，证明注册路径本身没问题 |
| 托盘图标 | `Shell_NotifyIconW(NIM_ADD)` 成功；槽位 `(1583,1032) 32x48` 落在任务栏带内（新图标被收进溢出面板，是 Windows 的默认行为） |
| 显隐 toggle | hide → `IsWindowVisible=false`；show → `true`；`WM_HOTKEY` 两次 → 一隐一显 |
| 150% / 225% 缩放 | 144 dpi → **720x126**、216 dpi → **1080x189**，重排居中、命中测试跟随、还原回本机 dpi 尺寸一致 |
| 右键菜单 | 5 项（4 命令 + 分隔符），鼠标点「显示/隐藏」真隐藏、点「导出位图」真写出可读 PPM、点「截图与录屏中隐藏」真翻转 affinity、Esc 无副作用、Down/Down/Enter 键盘路径同样命中 |
| 内容驱动宽度 | DirectWrite 测宽 + `clamp(内容+8,200,440)`；`"hi"` → 200.0、长中文串 → 饱和 378（`MaxWidth 300` 先封顶）、中等串与 `CompactWidth` 公式误差 < 0.05 DIP；窗口宽 / 命中测试 / 像素三者同时跟随，腾出的条带立即恢复穿透 |
| 空闲休息条 | 2.5 s 自动折叠为 72x7（上移 5 DIP、圆角 3、整层不透明度 0.92）；掠过唤醒 / 点击唤醒 / 活动阻止折叠 / 交还槽后自动再折叠全部通过；整轮循环后几何不变 |
| 截图 / 录屏排除 | `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)`；`CaptureHidden ?? !NvidiaRecorderRunning()`，30 s 自动复查，菜单开关带勾选。开启时屏幕取样 = 背景 (235,234,234)、`PrintWindow` 全黑；关闭时屏幕 (82,82,85)、`PrintWindow` (14,14,17)。DPI 变更 / 改内容 / 折叠后 affinity 均保持 |
| 像素闭环 | 预乘 **(14,14,17)**、alpha **181**、灰底合成 **(31,31,34)**；藏岛取真实背景 (240,239,239)，预测合成 (84,83,86) 与桌面实测**逐通道相等**；`PrintWindow` 独立复核一致 |
| 圆角抗锯齿 | 角弧 alpha 出现部分覆盖 `…37, 97, 152, 179…`（垂直直边、以及某些缩放下的 45° 对角线恰好落在像素边界上本就是硬跳变，所以同时横扫角弧若干行取证） |
| 文字位置与字号 | 时钟墨迹中心 = 星号列中心 ±2px、垂直中心 ±2px；墨迹高度对得上 FontSize 13 × scale、宽度对得上 `text_w`。100% 下墨迹 bbox `x127..160 y37..46`、中心 143.5（期望 144.0） |
| 绘制/导出尺寸同源 | `painted_size()` 统一四舍五入；此前 `paint` 截断而 `dump*` 取整，244.7 DIP 胶囊画出 292 却导出 293，多读的一列是上一帧残留 |
| 干净退出 | 菜单「退出」→ 窗口销毁、托盘移除、互斥与热键均释放（新实例能重新拿到） |

待**真人**验证：

1. **托盘左右键**：Windows 把新图标收进溢出浮出框，此时 `Shell_NotifyIconGetRect` 给的是折叠箭头位置，点它只会展开系统面板。回归据此 SKIP 并打印原因，不伪造通过。把图标拖到任务栏固定一次后即可真测。
2. 微软拼音真人输入：候选窗是否贴光标、退格是否丢字（`ime` 模式）。
3. 真全屏视频 / 双屏换屏的手感（机制均已机器验证）。

## 下一步

1. P2 余项：展开态尺寸 `(页宽+28, 52+页高+14)` 与形变动画（G2：50 次展开 WS 增幅 ≤ 2 MB）。
2. 托盘菜单补齐 WPF 版条目（速记、设置、关于），迁移热键配置读取。
3. 每加一个功能，同步往 `--regress` 里加断言，保持"全功能全交互"覆盖。
