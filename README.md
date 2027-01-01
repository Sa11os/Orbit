# Orbit

Orbit（星轨）是一个基于 Rust 2024 和 GPUI 的 Windows AI 任务桌面组件，支持自动发现 **Antigravity** 和 **ChatGPT** 桌面端的真实任务、实时同步状态，并一键跳转到原生应用内的对应会话。

## 启动

使用 Windows x64、Rust 稳定版 MSVC 工具链、Visual Studio C++ 生成工具和 Windows SDK。在仓库根目录运行以下命令，默认进入**实时监控**模式：

```powershell
cargo run --locked
```

如需离线查看内置示例，可传入 `--demo`；如需启动时直接静默驻留系统托盘，可传入 `--silent`：

```powershell
cargo run --locked -- --demo
cargo run --locked -- --silent
```

## 界面与功能

- **Argus 风格自定义窗口与置顶**：采用 Fluent 深浅色设计系统与无边框集成标题栏，支持 Windows 原生窗口拖拽、贴靠、最小化/最大化/关闭；标题栏右上角内置「钉在桌面」图钉按钮，可一键将窗口置顶悬浮于其他应用上方。
- **桌面歌词式「锁定到屏幕」**：标题栏新增「锁」按钮（支持全局快捷键 `Ctrl+Alt+L`），锁定后自动固定窗口位置与尺寸、隐藏窗口控制栏并启用半透明悬浮外观；通过 `DWMWA_EXCLUDED_FROM_PEEK`、窗口子类化拦截与系统前台事件钩子，即使按下 `Win+D`（显示桌面）、`Win+,` / `Win+空格`（桌面预览/切换输入法）或 `Win+M` 仍常驻桌面不消失。支持**锁定时鼠标穿透**（默认开启，悬停右上角锁图标即可即时高亮点击解锁，也可在设置中关闭穿透或调节背景不透明度）。
- **单次任务用时**：自动提取 Antigravity / ChatGPT 当前单轮消息的任务启动与完成时间戳，在任务卡片右侧实时计时展示本轮运行耗时或已完成用时（不混入整个对话的历史累计时长）。
- **GitHub 自动检查更新与一键安装**：基于 Windows 原生 WinHTTP 与 BCrypt（零额外第三方依赖），支持启动时及每 24 小时自动检查 GitHub Releases 最新正式版（API 受限时自动回退官方发布页），支持实时下载进度、中断取消、`SHA256SUMS.txt` 完整性校验以及一键启动覆盖升级安装向导。
- **后台运行与系统托盘**：默认开启「关闭窗口时隐藏到系统托盘」与「在任务栏隐藏图标」，点击关闭按钮后 Orbit 会驻留在通知区域继续监控任务并在发现新版本时弹出托盘通知；左键/双击托盘图标切换显示或隐藏，右键菜单支持显示/隐藏、锁定/解锁屏幕、置顶/取消置顶、检查更新与退出程序，设置页右上角亦提供「退出」按钮。支持 `--silent` 参数启动后直接后台驻留。
- **设置页与持久化**：点击顶部工具栏「设置」按钮进入设置页，支持配置**列表显示数量**（预设 `3 / 5 / 10 / 20 / 不限` 及 `1–50` 步进微调）、**显示本次任务用时**开关、**钉在桌面最前**、**锁定到屏幕 / 鼠标穿透 / 背景不透明度**、**后台与托盘**（关闭隐藏到托盘 / 隐藏任务栏图标）、**外观主题**（深色 / 浅色 / 跟随系统）与**软件更新**，所有偏好自动持久化至 `%LOCALAPPDATA%\Orbit\settings.json`。

## 实时监控与原生会话跳转

- **Antigravity**：只读监听 `%USERPROFILE%\.gemini\antigravity\conversation_summaries.db`、`annotations\*.pbtxt` 与运行日志，自动识别运行中的会话（`进行中`）、等待回复或完成后尚未查看的会话（`待确认`）。点击任务卡片时，优先激活对应标题的 Antigravity 窗口，否则通过原生 `antigravity://` 协议唤起并跳转。
- **ChatGPT（桌面端）**：只读监听 `%USERPROFILE%\.codex\sqlite\codex.db`、`state_5.sqlite` 与会话 rollout 日志，自动识别进行中的本地/云端对话（`进行中`）、等待审批/输入或未读完成的会话（`待确认`）。点击任务卡片时通过原生 `codex://threads/<id>` 协议直接定位到桌面端会话（未注册协议时回退到 HTTPS 会话页或激活窗口）。
- **实时状态更新**：后台通过 Windows `ReadDirectoryChangesW` 文件系统事件防抖监听数据变更，并配合 2 秒心跳兜底刷新，右上角亦提供手动「刷新」入口。

## 监听自定义本地文件

如需使用自定义任务清单，可复制示例文件后作为参数传入。仓库已忽略根目录的 `tasks.local.json`，请将私人会话链接保存在该文件中：

```powershell
Copy-Item -LiteralPath .\example.json -Destination .\tasks.local.json -Confirm
cargo run --locked -- .\tasks.local.json
```

Orbit 会自动监听该 UTF-8 JSON 文件的保存变更并实时刷新列表。每个数组元素表示一个任务：

```json
[
  {
    "source": "ChatGPT",
    "title": "整理产品评审记录",
    "status": "running",
    "url": "https://example.org/conversation/123"
  },
  {
    "source": "Antigravity",
    "title": "确认修改方案",
    "status": "waiting",
    "conversation_id": "1a3ffb31-89b4-41aa-b4fc-7399e2acc2b1"
  }
]
```

- `source` 可选 `ChatGPT` 或 `Antigravity`。
- `status` 可选 `running`（进行中）或 `waiting`（待确认）。
- `url` 支持 `https://`、`codex://` 或 `antigravity://` 链接；也可通过 `thread_id` / `conversation_id`（可选 `host_id`）直接指向原生应用会话。

## 打包与发布

- **本地构建安装包与便携版**（需已安装 Inno Setup 6，未安装时自动跳过 `.exe` 安装包仅生成便携 ZIP）：

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\packaging\Build.ps1
```

  构建产物统一输出至 `dist/`（已忽略提交）：
  - `dist/releases/v<version>/Orbit-Setup-<version>-x64.exe`（Windows x64 图形化安装向导，支持中英文双语、可选桌面快捷方式与开机自启）
  - `dist/releases/v<version>/Orbit-<version>-win-x64.zip`（解压即用的绿色便携包）
  - `dist/releases/v<version>/SHA256SUMS.txt`（SHA-256 校验清单）
  - `dist/latest/`（仅保留最新版本的安装包与校验文件）

- **GitHub Actions 自动构建发布**：
  - 遵循语义化版本（SemVer），版本号以 `Cargo.toml` 为唯一真相源，发版规范见 [AGENTS.md](AGENTS.md) 与 [CHANGELOG.md](CHANGELOG.md)。
  - 推送与 `Cargo.toml` 一致的附注标签（如 `git tag -a v0.1.0 -m "Orbit v0.1.0" && git push origin master v0.1.0`），将自动触发 [.github/workflows/release.yml](.github/workflows/release.yml) 在 `windows-latest` 上执行格式检查、单元测试、打包并发布 GitHub Release。

## 开发检查

```powershell
cargo fmt --all -- --check
cargo test --locked
```
