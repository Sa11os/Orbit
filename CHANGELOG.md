# Changelog

本项目遵循语义化版本规范（SemVer），版本号以 `Cargo.toml` 为唯一真相源。

## [0.1.0] - 2027-01-01

### 新增
- **Antigravity 与 ChatGPT 桌面端实时任务监控**：只读监听本地会话数据库、注释文件与 rollout 日志，结合 `ReadDirectoryChangesW` 实时同步「进行中」与「待确认」任务，并支持一键跳转至原生应用会话。
- **Argus 风格自定义无边框窗口与桌面置顶**：采用 Windows 11 Fluent 深浅色设计系统，内置标题栏「钉在桌面」图钉按钮、任务使用时间统计、列表数量上限配置与 `%LOCALAPPDATA%\Orbit\settings.json` 持久化设置页。
- **Windows x64 安装包、便携 ZIP 与 GitHub Actions 自动发布**：集成 Inno Setup 6（`Orbit-Setup-<version>-x64.exe`，支持中英文双语向导、可选桌面快捷方式与开机自启）、绿色便携版 `Orbit-<version>-win-x64.zip`、`SHA256SUMS.txt` 校验清单，以及推送 `v*` 标签自动构建发布 GitHub Release 的 CI 流水线。
