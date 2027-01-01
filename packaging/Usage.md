# Orbit · Windows x64

## 安装与升级

### 方式一：图形化安装包（推荐）

运行 `Orbit-Setup-<version>-x64.exe`，按向导完成安装。默认安装到当前用户目录（`%LOCALAPPDATA%\Programs\Orbit`），无需管理员权限。安装向导支持勾选创建桌面快捷方式与开机自启；覆盖升级会自动关闭运行中的旧版 Orbit，并保留现有偏好设置。

### 方式二：绿色便携版（ZIP）

将 `Orbit-<version>-win-x64.zip` 完整解压到本地目录，直接双击 `Orbit.exe` 即可运行，无需安装。

### 系统要求

需要 Windows 10 / 11 x64 与支持 Direct3D 11 的图形环境。桌面界面基于 GPUI 原生绘制，单文件免 WebView2 与外部运行时依赖。

## 使用说明

- **默认实时监控**：直接启动 `Orbit.exe`，自动只读监听本地 **Antigravity**（`%USERPROFILE%\.gemini\antigravity\`）与 **ChatGPT 桌面端**（`%USERPROFILE%\.codex\`）的任务状态，点击任务卡片一键跳转至对应原生会话。
- **示例模式**：通过命令行传入 `--demo` 查看内置示例数据：
  ```powershell
  .\Orbit.exe --demo
  ```
- **自定义任务文件**：可参考随附的 `example.json`，将 JSON 文件路径作为第一个参数传入：
  ```powershell
  .\Orbit.exe .\example.json
  ```
- **桌面置顶与偏好设置**：点击标题栏图钉按钮可将窗口置顶悬浮；在「设置」页可调整列表显示数量、任务使用时间显示、桌面置顶与深浅色主题。所有配置持久化在 `%LOCALAPPDATA%\Orbit\settings.json`。

## 卸载

通过 Windows「设置 → 应用 → 已安装的应用」或开始菜单中的「卸载 Orbit」即可完成卸载。卸载会自动关闭运行中的 Orbit 窗口并清理开机自启项，同时保留 `%LOCALAPPDATA%\Orbit` 中的个人偏好设置。
