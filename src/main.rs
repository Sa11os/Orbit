#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod assets;
mod monitor;
mod navigator;
mod settings;
mod sqlite;
mod task;
mod theme;
mod tray;
mod update;
mod widget;
mod window_win;

use assets::OrbitAssets;
use gpui::{
    App, AppContext, Application, Bounds, TitlebarOptions, WindowBackgroundAppearance,
    WindowBounds, WindowOptions, px, size,
};
use monitor::MonitorMode;
use settings::AppSettings;
use std::path::PathBuf;
use widget::Orbit;

fn parse_args() -> (MonitorMode, bool) {
    let mut mode = MonitorMode::Live;
    let mut silent = false;
    for arg in std::env::args_os().skip(1) {
        if arg == "--silent" {
            silent = true;
        } else if arg == "--demo" {
            mode = MonitorMode::Demo;
        } else if !arg.to_string_lossy().starts_with("--") {
            mode = MonitorMode::File(PathBuf::from(arg));
        }
    }
    (mode, silent)
}

fn main() {
    let (mode, silent) = parse_args();
    let initial_settings = AppSettings::load();

    Application::new()
        .with_assets(OrbitAssets)
        .run(move |cx: &mut App| {
            cx.on_window_closed(|cx| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();

            let bounds = Bounds::centered(None, size(px(460.), px(560.)), cx);
            let settings = initial_settings.clone();
            cx.open_window(
                WindowOptions {
                    titlebar: Some(TitlebarOptions {
                        title: Some("Orbit".into()),
                        appears_transparent: true,
                        traffic_light_position: None,
                    }),
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_min_size: Some(size(px(360.), px(340.))),
                    window_background: WindowBackgroundAppearance::Transparent,
                    show: !silent,
                    focus: !silent,
                    ..Default::default()
                },
                move |window, cx| {
                    cx.new(|cx| Orbit::new(mode.clone(), settings.clone(), silent, window, cx))
                },
            )
            .expect("创建 Orbit 窗口失败");
            if !silent {
                cx.activate(true);
            }
        });
}
