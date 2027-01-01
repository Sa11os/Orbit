use crate::monitor::{self, MonitorHandle, MonitorMode, MonitorSnapshot};
use crate::navigator;
use crate::settings::{
    AppSettings, MAX_LOCK_OPACITY, MAX_VISIBLE_TASKS, MIN_LOCK_OPACITY, MIN_VISIBLE_TASKS,
    ThemePreference,
};
use crate::task::{self, Source, Status, Task};
use crate::theme::Palette;
use crate::window_win;
use gpui::{
    AnyElement, Context, FontWeight, Hsla, MouseButton, Window, WindowControlArea, div, prelude::*,
    px, rgb, svg,
};
use std::time::{Duration, Instant};

const CAPTION_BTN_WIDTH: f32 = 44.0;
const CAPTION_BTN_HEIGHT: f32 = 32.0;
const UNLOCK_ZONE_WIDTH: f32 = 104.0;
const UNLOCK_ZONE_HEIGHT: f32 = 36.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Tasks,
    Settings,
}

struct Notice {
    text: String,
    is_error: bool,
    created_at: Instant,
}

pub struct Orbit {
    snapshot: MonitorSnapshot,
    monitor: MonitorHandle,
    settings: AppSettings,
    page: Page,
    filter: Option<Status>,
    notice: Option<Notice>,
    now_epoch: i64,
    chrome_synced: bool,
    unlock_hovered: bool,
}

impl Orbit {
    pub fn new(mode: MonitorMode, settings: AppSettings, cx: &mut Context<Self>) -> Self {
        let (snapshot, monitor) = monitor::start(mode);
        let now_epoch = snapshot.updated_at_epoch;

        cx.spawn(async move |this, cx| {
            let mut last_clock_tick = Instant::now();
            loop {
                let poll_ms = this
                    .read_with(cx, |board, _| {
                        if board.settings.screen_locked {
                            50
                        } else {
                            150
                        }
                    })
                    .unwrap_or(150);
                cx.background_executor()
                    .timer(Duration::from_millis(poll_ms))
                    .await;

                let keep_running = this
                    .update(cx, |board, cx| {
                        let mut changed = false;

                        let lock_poll =
                            window_win::poll_lock_controls(UNLOCK_ZONE_WIDTH, UNLOCK_ZONE_HEIGHT);
                        if lock_poll.hotkey_toggled {
                            board.toggle_screen_lock();
                            changed = true;
                        }
                        if lock_poll.cursor_in_unlock_zone != board.unlock_hovered {
                            board.unlock_hovered = lock_poll.cursor_in_unlock_zone;
                            changed = true;
                        }

                        while let Ok(next) = board.monitor.rx.try_recv() {
                            board.now_epoch = next.updated_at_epoch;
                            board.snapshot = next;
                            changed = true;
                        }

                        if let Some(notice) = &board.notice
                            && notice.created_at.elapsed() >= Duration::from_secs(4)
                        {
                            board.notice = None;
                            changed = true;
                        }

                        let has_running = board
                            .snapshot
                            .tasks
                            .as_ref()
                            .is_ok_and(|t| t.iter().any(|item| item.status == Status::Running));
                        let tick_interval = if has_running && board.settings.show_task_duration {
                            Duration::from_secs(1)
                        } else {
                            Duration::from_secs(15)
                        };

                        if last_clock_tick.elapsed() >= tick_interval {
                            last_clock_tick = Instant::now();
                            let now = monitor::now_epoch_secs();
                            if now != board.now_epoch {
                                board.now_epoch = now;
                                changed = true;
                            }
                        }

                        if changed {
                            cx.notify();
                        }
                    })
                    .is_ok();

                if !keep_running {
                    break;
                }
            }
        })
        .detach();

        Self {
            snapshot,
            monitor,
            settings,
            page: Page::Tasks,
            filter: None,
            notice: None,
            now_epoch,
            chrome_synced: false,
            unlock_hovered: false,
        }
    }

    fn is_dark_theme(&self) -> bool {
        match self.settings.theme {
            ThemePreference::Dark => true,
            ThemePreference::Light => false,
            ThemePreference::System => window_win::system_uses_dark_theme(),
        }
    }

    fn palette(&self) -> Palette {
        Palette::for_mode(self.is_dark_theme())
    }

    fn sync_native_chrome(&mut self) {
        window_win::ensure_hooks_installed();
        let dark = self.is_dark_theme();
        window_win::apply_window_chrome(dark);
        if self.settings.screen_locked {
            if let Some(pos) = self.settings.locked_position {
                window_win::restore_window_position(pos);
            }
            window_win::apply_lock_mode(
                true,
                self.settings.always_on_top,
                self.settings.lock_click_through,
            );
        } else {
            window_win::apply_lock_mode(
                false,
                self.settings.always_on_top,
                self.settings.lock_click_through,
            );
        }
        self.chrome_synced = true;
    }

    fn persist_settings(&mut self) {
        if let Err(err) = self.settings.save() {
            self.set_notice(Err(err));
        }
    }

    fn toggle_pin(&mut self) {
        let next = !self.settings.always_on_top;
        self.settings.always_on_top = next;
        window_win::set_always_on_top(next);
        self.persist_settings();
        let msg = if next {
            "已钉在桌面最前"
        } else {
            "已取消桌面置顶"
        };
        self.set_notice(Ok(msg.to_owned()));
    }

