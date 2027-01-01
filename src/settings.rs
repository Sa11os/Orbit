//! Persistent Orbit user preferences stored under `%LOCALAPPDATA%\Orbit\settings.json`.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const MIN_VISIBLE_TASKS: usize = 1;
pub const MAX_VISIBLE_TASKS: usize = 50;
pub const DEFAULT_VISIBLE_TASKS: usize = 10;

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
    /// Maximum number of tasks shown in the main list (`None` = unlimited).
    pub max_visible_tasks: Option<usize>,
    /// Whether to display elapsed/usage time for each task.
    pub show_task_duration: bool,
    /// Color theme preference.
    pub theme: ThemePreference,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            always_on_top: false,
            max_visible_tasks: Some(DEFAULT_VISIBLE_TASKS),
            show_task_duration: true,
            theme: ThemePreference::Dark,
        }
    }
}

impl AppSettings {
    pub fn sanitized(mut self) -> Self {
        self.max_visible_tasks = self
            .max_visible_tasks
            .map(|n| n.clamp(MIN_VISIBLE_TASKS, MAX_VISIBLE_TASKS));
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

fn settings_path() -> Option<PathBuf> {
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        return Some(PathBuf::from(local).join("Orbit").join("settings.json"));
    }
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(|home| PathBuf::from(home).join(".orbit").join("settings.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_list_count_bounds() {
        let low = AppSettings {
            max_visible_tasks: Some(0),
            ..Default::default()
        }
        .sanitized();
        assert_eq!(low.max_visible_tasks, Some(MIN_VISIBLE_TASKS));

        let high = AppSettings {
            max_visible_tasks: Some(999),
            ..Default::default()
        }
        .sanitized();
        assert_eq!(high.max_visible_tasks, Some(MAX_VISIBLE_TASKS));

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
            max_visible_tasks: Some(5),
            show_task_duration: false,
            theme: ThemePreference::Light,
        };
        expected.save_to(&path).unwrap();
        let loaded = AppSettings::load_from(&path);
        assert_eq!(loaded, expected);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
