# 屏幕实译（ScreenTrans）

日文 Galgame 选区实时翻译覆盖工具：鼠标框选屏幕上的对话框区域 → 本机 OCR 识别日文 → 本地 llama.cpp 运行 `zhiyi-ime-translator-0.5B` 译为中文 → 置顶、点击穿透的覆盖层把中文绘制在原文位置。

**覆盖层只做屏幕像素覆盖：不修改、不注入、不保存、不写回任何原程序/游戏的内容。**

- 版本：0.1.0-p1（性能优化：内存占用与空闲 CPU）
- 平台：Windows 10 2004+ / Windows 11 x64（PerMonitorV2 DPI）
- 技术栈：Rust 1.95 + eframe/egui 0.33.3（Glow + AccessKit）+ windows-sys 0.61
- 仓库：https://github.com/gura8390/ScreenTrans

## 1. 功能概览

| 模块 | 说明 |
| --- | --- |
| 选择区域 | 全屏遮罩（35% 黑）内按住鼠标左键拖动框选，2px 澄明蓝边框 + 尺寸标签；`Esc` 或右键取消；坐标为物理像素 |
| 本地 OCR | **只探测并调用** `http://127.0.0.1:1225` 上已运行的本机 OCR HTTP 服务（`/api/ocr/get_options`、`/api/ocr`，`ocr.language=japan`、`tbpu.parser=none`、`data.format=dict`）。**任何情况下都不启动、不结束 OCR 进程；未检测到就报错提示用户手动启动** |
| 本地翻译 | 自带 `llama-server.exe`（`runtime/llama-vulkan` 优先，`runtime/llama-cpu` 回退）+ `zhiyi-mt-v5-1226-Q4_K_M.gguf`（322 MB，470M 参数，SHA-256 `33aa67c7abf3b9edf1e61383921c9e39bc7b1653de999ce1a47beda275c9e309`）；模型卡原始 prompt，greedy，`stop=<\|im_end\|>`；启动参数 `-c <ctx> -ngl 99 --no-webui -np 1 -ctk q8_0 -ctv q8_0 -fa on --sleep-idle-seconds 30`（空闲 30 s 休眠释放模型缓冲区，下一次请求自动唤醒） |
| 实时流水线 | 每 250 ms 截取选区 → 96 像素宽灰度缩略图「变化格子占比」检测（灰度差 >12 的格子占比 ≥ 阈值，默认 1.0%）→ 画面稳定 350 ms（等逐字显示结束）→ OCR → 段落合并 → 逐段翻译（LRU 2048 缓存，上一段日文作 `Context`）→ 覆盖层重绘 |
| 段落合并 | 同一文本框的多行按「行距 ≤ 1.2×行高 + 水平重叠 ≥ 40% + 左缘对齐 + 宽度相近（0.3×–1.6×）」合并成一段整段翻译；角色名/独立文本框单独成段 |
| 覆盖层 | `WS_EX_LAYERED｜WS_EX_TRANSPARENT｜WS_EX_TOPMOST｜WS_EX_TOOLWINDOW｜WS_EX_NOACTIVATE`；`UpdateLayeredWindow` 逐像素 alpha；`SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` 不进入截图；每段按原文框铺底（自动取框内中位色 / 白 / 深灰 / 黑）并排版中文（按行高自适应字号，最小 10 px，自动换行，垂直居中） |
| 界面 | 三页：实时翻译 / 译文记录 / 使用说明；设置五类：通用 / 模型 / 识别 / 覆盖层 / 本地服务；关于。澄明原生工具风（0px 直角、1px 细线、无阴影、双密度、四强调色、浅/深/跟随系统、楷体/雅黑、50–175% 缩放） |
| 托盘 | 打开主窗口 / 设置 / 退出；悬停提示「屏幕实译」；关闭主窗口默认隐藏到托盘（可关） |
| 自启动 | 设置内开关，在 `%APPDATA%\Microsoft\Windows\Start Menu\Programs\Startup\屏幕实译.lnk` 创建/删除快捷方式（参数 `--minimized`），不写注册表；开关状态以系统真实状态为准 |
| MCP | 本机 Streamable HTTP：`http://127.0.0.1:1227/mcp`，18 个工具，见 [MCP.md](MCP.md) |
| 单实例 | `Local\ScreenTrans.SingleInstance`；重复启动会唤回已有主窗口并退出 |
| 快捷键 | 不注册任何全局热键。界面内仅标准 `Tab/Enter/Space/Esc`、`Ctrl+,` 打开设置、`Ctrl+Q` 退出 |