    fn toggle_screen_lock(&mut self) {
        let next = !self.settings.screen_locked;
        self.settings.screen_locked = next;
        self.unlock_hovered = false;
        if next {
            self.page = Page::Tasks;
            if let Some(pos) = window_win::get_window_position() {
                self.settings.locked_position = Some(pos);
            }
        }
        window_win::apply_lock_mode(
            next,
            self.settings.always_on_top,
            self.settings.lock_click_through,
        );
        self.persist_settings();
        let msg = if next {
            "已锁定到屏幕 · 悬停右上角或按 Ctrl+Alt+L 解锁"
        } else {
            "已解除屏幕锁定"
        };
        self.set_notice(Ok(msg.to_owned()));
    }

    fn toggle_lock_click_through(&mut self) {
        self.settings.lock_click_through = !self.settings.lock_click_through;
        if self.settings.screen_locked {
            window_win::apply_lock_mode(
                true,
                self.settings.always_on_top,
                self.settings.lock_click_through,
            );
        }
        self.persist_settings();
    }

    fn set_lock_opacity(&mut self, percent: u8) {
        self.settings.lock_opacity_percent = percent.clamp(MIN_LOCK_OPACITY, MAX_LOCK_OPACITY);
        self.persist_settings();
    }

    fn set_max_visible_tasks(&mut self, value: Option<usize>) {
        self.settings.max_visible_tasks =
            value.map(|n| n.clamp(MIN_VISIBLE_TASKS, MAX_VISIBLE_TASKS));
        self.persist_settings();
    }

    fn step_max_visible_tasks(&mut self, delta: isize) {
        let current = self.settings.max_visible_tasks.unwrap_or(20) as isize;
        let next = (current + delta).clamp(MIN_VISIBLE_TASKS as isize, MAX_VISIBLE_TASKS as isize)
            as usize;
        self.set_max_visible_tasks(Some(next));
    }

    fn toggle_show_duration(&mut self) {
        self.settings.show_task_duration = !self.settings.show_task_duration;
        self.persist_settings();
    }

    fn set_theme(&mut self, pref: ThemePreference) {
        self.settings.theme = pref;
        window_win::apply_window_chrome(self.is_dark_theme());
        self.persist_settings();
    }

    fn reset_settings(&mut self) {
        self.settings = AppSettings::default();
        self.sync_native_chrome();
        self.persist_settings();
        self.set_notice(Ok("已恢复默认设置".to_owned()));
    }

    fn set_notice(&mut self, result: Result<String, String>) {
        self.notice = Some(match result {
            Ok(text) => Notice {
                text,
                is_error: false,
                created_at: Instant::now(),
            },
            Err(text) => Notice {
                text,
                is_error: true,
                created_at: Instant::now(),
            },
        });
    }

