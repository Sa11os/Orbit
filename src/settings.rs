//! Persistent Orbit user preferences stored under `%LOCALAPPDATA%\Orbit\settings.json`.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const MIN_VISIBLE_TASKS: usize = 1;
pub const MAX_VISIBLE_TASKS: usize = 50;
pub const DEFAULT_VISIBLE_TASKS: usize = 10;
pub const MIN_LOCK_OPACITY: u8 = 40;
pub const MAX_LOCK_OPACITY: u8 = 100;
pub const DEFAULT_LOCK_OPACITY: u8 = 85;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemePreference {
    System,
    Light,
    #[default]
    Dark,
}

impl ThemePreference {
    pub fn label(self) -> &'static str {
        match self {
            Self::System => "跟随系统",
            Self::Light => "浅色",
            Self::Dark => "深色",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    /// Keep Orbit pinned above other desktop windows.
    pub always_on_top: bool,
    /// Desktop lyrics-style lock: fix position/size, survive Win+D / Aero Peek, optional click-through.
    pub screen_locked: bool,
    /// Pass mouse clicks through to underlying apps when screen-locked (except the Unlock hotspot).
    pub lock_click_through: bool,
    /// Background opacity percentage (40..=100) while screen-locked.
    pub lock_opacity_percent: u8,
    /// Last saved screen position `(x, y)` in physical pixels when locked so Orbit reopens in place.
    pub locked_position: Option<(i32, i32)>,
    /// Maximum number of tasks shown in the main list (`None` = unlimited).
    pub max_visible_tasks: Option<usize>,
    /// Whether to display elapsed/usage time for each task.
    pub show_task_duration: bool,
    /// Whether to automatically check GitHub Releases for updates on startup and daily.
    pub auto_check_updates: bool,
    /// Hide Orbit to the system tray instead of exiting when closing the window.
    pub close_to_tray: bool,
    /// Hide Orbit's button from the Windows taskbar so it lives solely in the system tray.
    pub hide_from_taskbar: bool,
    /// Color theme preference.
    pub theme: ThemePreference,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            always_on_top: false,
            screen_locked: false,
            lock_click_through: true,
            lock_opacity_percent: DEFAULT_LOCK_OPACITY,
            locked_position: None,
            max_visible_tasks: Some(DEFAULT_VISIBLE_TASKS),
            show_task_duration: true,
            auto_check_updates: true,
            close_to_tray: true,
            hide_from_taskbar: true,
            theme: ThemePreference::Dark,
        }
    }
}

impl AppSettings {
    pub fn sanitized(mut self) -> Self {
        self.max_visible_tasks = self
            .max_visible_tasks
            .map(|n| n.clamp(MIN_VISIBLE_TASKS, MAX_VISIBLE_TASKS));
        self.lock_opacity_percent = self
            .lock_opacity_percent
            .clamp(MIN_LOCK_OPACITY, MAX_LOCK_OPACITY);
        self
    }

    pub fn load() -> Self {
        let Some(path) = settings_path() else {
            return Self::default();
        };
        Self::load_from(&path)
    }

    pub fn save(&self) -> Result<(), String> {
        let Some(path) = settings_path() else {
            return Err("无法定位配置目录".to_owned());
        };
        self.save_to(&path)
    }

    pub fn load_from(path: &Path) -> Self {
        let Ok(text) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str::<Self>(&text)
            .map(Self::sanitized)
            .unwrap_or_default()
    }

    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("无法创建配置目录: {e}"))?;
        }
        let body = serde_json::to_string_pretty(&self.clone().sanitized())
            .map_err(|e| format!("配置序列化失败: {e}"))?;
        std::fs::write(path, body).map_err(|e| format!("保存配置失败: {e}"))
    }
}

pub fn app_data_dir() -> Option<PathBuf> {
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        return Some(PathBuf::from(local).join("Orbit"));
    }
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(|home| PathBuf::from(home).join(".orbit"))
}

fn settings_path() -> Option<PathBuf> {
    app_data_dir().map(|dir| dir.join("settings.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_list_count_bounds() {
        let low = AppSettings {
            max_visible_tasks: Some(0),
            lock_opacity_percent: 10,
            ..Default::default()
        }
        .sanitized();
        assert_eq!(low.max_visible_tasks, Some(MIN_VISIBLE_TASKS));
        assert_eq!(low.lock_opacity_percent, MIN_LOCK_OPACITY);

        let high = AppSettings {
            max_visible_tasks: Some(999),
            lock_opacity_percent: 250,
            ..Default::default()
        }
        .sanitized();
        assert_eq!(high.max_visible_tasks, Some(MAX_VISIBLE_TASKS));
        assert_eq!(high.lock_opacity_percent, MAX_LOCK_OPACITY);

        let unlimited = AppSettings {
            max_visible_tasks: None,
            ..Default::default()
        }
        .sanitized();
        assert_eq!(unlimited.max_visible_tasks, None);
    }

    #[test]
    fn persists_and_reloads_settings() {
        let dir = std::env::temp_dir().join(format!("orbit_settings_test_{}", std::process::id()));
        let path = dir.join("settings.json");
        let expected = AppSettings {
            always_on_top: true,
            screen_locked: true,
            lock_click_through: false,
            lock_opacity_percent: 75,
            locked_position: Some((1420, 48)),
            max_visible_tasks: Some(5),
            show_task_duration: false,
            auto_check_updates: false,
            close_to_tray: false,
            hide_from_taskbar: false,
            theme: ThemePreference::Light,
        };
        expected.save_to(&path).unwrap();
        let loaded = AppSettings::load_from(&path);
        assert_eq!(loaded, expected);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