## 2. 使用流程（5 个按钮）

```
启动模型  →  选择区域  →  开始翻译  →  停止翻译  →  关闭模型
```

| 状态 | 启动模型 | 关闭模型 | 选择区域 | 开始翻译 | 停止翻译 |
| --- | --- | --- | --- | --- | --- |
| 模型未启动 / 启动失败 | 启用 | 禁用 | 禁用 | 禁用 | 禁用 |
| 模型加载中 | 禁用 | 禁用 | 禁用 | 禁用 | 禁用 |
| 模型已就绪 · 无区域 | 禁用 | 启用 | 启用 | 禁用 | 禁用 |
| 模型已就绪 · 有区域 | 禁用 | 启用 | 启用 | 启用 | 禁用 |
| 翻译中 | 禁用 | 禁用 | 禁用 | 禁用 | 启用 |
| 已停止（保留模型与区域） | 禁用 | 启用 | 启用 | 启用 | 禁用 |

- 「开始翻译」会先探测 OCR 服务；不在线则不进入翻译，并在状态横幅给出中文原因与手动启动示例。
- 翻译中 OCR 掉线：覆盖层保留最后一帧，横幅提示并按「稳定等待」节奏自动重试；OCR 恢复后自动继续。
- 「关闭模型」结束 `llama-server` 子进程；退出应用时同样会结束它（超时 2.5 s 按 PID 强制结束，保证无残留）。
- 停止翻译后：程序与 `llama-server` 的工作集被立即收缩；`llama-server` 空闲 30 s 后自行休眠（释放模型缓冲区，约 WS 500→125 MB）；模型就绪且无翻译活动满 60 s 后自动关闭模型进程（横幅提示「空闲 60 秒，模型已自动关闭…」），只剩主程序（空闲 CPU 0.000%）。下次翻译前再点「启动模型」即可（空闲自动关闭时长可在「设置 → 模型」调整，0 = 关闭）。

## 2.1 性能特性（0.1.0-p1 优化结果）

测量环境：release 构建、Windows 11、RTX 5060 Laptop（Vulkan）、960×220 选区；后台静默运行（窗口隐藏或移到屏幕外），数据为 `GetProcessMemoryInfo` / CIM `Win32_PerfFormattedData_PerfProc_Process` / `GetProcessTimes` 实测。

| 状态 | 主程序 WS | 主程序提交 | llama-server WS / 提交 | 空闲 CPU（主程序） |
| --- | --- | --- | --- | --- |
| 0.1.0 基线：启动（隐藏） | 124.7 MB | 136.7 MB | — | 0.000% |
| 0.1.0 基线：模型就绪 | 129.3 MB | 139.4 MB | 499.5 MB / 728.7 MB（空闲 CPU 0–1.6% 抖动） | 0.156% |
| 0.1.0-p1：启动（隐藏，已收缩） | 41.3 MB | 103.2 MB | — | 0.000% |
| 0.1.0-p1：隐藏到托盘后 | 7.4 MB | 101–103 MB | — | 0.000% |
| 0.1.0-p1：模型就绪（刚加载） | 42.9 MB | 102.1 MB | 499.8 MB / 614.3 MB（peak WS 507，专用工作集 154.6 MB） | 0.000% |
| 0.1.0-p1：模型空闲 30 s 后休眠 | — | — | 125.3 MB / 131.1 MB（唤醒约 0.5–0.9 s） | — |
| 0.1.0-p1：空闲 60 s 自动关闭模型后 | 10.7 MB | 102.8 MB | 无进程 | 0.000%（12 s 内 0 s） |
| 0.1.0-p1：翻译中（测试夹具静态画面轮询） | 14.3 MB | 103.0 MB | 使用中 | 0.469%（测试夹具每 250 ms 解码 PNG 的开销；真实 BitBlt 截图更低） |
| 0.1.0-p1：停止翻译后 | 6.7 MB | 103.6 MB | 已收缩 | 0.0000% |