    fn connection_summary(&self) -> String {
        match &self.snapshot.mode {
            MonitorMode::Live => match (
                self.snapshot.antigravity_connected,
                self.snapshot.chatgpt_connected,
            ) {
                (true, true) => "Antigravity · ChatGPT 已接入".to_owned(),
                (true, false) => "Antigravity 已接入".to_owned(),
                (false, true) => "ChatGPT 已接入".to_owned(),
                (false, false) => "等待检测本地 Antigravity / ChatGPT".to_owned(),
            },
            MonitorMode::File(path) => {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "本地文件".to_owned());
                format!("自动监听 {name}")
            }
            MonitorMode::Demo => "离线示例模式".to_owned(),
        }
    }

    fn render_titlebar(&self, p: Palette, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let (mode_label, mode_dot) = match &self.snapshot.mode {
            MonitorMode::Live => ("实时监控", p.ok),
            MonitorMode::File(_) => ("本地文件", p.source_antigravity),
            MonitorMode::Demo => ("示例数据", p.accent),
        };

        let locked = self.settings.screen_locked;
        if locked {
            let hovered = self.unlock_hovered;
            let unlock_btn = div()
                .id("caption-unlock")
                .flex_shrink_0()
                .w(px(UNLOCK_ZONE_WIDTH))
                .h(px(UNLOCK_ZONE_HEIGHT))
                .px(px(10.0))
                .flex()
                .items_center()
                .justify_end()
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|board, _, _, cx| {
                    board.toggle_screen_lock();
                    cx.notify();
                }))
                .child(
                    div()
                        .h(px(24.0))
                        .px(px(9.0))
                        .rounded(px(5.0))
                        .bg(if hovered { p.accent } else { p.accent_tint })
                        .border_1()
                        .border_color(if hovered {
                            p.accent
                        } else {
                            p.accent.opacity(0.45)
                        })
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if hovered { p.on_accent } else { p.accent })
                        .child(icon(
                            if hovered {
                                "icons/lock-open.svg"
                            } else {
                                "icons/lock.svg"
                            },
                            12.0,
                            if hovered { p.on_accent } else { p.accent },
                        ))
                        .child(if hovered { "点击解锁" } else { "已锁定" }),
                );

            return div()
                .id("title-bar")
                .h(px(36.0))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .pl(px(14.0))
                        .pr(px(8.0))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(icon("icons/orbit.svg", 16.0, p.accent))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.ink)
                                .child("Orbit"),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(5.0))
                                .px(px(7.0))
                                .py(px(2.0))
                                .rounded(px(4.0))
                                .bg(p.layer_strong)
                                .border_1()
                                .border_color(p.stroke)
                                .text_size(px(11.0))
                                .text_color(p.ink_2)
                                .child(div().size(px(6.0)).rounded_full().bg(mode_dot))
                                .child(mode_label),
                        ),
                )
                .child(unlock_btn)
                .into_any_element();
        }

        let pinned = self.settings.always_on_top;
        let max_icon = if window.is_maximized() {
            "icons/win-restore.svg"
        } else {
            "icons/win-max.svg"
        };

        let lock_btn = div()
            .id("caption-lock")
            .relative()
            .flex_shrink_0()
            .w(px(42.0))
            .h(px(CAPTION_BTN_HEIGHT))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(move |s| s.bg(p.hover_strong))
            .active(move |s| s.bg(p.press))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|board, _, _, cx| {
                board.toggle_screen_lock();
                cx.notify();
            }))
            .child(icon("icons/lock-open.svg", 14.0, p.ink_2));

        let pin_btn = div()
            .id("caption-pin")
            .relative()
            .flex_shrink_0()
            .w(px(42.0))
            .h(px(CAPTION_BTN_HEIGHT))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .when(pinned, |el| el.bg(p.accent_tint))
            .hover(move |s| {
                s.bg(if pinned {
                    p.accent.opacity(0.22)
                } else {
                    p.hover_strong
                })
            })
            .active(move |s| s.bg(p.press))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|board, _, _, cx| {
                board.toggle_pin();
                cx.notify();
            }))
            .child(icon(
                if pinned {
                    "icons/pin-filled.svg"
                } else {
                    "icons/pin.svg"
                },
                14.0,
                if pinned { p.accent } else { p.ink_2 },
            ))
            .when(pinned, |el| {
                el.child(
                    div()
                        .absolute()
                        .bottom_0()
                        .left(px(13.0))
                        .right(px(13.0))
                        .h(px(2.0))
                        .rounded_full()
                        .bg(p.accent),
                )
            });

        let win_btn =
            |id: &'static str, area: WindowControlArea, glyph: &'static str, is_close: bool| {
                let hover_bg = if is_close {
                    p.close_hover
                } else {
                    p.hover_strong
                };
                let active_bg = if is_close { p.close_active } else { p.press };
                let hover_fg: Hsla = if is_close {
                    rgb(0xffffff).into()
                } else {
                    p.ink
                };
                div()
                    .id(id)
                    .group(id)
                    .flex_shrink_0()
                    .w(px(CAPTION_BTN_WIDTH))
                    .h(px(CAPTION_BTN_HEIGHT))
                    .flex()
                    .items_center()
                    .justify_center()
                    .window_control_area(area)
                    .hover(move |s| s.bg(hover_bg))
                    .active(move |s| s.bg(active_bg))
                    .child(
                        svg()
                            .path(glyph)
                            .size(px(12.0))
                            .text_color(p.ink_2)
                            .group_hover(id, move |s| s.text_color(hover_fg)),
                    )
            };

        div()
            .id("title-bar")
            .h(px(36.0))
            .flex_shrink_0()
            .flex()
            .items_start()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .pl(px(14.0))
                    .pr(px(8.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .window_control_area(WindowControlArea::Drag)
                    .child(icon("icons/orbit.svg", 16.0, p.accent))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.ink)
                            .child("Orbit"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .px(px(7.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .bg(p.layer_strong)
                            .border_1()
                            .border_color(p.stroke)
                            .text_size(px(11.0))
                            .text_color(p.ink_2)
                            .child(div().size(px(6.0)).rounded_full().bg(mode_dot))
                            .child(mode_label),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .h(px(CAPTION_BTN_HEIGHT))
                    .child(lock_btn)
                    .child(pin_btn)
                    .child(win_btn(
                        "win-min",
                        WindowControlArea::Min,
                        "icons/win-min.svg",
                        false,
                    ))
                    .child(win_btn("win-max", WindowControlArea::Max, max_icon, false))
                    .child(win_btn(
                        "win-close",
                        WindowControlArea::Close,
                        "icons/win-close.svg",
                        true,
                    )),
            )
            .into_any_element()
    }

    fn render_page_bar(&self, p: Palette, tasks: &[Task], cx: &mut Context<Self>) -> AnyElement {
        let on_settings = self.page == Page::Settings;

        let left: AnyElement = if on_settings {
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .id("nav-back")
                        .cursor_pointer()
                        .h(px(28.0))
                        .px(px(8.0))
                        .rounded(px(5.0))
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .text_size(px(12.0))
                        .text_color(p.ink_2)
                        .hover(move |s| s.bg(p.hover_strong).text_color(p.ink))
                        .active(move |s| s.bg(p.press))
                        .on_click(cx.listener(|board, _, _, cx| {
                            board.page = Page::Tasks;
                            cx.notify();
                        }))
                        .child(icon("icons/arrow-left.svg", 13.0, p.ink_2))
                        .child("返回"),
                )
                .child(div().w(px(1.0)).h(px(14.0)).bg(p.stroke_strong))
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.ink)
                        .child("设置"),
                )
                .into_any_element()
        } else {
            let mut tabs = div().h_full().flex().items_center().gap(px(2.0));
            for (label, status) in [
                ("全部", None),
                ("进行中", Some(Status::Running)),
                ("待确认", Some(Status::Waiting)),
            ] {
                let active = self.filter == status;
                let count = tasks
                    .iter()
                    .filter(|t| status.is_none_or(|s| s == t.status))
                    .count();
                tabs = tabs.child(
                    div()
                        .id(label)
                        .relative()
                        .h_full()
                        .px(px(10.0))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .text_size(px(13.0))
                        .font_weight(if active {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if active { p.ink } else { p.ink_2 })
                        .hover(move |s| s.text_color(p.ink))
                        .on_click(cx.listener(move |board, _, _, cx| {
                            board.filter = status;
                            cx.notify();
                        }))
                        .child(label)
                        .child(
                            div()
                                .px(px(5.0))
                                .py(px(1.0))
                                .rounded(px(4.0))
                                .bg(if active { p.accent_tint } else { p.control })
                                .text_size(px(11.0))
                                .text_color(if active { p.accent } else { p.ink_2 })
                                .child(count.to_string()),
                        )
                        .when(active, |el| {
                            el.child(
                                div()
                                    .absolute()
                                    .bottom_0()
                                    .left(px(12.0))
                                    .right(px(12.0))
                                    .h(px(3.0))
                                    .rounded_full()
                                    .bg(p.accent),
                            )
                        }),
                );
            }
            tabs.into_any_element()
        };

        let mut right = div().flex().items_center().gap(px(6.0));
        if self.settings.screen_locked {
            // Keep locked overlay clean & distraction-free; no toolbar chrome buttons.
        } else if on_settings {
            right = right.child(
                div()
                    .id("settings-reset")
                    .cursor_pointer()
                    .h(px(28.0))
                    .px(px(9.0))
                    .rounded(px(5.0))
                    .bg(p.control)
                    .border_1()
                    .border_color(p.stroke)
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .text_size(px(12.0))
                    .text_color(p.ink_2)
                    .hover(move |s| s.bg(p.control_hover).text_color(p.ink))
                    .active(move |s| s.bg(p.press))
                    .on_click(cx.listener(|board, _, _, cx| {
                        board.reset_settings();
                        cx.notify();
                    }))
                    .child(icon("icons/rotate-ccw.svg", 13.0, p.ink_2))
                    .child("恢复默认"),
            );
        } else if self.snapshot.mode != MonitorMode::Demo {
            right = right.child(
                div()
                    .id("toolbar-refresh")
                    .cursor_pointer()
                    .h(px(28.0))
                    .px(px(9.0))
                    .rounded(px(5.0))
                    .bg(p.control)
                    .border_1()
                    .border_color(p.stroke)
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .text_size(px(12.0))
                    .text_color(p.ink_2)
                    .hover(move |s| s.bg(p.control_hover).text_color(p.ink))
                    .active(move |s| s.bg(p.press))
                    .on_click(cx.listener(|board, _, _, cx| {
                        board.monitor.request_refresh();
                        board.set_notice(Ok("正在刷新任务状态…".to_owned()));
                        cx.notify();
                    }))
                    .child(icon("icons/refresh.svg", 13.0, p.ink_2))
                    .child("刷新"),
            );
        }

        if !self.settings.screen_locked {
            right = right.child(
                div()
                    .id("toolbar-settings")
                    .cursor_pointer()
                    .h(px(28.0))
                    .px(px(9.0))
                    .rounded(px(5.0))
                    .bg(if on_settings {
                        p.accent_tint
                    } else {
                        p.control
                    })
                    .border_1()
                    .border_color(if on_settings {
                        p.accent.opacity(0.4)
                    } else {
                        p.stroke
                    })
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .text_size(px(12.0))
                    .font_weight(if on_settings {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if on_settings { p.accent } else { p.ink_2 })
                    .hover(move |s| {
                        s.bg(if on_settings {
                            p.accent.opacity(0.22)
                        } else {
                            p.control_hover
                        })
                        .text_color(if on_settings {
                            p.accent
                        } else {
                            p.ink
                        })
                    })
                    .active(move |s| s.bg(p.press))
                    .on_click(cx.listener(|board, _, _, cx| {
                        board.page = match board.page {
                            Page::Tasks => Page::Settings,
                            Page::Settings => Page::Tasks,
                        };
                        cx.notify();
                    }))
                    .child(icon(
                        "icons/settings.svg",
                        13.0,
                        if on_settings { p.accent } else { p.ink_2 },
                    ))
                    .child("设置"),
            );
        }

        div()
            .h(px(38.0))
            .flex_shrink_0()
            .px(px(14.0))
            .border_b_1()
            .border_color(p.stroke)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(left)
            .child(right)
            .into_any_element()
    }

    fn render_tasks_page(&self, p: Palette, tasks: &[Task], cx: &mut Context<Self>) -> AnyElement {
        let running_count = tasks.iter().filter(|t| t.status == Status::Running).count();
        let waiting_count = tasks.iter().filter(|t| t.status == Status::Waiting).count();
        let total_usage_secs: u64 = tasks
            .iter()
            .filter_map(|t| t.usage_duration_secs(self.now_epoch))
            .sum();
        let has_any_duration = tasks
            .iter()
            .any(|t| t.usage_duration_secs(self.now_epoch).is_some());

        let vitals = div()
            .flex_shrink_0()
            .px(px(14.0))
            .pt(px(12.0))
            .pb(px(10.0))
            .flex()
            .gap(px(8.0))
            .child(self.vital_card(
                "vital-running",
                p,
                p.ok,
                "进行中",
                running_count.to_string(),
                self.filter == Some(Status::Running),
                Some(Some(Status::Running)),
                cx,
            ))
            .child(self.vital_card(
                "vital-waiting",
                p,
                p.warning,
                "待确认",
                waiting_count.to_string(),
                self.filter == Some(Status::Waiting),
                Some(Some(Status::Waiting)),
                cx,
            ))
            .child(self.vital_card(
                "vital-duration",
                p,
                p.accent,
                "累计用时",
                if has_any_duration {
                    task::format_duration(total_usage_secs)
                } else {
                    "—".to_owned()
                },
                false,
                None,
                cx,
            ));

        let filtered: Vec<(usize, &Task)> = tasks
            .iter()
            .enumerate()
            .filter(|(_, t)| self.filter.is_none_or(|s| s == t.status))
            .collect();
        let filtered_total = filtered.len();
        let limit = self.settings.max_visible_tasks.unwrap_or(usize::MAX);
        let visible: Vec<(usize, &Task)> = filtered.into_iter().take(limit).collect();
        let shown_count = visible.len();

        let list_header = div()
            .h(px(32.0))
            .flex_shrink_0()
            .px(px(12.0))
            .border_b_1()
            .border_color(p.stroke)
            .flex()
            .items_center()
            .justify_between()
            .text_size(px(11.0))
            .text_color(p.ink_2)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(div().font_weight(FontWeight::MEDIUM).child("任务列表"))
                    .child(
                        div()
                            .text_color(p.ink_3)
                            .child(if shown_count < filtered_total {
                                format!("显示 {shown_count} / {filtered_total} 项")
                            } else {
                                format!("{filtered_total} 项")
                            }),
                    ),
            )
            .child(
                div()
                    .text_color(p.ink_3)
                    .child(if self.settings.show_task_duration {
                        "使用时间 · 状态"
                    } else {
                        "状态"
                    }),
            );

        let mut list = div()
            .id("tasks-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p(px(6.0))
            .flex()
            .flex_col()
            .gap(px(3.0));

        if visible.is_empty() {
            let empty_text = if let Err(err) = &self.snapshot.tasks {
                err.clone()
            } else if self.snapshot.mode == MonitorMode::Live && self.filter.is_none() {
                "当前没有进行中或待确认的任务".to_owned()
            } else {
                "当前筛选条件下暂无任务".to_owned()
            };
            list = list.child(
                div()
                    .py(px(36.0))
                    .px(px(16.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(8.0))
                    .child(icon("icons/inbox.svg", 28.0, p.ink_3))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .text_color(p.ink_2)
                            .child(empty_text),
                    )
                    .when(
                        self.snapshot.mode == MonitorMode::Live && self.snapshot.tasks.is_ok(),
                        |el| {
                            el.child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(p.ink_3)
                                    .child("有新任务运行或等待确认时会自动同步显示"),
                            )
                        },
                    ),
            );
        } else {
            for (i, item) in visible {
                list = list.child(self.render_task_row(i, item, p, cx));
            }
            if shown_count < filtered_total {
                let hidden = filtered_total - shown_count;
                list = list.child(
                    div()
                        .id("tasks-truncated-hint")
                        .cursor_pointer()
                        .mt(px(4.0))
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(px(5.0))
                        .bg(p.control)
                        .border_1()
                        .border_color(p.stroke)
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_size(px(11.0))
                        .text_color(p.ink_2)
                        .hover(move |s| s.bg(p.control_hover).text_color(p.ink))
                        .on_click(cx.listener(|board, _, _, cx| {
                            board.page = Page::Settings;
                            cx.notify();
                        }))
                        .child(format!(
                            "已隐藏其余 {hidden} 项（列表显示上限：{shown_count}）"
                        ))
                        .child(div().text_color(p.accent).child("调整上限 ›")),
                );
            }
        }

        let workspace_card = div()
            .flex_1()
            .min_h_0()
            .mx(px(14.0))
            .mb(px(10.0))
            .rounded(px(6.0))
            .bg(p.layer)
            .border_1()
            .border_color(p.stroke)
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(list_header)
            .child(list);

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(vitals)
            .child(workspace_card)
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn vital_card(
        &self,
        id: &'static str,
        p: Palette,
        dot: Hsla,
        title: &'static str,
        value: String,
        selected: bool,
        filter_target: Option<Option<Status>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut card = div()
            .id(id)
            .flex_1()
            .min_w_0()
            .px(px(11.0))
            .py(px(8.0))
            .rounded(px(6.0))
            .bg(if selected { p.accent_tint } else { p.layer })
            .border_1()
            .border_color(if selected {
                p.accent.opacity(0.45)
            } else {
                p.stroke
            })
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .text_size(px(11.0))
                    .text_color(p.ink_2)
                    .child(div().size(px(6.0)).rounded_full().bg(dot))
                    .child(title),
            )
            .child(
                div()
                    .text_size(px(17.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.ink)
                    .truncate()
                    .child(value),
            );

        if let Some(target_status) = filter_target {
            card = card
                .cursor_pointer()
                .hover(move |s| {
                    s.bg(if selected {
                        p.accent.opacity(0.2)
                    } else {
                        p.hover_strong
                    })
                })
                .on_click(cx.listener(move |board, _, _, cx| {
                    board.filter = if board.filter == target_status {
                        None
                    } else {
                        target_status
                    };
                    cx.notify();
                }));
        }

        card.into_any_element()
    }

    fn render_task_row(
        &self,
        index: usize,
        item: &Task,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let source_color = match item.source {
            Source::ChatGPT => p.source_chatgpt,
            Source::Antigravity => p.source_antigravity,
        };
        let (status_bg, status_fg) = match item.status {
            Status::Running => (p.ok_tint, p.ok),
            Status::Waiting => (p.warning_tint, p.warning),
        };

        let mut meta_parts = vec![item.source.label().to_owned()];
        if let Some(detail) = &item.detail {
            meta_parts.push(detail.clone());
        }
        if let Some(ts) = item.updated_at {
            meta_parts.push(task::format_relative_time(ts, self.now_epoch));
        }
        let subtitle = meta_parts.join(" · ");

        let duration_chip = self
            .settings
            .show_task_duration
            .then(|| item.usage_duration_secs(self.now_epoch))
            .flatten()
            .map(|secs| {
                let is_running = item.status == Status::Running;
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .px(px(7.0))
                    .py(px(3.0))
                    .rounded(px(4.0))
                    .bg(p.control)
                    .border_1()
                    .border_color(if is_running {
                        p.accent.opacity(0.28)
                    } else {
                        p.stroke
                    })
                    .child(icon(
                        "icons/clock.svg",
                        11.0,
                        if is_running { p.accent } else { p.ink_3 },
                    ))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(if is_running { p.ink } else { p.ink_2 })
                            .child(task::format_duration(secs)),
                    )
            });

        let status_pill = div()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(4.0))
            .px(px(7.0))
            .py(px(3.0))
            .rounded(px(4.0))
            .bg(status_bg)
            .text_size(px(11.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(status_fg)
            .child(div().size(px(5.0)).rounded_full().bg(status_fg))
            .child(item.status.label());

        let mut row = div()
            .id(index)
            .flex_none()
            .flex()
            .items_center()
            .px(px(10.0))
            .py(px(9.0))
            .gap(px(10.0))
            .rounded(px(5.0))
            .border_1()
            .border_color(Hsla::transparent_black())
            .child(
                div()
                    .w(px(3.0))
                    .h(px(30.0))
                    .flex_shrink_0()
                    .rounded_full()
                    .bg(source_color),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.ink)
                            .truncate()
                            .child(item.title.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(p.ink_2)
                            .truncate()
                            .child(subtitle),
                    ),
            )
            .children(duration_chip)
            .child(status_pill);

        if let Some(target) = item.target.clone() {
            row = row
                .cursor_pointer()
                .hover(move |s| s.bg(p.hover_strong).border_color(p.stroke))
                .active(move |s| s.bg(p.press))
                .on_click(cx.listener(move |board, _, _, cx| {
                    let res = navigator::open_target(&target);
                    board.set_notice(res);
                    cx.notify();
                }))
                .child(icon("icons/arrow-up-right.svg", 13.0, p.ink_3));
        } else {
            row = row.hover(move |s| s.bg(p.hover));
        }

        row.into_any_element()
    }

    fn render_settings_page(&self, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let count_value_label = match self.settings.max_visible_tasks {
            Some(n) => format!("{n} 条"),
            None => "不限".to_owned(),
        };

        let can_dec = self
            .settings
            .max_visible_tasks
            .is_none_or(|n| n > MIN_VISIBLE_TASKS);
        let can_inc = self
            .settings
            .max_visible_tasks
            .is_some_and(|n| n < MAX_VISIBLE_TASKS);

        let stepper = div()
            .flex()
            .items_center()
            .rounded(px(5.0))
            .bg(p.control)
            .border_1()
            .border_color(p.stroke)
            .overflow_hidden()
            .child(
                div()
                    .id("limit-dec")
                    .w(px(28.0))
                    .h(px(28.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(can_dec, |el| {
                        el.cursor_pointer()
                            .hover(move |s| s.bg(p.control_hover))
                            .active(move |s| s.bg(p.press))
                            .on_click(cx.listener(|board, _, _, cx| {
                                board.step_max_visible_tasks(-1);
                                cx.notify();
                            }))
                    })
                    .child(icon(
                        "icons/minus.svg",
                        12.0,
                        if can_dec { p.ink } else { p.ink_3 },
                    )),
            )
            .child(
                div()
                    .min_w(px(54.0))
                    .h(px(28.0))
                    .px(px(8.0))
                    .border_l_1()
                    .border_r_1()
                    .border_color(p.stroke)
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.ink)
                    .child(count_value_label),
            )
            .child(
                div()
                    .id("limit-inc")
                    .w(px(28.0))
                    .h(px(28.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(can_inc, |el| {
                        el.cursor_pointer()
                            .hover(move |s| s.bg(p.control_hover))
                            .active(move |s| s.bg(p.press))
                            .on_click(cx.listener(|board, _, _, cx| {
                                board.step_max_visible_tasks(1);
                                cx.notify();
                            }))
                    })
                    .child(icon(
                        "icons/plus.svg",
                        12.0,
                        if can_inc { p.ink } else { p.ink_3 },
                    )),
            );

        let mut presets = div()
            .flex()
            .items_center()
            .gap(px(2.0))
            .p(px(2.0))
            .rounded(px(5.0))
            .bg(p.control)
            .border_1()
            .border_color(p.stroke);

        for (id, label, value) in [
            ("preset-3", "3", Some(3)),
            ("preset-5", "5", Some(5)),
            ("preset-10", "10", Some(10)),
            ("preset-20", "20", Some(20)),
            ("preset-all", "不限", None),
        ] {
            let active = self.settings.max_visible_tasks == value;
            presets = presets.child(
                div()
                    .id(id)
                    .cursor_pointer()
                    .h(px(24.0))
                    .px(px(9.0))
                    .rounded(px(4.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.0))
                    .font_weight(if active {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    })
                    .bg(if active {
                        p.control_checked
                    } else {
                        Hsla::transparent_black()
                    })
                    .text_color(if active { p.ink } else { p.ink_2 })
                    .hover(move |s| {
                        s.bg(if active {
                            p.control_checked
                        } else {
                            p.hover_strong
                        })
                        .text_color(p.ink)
                    })
                    .on_click(cx.listener(move |board, _, _, cx| {
                        board.set_max_visible_tasks(value);
                        cx.notify();
                    }))
                    .child(label),
            );
        }

        let list_count_controls = div()
            .w_full()
            .pt(px(10.0))
            .pl(px(34.0))
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(presets)
            .child(stepper)
            .into_any_element();

        let duration_switch = self.toggle_switch(
            "toggle-duration",
            p,
            self.settings.show_task_duration,
            cx.listener(|board, _, _, cx| {
                board.toggle_show_duration();
                cx.notify();
            }),
        );

        let pin_switch = self.toggle_switch(
            "toggle-pin",
            p,
            self.settings.always_on_top,
            cx.listener(|board, _, _, cx| {
                board.toggle_pin();
                cx.notify();
            }),
        );

        let lock_switch = self.toggle_switch(
            "toggle-screen-lock",
            p,
            self.settings.screen_locked,
            cx.listener(|board, _, _, cx| {
                board.toggle_screen_lock();
                cx.notify();
            }),
        );

        let click_through_switch = self.toggle_switch(
            "toggle-lock-click-through",
            p,
            self.settings.lock_click_through,
            cx.listener(|board, _, _, cx| {
                board.toggle_lock_click_through();
                cx.notify();
            }),
        );

        let mut opacity_segment = div()
            .flex()
            .items_center()
            .gap(px(2.0))
            .p(px(2.0))
            .rounded(px(5.0))
            .bg(p.control)
            .border_1()
            .border_color(p.stroke);

        for (id, label, value) in [
            ("opacity-60", "60%", 60u8),
            ("opacity-75", "75%", 75u8),
            ("opacity-85", "85%", 85u8),
            ("opacity-100", "100%", 100u8),
        ] {
            let active = self.settings.lock_opacity_percent == value;
            opacity_segment = opacity_segment.child(
                div()
                    .id(id)
                    .cursor_pointer()
                    .h(px(24.0))
                    .px(px(9.0))
                    .rounded(px(4.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.0))
                    .font_weight(if active {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    })
                    .bg(if active {
                        p.control_checked
                    } else {
                        Hsla::transparent_black()
                    })
                    .text_color(if active { p.ink } else { p.ink_2 })
                    .hover(move |s| {
                        s.bg(if active {
                            p.control_checked
                        } else {
                            p.hover_strong
                        })
                        .text_color(p.ink)
                    })
                    .on_click(cx.listener(move |board, _, _, cx| {
                        board.set_lock_opacity(value);
                        cx.notify();
                    }))
                    .child(label),
            );
        }

        let mut theme_segment = div()
            .flex()
            .items_center()
            .gap(px(2.0))
            .p(px(2.0))
            .rounded(px(5.0))
            .bg(p.control)
            .border_1()
            .border_color(p.stroke);

        for (id, pref) in [
            ("theme-system", ThemePreference::System),
            ("theme-light", ThemePreference::Light),
            ("theme-dark", ThemePreference::Dark),
        ] {
            let active = self.settings.theme == pref;
            theme_segment = theme_segment.child(
                div()
                    .id(id)
                    .cursor_pointer()
                    .h(px(24.0))
                    .px(px(10.0))
                    .rounded(px(4.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.0))
                    .font_weight(if active {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    })
                    .bg(if active {
                        p.control_checked
                    } else {
                        Hsla::transparent_black()
                    })
                    .text_color(if active { p.ink } else { p.ink_2 })
                    .hover(move |s| {
                        s.bg(if active {
                            p.control_checked
                        } else {
                            p.hover_strong
                        })
                        .text_color(p.ink)
                    })
                    .on_click(cx.listener(move |board, _, _, cx| {
                        board.set_theme(pref);
                        cx.notify();
                    }))
                    .child(pref.label()),
            );
        }

        div()
            .id("settings-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(14.0))
            .py(px(10.0))
            .flex()
            .flex_col()
            .gap(px(7.0))
            .child(section_heading(p, "列表与显示"))
            .child(setting_card(
                p,
                "icons/list.svg",
                "列表显示数量",
                "限制主列表最多展示的任务条数（1–50 或不限）",
                None,
                Some(list_count_controls),
            ))
            .child(setting_card(
                p,
                "icons/clock.svg",
                "显示任务使用时间",
                "在任务卡片右侧显示运行耗时或已完成用时",
                Some(duration_switch),
                None,
            ))
            .child(div().pt(px(4.0)).child(section_heading(p, "窗口与外观")))
            .child(setting_card(
                p,
                "icons/pin.svg",
                "钉在桌面最前",
                "保持窗口始终悬浮在其他应用上方",
                Some(pin_switch),
                None,
            ))
            .child(setting_card(
                p,
                "icons/lock.svg",
                "锁定到屏幕（桌面常驻）",
                "固定位置与尺寸，按 Win+D / Win+空格 仍留在桌面（快捷键 Ctrl+Alt+L）",
                Some(lock_switch),
                None,
            ))
            .child(setting_card(
                p,
                "icons/mouse-pointer.svg",
                "锁定时鼠标穿透",
                "锁定后鼠标点击穿透到下层窗口，悬停右上角锁图标即可解锁",
                Some(click_through_switch),
                None,
            ))
            .child(setting_card(
                p,
                "icons/opacity.svg",
                "锁定时背景不透明度",
                "调整桌面锁定模式下的背景通透程度",
                Some(opacity_segment.into_any_element()),
                None,
            ))
            .child(setting_card(
                p,
                "icons/theme.svg",
                "外观主题",
                "切换深色、浅色或跟随 Windows 系统主题",
                Some(theme_segment.into_any_element()),
                None,
            ))
            .into_any_element()
    }

    fn toggle_switch(
        &self,
        id: &'static str,
        p: Palette,
        on: bool,
        on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
    ) -> AnyElement {
        div()
            .id(id)
            .cursor_pointer()
            .flex()
            .items_center()
            .gap(px(8.0))
            .on_click(on_click)
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(if on { p.ink } else { p.ink_2 })
                    .child(if on { "开" } else { "关" }),
            )
            .child(
                div()
                    .w(px(38.0))
                    .h(px(20.0))
                    .px(px(3.0))
                    .rounded_full()
                    .bg(if on { p.accent } else { p.control })
                    .border_1()
                    .border_color(if on { p.accent } else { p.stroke_strong })
                    .flex()
                    .items_center()
                    .when(on, |el| el.justify_end())
                    .when(!on, |el| el.justify_start())
                    .child(div().size(px(12.0)).rounded_full().bg(if on {
                        p.on_accent
                    } else {
                        p.switch_off
                    })),
            )
            .into_any_element()
    }

    fn render_status_bar(&self, p: Palette) -> AnyElement {
        let (left_text, left_color) = match &self.notice {
            Some(n) if n.is_error => (n.text.clone(), p.danger),
            Some(n) => (n.text.clone(), p.ok),
            None if self.settings.screen_locked => {
                ("悬停右上角解锁 · Ctrl+Alt+L".to_owned(), p.ink_2)
            }
            None => (self.connection_summary(), p.ink_2),
        };

        let status_badge = if self.settings.screen_locked {
            Some("已锁屏")
        } else if self.settings.always_on_top {
            Some("已置顶")
        } else {
            None
        };

        div()
            .h(px(28.0))
            .flex_shrink_0()
            .px(px(14.0))
            .border_t_1()
            .border_color(p.stroke)
            .bg(p.layer)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .text_size(px(11.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(left_color)
                            .child(left_text),
                    )
                    .when_some(status_badge, |el, badge| {
                        el.child(
                            div()
                                .flex_shrink_0()
                                .px(px(5.0))
                                .py(px(1.0))
                                .rounded(px(3.0))
                                .bg(p.accent_tint)
                                .text_color(p.accent)
                                .child(badge),
                        )
                    }),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .text_color(p.ink_3)
                    .child(format!("v{}", env!("CARGO_PKG_VERSION")))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .child(div().size(px(6.0)).rounded_full().bg(p.accent))
                            .child(format!("同步 {}", self.snapshot.updated_at_label)),
                    ),
            )
            .into_any_element()
    }
}

fn icon(path: &'static str, size_px: f32, color: Hsla) -> impl IntoElement {
    svg().path(path).size(px(size_px)).text_color(color)
}

fn section_heading(p: Palette, title: &'static str) -> impl IntoElement {
    div()
        .px(px(2.0))
        .pb(px(2.0))
        .text_size(px(12.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.ink_2)
        .child(title)
}

fn setting_card(
    p: Palette,
    glyph: &'static str,
    title: &'static str,
    desc: &'static str,
    right_control: Option<AnyElement>,
    below_body: Option<AnyElement>,
) -> AnyElement {
    div()
        .flex_none()
        .px(px(14.0))
        .py(px(10.0))
        .rounded(px(6.0))
        .bg(p.layer)
        .border_1()
        .border_color(p.stroke)
        .flex()
        .flex_col()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(px(14.0))
                        .child(
                            div()
                                .w(px(20.0))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(icon(glyph, 18.0, p.ink)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.ink)
                                        .child(title),
                                )
                                .child(div().text_size(px(11.0)).text_color(p.ink_2).child(desc)),
                        ),
                )
                .children(right_control),
        )
        .children(below_body)
        .into_any_element()
}

impl Render for Orbit {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.chrome_synced {
            self.sync_native_chrome();
        }

        let p = self.palette();
        let tasks = self.snapshot.tasks.as_deref().unwrap_or_default();

        let body = match self.page {
            Page::Tasks => self.render_tasks_page(p, tasks, cx),
            Page::Settings => self.render_settings_page(p, cx),
        };

        let window_bg = if self.settings.screen_locked {
            p.window_bg
                .opacity(f32::from(self.settings.lock_opacity_percent) / 100.0)
        } else {
            p.window_bg
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .font_family("Microsoft YaHei UI")
            .bg(window_bg)
            .text_color(p.ink)
            .child(self.render_titlebar(p, window, cx))
            .child(self.render_page_bar(p, tasks, cx))
            .child(body)
            .child(self.render_status_bar(p))
    }
}
