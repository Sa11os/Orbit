#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod monitor;
mod navigator;
mod sqlite;
mod task;
mod widget;

use gpui::{
    App, AppContext, Application, Bounds, TitlebarOptions, WindowBounds, WindowOptions, px, size,
};
use monitor::MonitorMode;
use std::path::PathBuf;
use widget::Orbit;

fn parse_mode() -> MonitorMode {
    match std::env::args_os().nth(1) {
        None => MonitorMode::Live,
        Some(arg) if arg == "--demo" => MonitorMode::Demo,
        Some(arg) => MonitorMode::File(PathBuf::from(arg)),
    }
}

fn main() {
    let mode = parse_mode();
    Application::new().run(move |cx: &mut App| {
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let bounds = Bounds::centered(None, size(px(410.), px(440.)), cx);
        cx.open_window(
            WindowOptions {
                titlebar: Some(TitlebarOptions {
                    title: Some("Orbit".into()),
                    ..Default::default()
                }),
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(340.), px(280.))),
                ..Default::default()
            },
            move |_, cx| cx.new(|cx| Orbit::new(mode.clone(), cx)),
        )
        .expect("创建 Orbit 窗口失败");
        cx.activate(true);
    });
}