说明：
- 主程序剩余提交内存（约 103 MB）中大头是 NVIDIA OpenGL 驱动（`nvgpucomp64.dll` 110 MB / `nvoglv64.dll` 40.9 MB 映像的私有页）与 egui/字体堆；这部分由渲染后端与驱动决定。
- 已实测后放弃的方案：`-lm none/dio`（WS 320 MB 但专用工作集 154.6→276.5 MB、提交 614→736 MB，更差）；纯 CPU 后端或 `-ngl 0`（WS 694–708 MB、延迟 0.11–0.18 s，更差）；`--no-mmap` 在当前 llama.cpp 版本为非法参数；`--poll 0` 不能消除休眠态 llama-server 的偶发 tick；`-np 1 --no-warmup` 反而使 WS 涨到 559–648 MB 且首请求 2.0 s。
- 空闲 CPU 的保证：停止翻译/隐藏窗口后主程序线程全部阻塞等待（管道、MCP、覆盖层、模型线程均无周期唤醒），工作集被收缩；60 s 后连 llama-server 也关闭。完整轮次与数据见 [docs/验收记录.md](docs/验收记录.md)。

## 3. 运行前提

1. Windows 10 2004 及以上 / Windows 11 x64。
2. **本机 OCR 的本地 HTTP 服务已由你手动启动**（本程序只探测，不会代为启动）。例如在 OCR 目录执行：

   ```powershell
   OCR.exe --serve --port 1225 --language japan
   ```

   程序默认访问 `http://127.0.0.1:1225`（可在「设置 → 识别 → OCR 服务地址」修改）。
3. `runtime/` 完整：`llama-vulkan/llama-server.exe`（或 `llama-cpu/`）与 `models/zhiyi-mt-v5-1226-Q4_K_M.gguf`。便携包已随带；源码仓库需运行 `tools/fetch-runtime.ps1` 下载。

## 4. 目录结构

```
ScreenTrans/
├ Cargo.toml / Cargo.lock
├ build.rs                 # 嵌入 PerMonitorV2 清单与多分辨率应用图标
├ assets/                  # app.ico、内嵌字体 FZGWKaiS.ttf
├ src/
│  main.rs                 # 入口、单实例、窗口创建
│  app.rs                  # egui 界面（三页、设置、关于、确认弹窗）与 MCP 命令分发
│  config.rs               # 配置读写、严格校验、数据目录（SCREENTRANS_DATA_DIR 可隔离）
│  shared.rs               # 共享状态/命令/事件类型
│  model.rs                # llama-server 生命周期、zhiyi prompt、/completion、输出清理
│  ocrclient.rs            # 本机 OCR HTTP 客户端（只探测与识别）
│  http.rs                 # 极简本机 HTTP/1.1 客户端
│  capture.rs              # GDI BitBlt 截图、缩略图、变化检测、PNG 编码
│  pipeline.rs             # 轮询→稳定→OCR→段落合并→翻译→覆盖层；单元测试
│  overlay.rs              # 置顶穿透覆盖层（CDC/DIB 文本排版 + UpdateLayeredWindow）
│  selector.rs             # 全屏选区遮罩窗口
│  gdi.rs                  # 32bpp DIB 文本绘制辅助
│  tray.rs                 # 系统托盘（NOTIFYICON_VERSION_4）
│  autostart.rs            # 启动文件夹 .lnk 创建/移除（PowerShell WScript.Shell）
│  mcp.rs                  # MCP Streamable HTTP 服务（JSON-RPC 2.0）
│  winutil.rs              # 宽字符、时间
│  ui/theme.rs             # 澄明原生工具风令牌与全局样式（与工作区 OCR 工程同源）
│  ui/widgets.rs           # 自绘控件（按钮/导航/开关/滑块/下拉/横幅/居中模态等）
│  ui/event_loop.rs        # 隐藏窗口事件循环包装（托盘隐藏时仍能处理重绘请求）
├ runtime/                 # 不入库：llama.cpp 运行时与 GGUF（fetch-runtime.ps1 下载）
├ tools/
│  build.ps1               # MSVC + cargo 构建、测试、打包
│  _cargo.cmd              # 注入 vcvars64 / Windows SDK 库路径后调用 cargo
│  fetch-runtime.ps1       # 下载 llama.cpp b13865（Vulkan + CPU）与 GGUF 并校验 SHA-256
│  tests/                  # 后台自动化测试（MCP 驱动，见 §7）
├ docs/验收记录.md
├ MCP.md                   # MCP 接入说明
└ LICENSE (MIT)
```

## 5. 构建与打包

环境：Rust 1.95（`x86_64-pc-windows-msvc`）、MSVC C++ Build Tools（`link.exe`）、Windows SDK 库（`um\x64\kernel32.lib`、`ucrt\x64\ucrt.lib`）。

```powershell
# 运行库（源码仓库首次）
powershell -ExecutionPolicy Bypass -File tools\fetch-runtime.ps1

# Debug 构建 + 单测
powershell -ExecutionPolicy Bypass -File tools\build.ps1 -Test

# Release 构建 + 单测 + 便携包（dist\ScreenTrans 与 dist\ScreenTrans-0.1.0-win-x64.zip，含 SHA256SUMS.txt）
powershell -ExecutionPolicy Bypass -File tools\build.ps1 -Release -Package -Test
```

- `tools\build.ps1` 自动用 `vswhere` 或 `C:\BuildTools` 定位 `vcvars64.bat`；若系统未安装 Windows SDK 库，会自动尝试 `sdk-libs\`、`D:\codex\05-环境\YuYbUuRu-build\windows-sdk-x64\c`，也可用 `-SdkLibraryRoot` / `-VisualStudioPath` 指定。
- 源码仓库未包含 `runtime/`（约 600 MB 解压后）与 `target/`、`dist/`。

## 6. 配置

配置文件：`%LOCALAPPDATA%\ScreenTrans\config.json`（原子写入；损坏时回退默认并提示，原文件保留）。
日志：`%LOCALAPPDATA%\ScreenTrans\logs\llama-server.log`、`startup-error.log`。
导出：`%LOCALAPPDATA%\ScreenTrans\exports\history-YYYYMMDD-HHMMSS.txt`。
环境变量 `SCREENTRANS_DATA_DIR` 可把配置/日志/导出隔离到指定目录（测试用）。

| 键 | 默认 | 说明 |
| --- | --- | --- |
| `theme` | `system` | system / light / dark |
| `accent` | `blue` | blue / teal / indigo / amber（澄明蓝 / 青瓷绿 / 暮山紫 / 琥珀金） |
| `font` | `kai` | kai（方正公文楷体）/ yahei |
| `density` | `standard` | standard / compact |
| `ui_scale` | `1.0` | 0.5–1.75 |
| `sidebar` | `full` | full / compact（启动时侧栏；窗口宽 <980 pt 自动折叠 84 pt） |
| `close_to_tray` | `true` | 关闭主窗口时隐藏到托盘（隐藏后收缩工作集） |
| `autostart` | `false` | 登录时启动（启动文件夹快捷方式） |
| `start_minimized` | `false` | 启动时最小化到托盘 |
| `model` | `zhiyi-0.5b` | 当前仅内置该模型 |
| `ctx_size` | `1024` | 1024 / 2048 / 4096（加载时生效；1024 已覆盖 system+Context+单段+128 token 译文） |
| `max_tokens` | `128` | 32–256 |
| `use_history` | `true` | 上一段日文（末 80 字符）作为 `Context` |
| `idle_unload_secs` | `60` | 模型就绪且停止翻译后无活动超过该秒数 → 自动关闭模型进程，只剩主程序（0 = 关闭该功能） |
| `ocr_url` | `http://127.0.0.1:1225` | 本机 OCR 本地 HTTP 地址（必须 `http://` 开头） |
| `ocr_language` | `japan` | japan / chinese / chinese_cht / en / korean / cyrillic / v6_tiny |
| `ocr_cls` | `false` | 方向纠正 |
| `ocr_side_limit` | `960` | 960 / 2880 / 4320 / 999999（无限制） |
| `poll_ms` | `250` | 轮询间隔 150–2000 ms |
| `stable_ms` | `350` | 稳定等待 0–1500 ms |
| `change_threshold` | `1.0` | 变化格子占比阈值 0.2–10.0 %（灰度差 >12 的缩略图格子占比） |
| `overlay_opacity` | `100.0` | 背景不透明度 50–100 % |
| `overlay_bg` | `auto` | auto（取框内中位色）/ white / dark / black |
| `overlay_text` | `auto` | auto（按底色亮度）/ black / white |
| `overlay_font` | `fit` | fit（按行高自适应）/ 14 / 16 / 18 |
| `overlay_min_font` | `10.0` | 8–24 px |
| `mcp_enabled` | `true` | 启用 MCP 服务 |
| `mcp_port` | `1227` | 1024–65535；修改后立即重启 MCP 服务 |

`update_config` 对非法取值返回中文错误（不静默回退）。

## 7. 测试

- 单元测试：`cargo test`（`pipeline::tests`：多行合并、角色名分离、非日文/低分过滤、假名间空格清理）。
- 后台端到端：`tools\tests\run-e2e.ps1`（需先手动启动本机 OCR 服务）。脚本以隔离数据目录 `--minimized` 启动程序，通过环境变量 `SCREENTRANS_TEST_CAPTURE` 用夹具 PNG 代替真实截屏、`SCREENTRANS_TEST_OVERLAY_DUMP` 把覆盖层渲染结果转储为 PNG/JSON（不显示任何窗口），再用 MCP 驱动完整流程并用 OCR 复核覆盖层转储 PNG 中的中文。

测试结果与各专项记录见 [docs/验收记录.md](docs/验收记录.md)。

## 8. 已知限制

- **独占全屏**：游戏使用独占全屏 DirectX 时 GDI 区域截图可能全黑。程序会检测并提示改用窗口化/无边框窗口模式，未实现 WGC/DXGI 回退。
- **竖排日文**不支持（OCR 与段落合并按横排设计）。
- 覆盖层固定在所选区域，不可拖动；术语表、多模型切换未实现（仅内置 zhiyi 0.5B）。
- 0.5B 模型对长句、多句并列偶尔丢句或人名音译不准（模型能力所限）。
- 受「全程后台测试」约束，可见窗口的人工交互（鼠标拖选、按钮点击、设置弹窗、托盘菜单弹出、界面截图）未做前台实测；按钮/托盘动作与 MCP 工具走同一处理函数，窗口显示/隐藏、关窗到托盘、托盘唤回、单实例已通过 Win32 消息与屏幕外位置实测。
- 选区遮罩、设置弹窗、关于弹窗等可见界面未采集截图。
- `llama-server` 在 30 s 休眠窗口内仍可能有 0–1.5% 单 tick 抖动（其自身运行时定时器）；60 s 空闲自动关闭模型后该进程退出，系统回到 0% 空闲 CPU。若需要秒级恢复翻译而不愿重新加载模型，可把 `idle_unload_secs` 调大或设为 0（0.5–1.5% 抖动会存在）。

## 9. 许可与致谢

- 本项目：MIT（见 LICENSE）。
- 翻译模型：`zhiyi-ime/zhiyi-ime-translator-0.5B`（Apache-2.0）。
- 推理运行时：llama.cpp（MIT），预编译包 b13865。
- 界面规范与 theme/widgets/event_loop：移植自本工作区「澄明原生工具风」与 OCR 工程同源实现。
- 内嵌字体：方正公文楷体（随工作区规范提供）。
