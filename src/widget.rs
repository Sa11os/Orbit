use crate::monitor::{self, MonitorHandle, MonitorMode, MonitorSnapshot};
use crate::navigator;
use crate::settings::{
    self, AppSettings, MAX_LOCK_OPACITY, MAX_VISIBLE_TASKS, MIN_LOCK_OPACITY, MIN_VISIBLE_TASKS,
    ThemePreference,
};
use crate::task::{self, Source, Status, Task};
use crate::theme::Palette;
use crate::tray::{self, TrayAction, TrayIcon, TrayStatus};
use crate::update::{self, UpdateManager, UpdateSchedule, UpdateState, UpdateStatus};
use crate::window_win;
use gpui::{
    AnyElement, Context, FontWeight, Hsla, MouseButton, Window, WindowControlArea, div, prelude::*,
    px, rgb, svg,
};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc;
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

#[derive(Default)]
struct PinnedTasks {
    entries: HashMap<String, u64>,
    next_seq: u64,
}

impl PinnedTasks {
    fn toggle(&mut self, task_id: &str) -> bool {
        if self.entries.remove(task_id).is_some() {
            false
        } else {
            self.next_seq += 1;
            self.entries.insert(task_id.to_owned(), self.next_seq);
            true
        }
    }

    fn is_pinned(&self, task_id: &str) -> bool {
        self.entries.contains_key(task_id)
    }

    fn prune(&mut self, snapshot: &MonitorSnapshot) {
        if self.entries.is_empty() {
            return;
        }
        let Ok(tasks) = &snapshot.tasks else {
            return;
        };
        let present: HashSet<&str> = tasks.iter().map(|t| t.id.as_str()).collect();
        self.entries.retain(|id, _| {
            if present.contains(id.as_str()) {
                return true;
            }
            snapshot.mode == MonitorMode::Live
                && ((id.starts_with("antigravity:") && !snapshot.antigravity_connected)
                    || (id.starts_with("chatgpt:") && !snapshot.chatgpt_connected))
        });
    }

    fn ordered_filtered<'a>(&self, tasks: &'a [Task], filter: Option<Status>) -> Vec<&'a Task> {
        let mut filtered: Vec<&'a Task> = tasks
            .iter()
            .filter(|t| filter.is_none_or(|s| s == t.status))
            .collect();
        if !self.entries.is_empty() {
            filtered.sort_by(
                |a, b| match (self.entries.get(&a.id), self.entries.get(&b.id)) {
                    (Some(sa), Some(sb)) => sb.cmp(sa),
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => std::cmp::Ordering::Equal,
                },
            );
        }
        filtered
    }
}

pub struct Orbit {
    snapshot: MonitorSnapshot,
    monitor: MonitorHandle,
    updater: UpdateManager,
    update_state: UpdateState,
    update_schedule: UpdateSchedule,
    dismissed_update_version: Option<String>,
    settings: AppSettings,
    page: Page,
    filter: Option<Status>,
    pinned_tasks: PinnedTasks,
    notice: Option<Notice>,
    now_epoch: i64,
    chrome_synced: bool,
    unlock_hovered: bool,
    tray: Option<TrayIcon>,
    tray_rx: mpsc::Receiver<TrayAction>,
    hidden_to_tray: bool,
    force_quit: bool,
    last_tray_status: TrayStatus,
}

impl Orbit {
    pub fn new(
        mode: MonitorMode,
        settings: AppSettings,
        silent: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (snapshot, monitor) = monitor::start(mode);
        let now_epoch = snapshot.updated_at_epoch;
        let updater_root = settings::app_data_dir().unwrap_or_else(std::env::temp_dir);
        let updater = UpdateManager::new(updater_root);
        let mut update_schedule = UpdateSchedule::default();
        update_schedule.set_enabled(settings.auto_check_updates, Instant::now(), true);

        let (tray_tx, tray_rx) = mpsc::channel();
        let tray = TrayIcon::spawn(tray_tx);
        let hidden_to_tray = silent && tray.is_some();
        if hidden_to_tray {
            window_win::mark_started_hidden();
        }

        let weak_close = cx.weak_entity();
        window.on_window_should_close(cx, move |_, cx| {
            weak_close
                .update(cx, |board, cx| {
                    if !board.force_quit && board.settings.close_to_tray && board.tray.is_some() {
                        board.hide_to_tray();
                        cx.notify();
                        false
                    } else {
                        true
                    }
                })
                .unwrap_or(true)
        });

        cx.spawn(async move |this, cx| {
            let mut last_clock_tick = Instant::now();
            loop {
                let poll_ms = this
                    .read_with(cx, |board, _| {
                        if board.settings.screen_locked && !board.hidden_to_tray {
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

                        while let Ok(action) = board.tray_rx.try_recv() {
                            match action {
                                TrayAction::ToggleShow => {
                                    if board.hidden_to_tray {
                                        board.show_from_tray();
                                    } else if board.settings.close_to_tray {
                                        board.hide_to_tray();
                                    } else {
                                        board.show_from_tray();
                                    }
                                    changed = true;
                                }
                                TrayAction::Show => {
                                    board.show_from_tray();
                                    changed = true;
                                }
                                TrayAction::Hide => {
                                    board.hide_to_tray();
                                    changed = true;
                                }
                                TrayAction::ToggleLock => {
                                    if board.hidden_to_tray {
                                        board.show_from_tray();
                                    }
                                    board.toggle_screen_lock();
                                    changed = true;
                                }
                                TrayAction::TogglePin => {
                                    board.toggle_pin();
                                    changed = true;
                                }
                                TrayAction::CheckUpdates => {
                                    board.show_from_tray();
                                    board.page = Page::Settings;
                                    board.check_for_updates();
                                    changed = true;
                                }
                                TrayAction::ShowUpdate => {
                                    board.show_from_tray();
                                    board.page = Page::Settings;
                                    changed = true;
                                }
                                TrayAction::Quit => {
                                    board.quit_app(cx);
                                    return;
                                }
                            }
                        }

                        let lock_poll =
                            window_win::poll_lock_controls(UNLOCK_ZONE_WIDTH, UNLOCK_ZONE_HEIGHT);
                        if lock_poll.hotkey_toggled {
                            if board.hidden_to_tray {
                                board.show_from_tray();
                            }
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
                            board.pinned_tasks.prune(&board.snapshot);
                            changed = true;
                        }

                        let now_inst = Instant::now();
                        while let Ok(next_update) = board.updater.rx.try_recv() {
                            board.update_state = next_update;
                            if board.update_schedule.observe(&board.update_state, now_inst)
                                && let Some(rel) = &board.update_state.release
                            {
                                if board.dismissed_update_version.as_deref()
                                    != Some(rel.version.as_str())
                                {
                                    board.dismissed_update_version = None;
                                }
                                if board.hidden_to_tray
                                    && let Some(tray) = &board.tray
                                {
                                    tray.notify_update(&rel.version);
                                }
                                board.set_notice(Ok(format!("发现新版本 v{}", rel.version)));
                            }
                            changed = true;
                        }

                        if board.update_schedule.take_due(now_inst) {
                            board.updater.check();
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
                        let tick_interval = if has_running
                            && board.settings.show_task_duration
                            && !board.hidden_to_tray
                        {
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

                        board.sync_tray_status();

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

        let mut board = Self {
            snapshot,
            monitor,
            updater,
            update_state: UpdateState::default(),
            update_schedule,
            dismissed_update_version: None,
            settings,
            page: Page::Tasks,
            filter: None,
            pinned_tasks: PinnedTasks::default(),
            notice: None,
            now_epoch,
            chrome_synced: false,
            unlock_hovered: false,
            tray,
            tray_rx,
            hidden_to_tray,
            force_quit: false,
            last_tray_status: TrayStatus::default(),
        };
        let initial_tray = board.compute_tray_status();
        board.last_tray_status = initial_tray;
        if let Some(t) = &board.tray {
            t.update_status(initial_tray);
        }
        board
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
        let first_sync = !self.chrome_synced;
        window_win::ensure_hooks_installed();
        if first_sync {
            window_win::set_window_icon(tray::create_orbit_hicon());
        }
        window_win::set_hide_from_taskbar(self.settings.hide_from_taskbar);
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

    fn compute_tray_status(&self) -> TrayStatus {
        let tasks = self.snapshot.tasks.as_deref().unwrap_or_default();
        TrayStatus {
            visible: !self.hidden_to_tray,
            locked: self.settings.screen_locked,
            pinned: self.settings.always_on_top,
            running_count: tasks.iter().filter(|t| t.status == Status::Running).count(),
            waiting_count: tasks.iter().filter(|t| t.status == Status::Waiting).count(),
        }
    }

    fn sync_tray_status(&mut self) {
        let next = self.compute_tray_status();
        if next != self.last_tray_status {
            self.last_tray_status = next;
            if let Some(tray) = &self.tray {
                tray.update_status(next);
            }
        }
    }

    fn hide_to_tray(&mut self) {
        if self.tray.is_none() {
            return;
        }
        self.hidden_to_tray = true;
        self.unlock_hovered = false;
        window_win::hide_window_to_tray();
        self.sync_tray_status();
    }

    fn show_from_tray(&mut self) {
        self.hidden_to_tray = false;
        window_win::set_hide_from_taskbar(self.settings.hide_from_taskbar);
        window_win::show_window_from_tray(
            self.settings.screen_locked,
            self.settings.always_on_top,
            self.settings.lock_click_through,
        );
        self.sync_tray_status();
    }

    fn quit_app(&mut self, cx: &mut Context<Self>) {
        self.force_quit = true;
        self.tray = None;
        cx.quit();
    }

    fn toggle_close_to_tray(&mut self) {
        self.settings.close_to_tray = !self.settings.close_to_tray;
        self.persist_settings();
    }

    fn toggle_hide_from_taskbar(&mut self) {
        self.settings.hide_from_taskbar = !self.settings.hide_from_taskbar;
        window_win::set_hide_from_taskbar(self.settings.hide_from_taskbar);
        self.persist_settings();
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
        self.sync_tray_status();
        let msg = if next {
            "已钉在桌面最前"
        } else {
            "已取消桌面置顶"
        };
        self.set_notice(Ok(msg.to_owned()));
    }

    fn toggle_task_pin(&mut self, task_id: String) {
        let pinned = self.pinned_tasks.toggle(&task_id);
        let msg = if pinned {
            "已临时置顶 · 移出列表或重启后自动取消"
        } else {
            "已取消任务置顶"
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
        self.sync_tray_status();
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

    fn toggle_auto_check_updates(&mut self) {
        let next = !self.settings.auto_check_updates;
        self.settings.auto_check_updates = next;
        self.update_schedule
            .set_enabled(next, Instant::now(), false);
        self.persist_settings();
    }

    fn check_for_updates(&mut self) {
        self.updater.check();
    }

    fn download_update(&mut self) {
        if let Err(err) = self.updater.download() {
            self.set_notice(Err(err));
        }
    }

    fn cancel_update_download(&mut self) {
        self.updater.cancel();
    }

    fn install_update(&mut self) {
        match self.updater.install() {
            Ok(()) => self.set_notice(Ok("正在启动更新安装向导…".to_owned())),
            Err(err) => self.set_notice(Err(err)),
        }
    }

    fn open_update_folder(&mut self) {
        if let Err(err) = self.updater.open_folder() {
            self.set_notice(Err(err));
        }
    }

    fn open_release_page(&mut self) {
        if let Err(err) = self.updater.open_release_page() {
            self.set_notice(Err(err));
        }
    }

    fn set_theme(&mut self, pref: ThemePreference) {
        self.settings.theme = pref;
        window_win::apply_window_chrome(self.is_dark_theme());
        self.persist_settings();
    }

    fn reset_settings(&mut self) {
        self.settings = AppSettings::default();
        self.update_schedule
            .set_enabled(self.settings.auto_check_updates, Instant::now(), true);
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
            right = right
                .child(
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
                )
                .child(
                    div()
                        .id("settings-quit")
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
                        .text_color(p.danger)
                        .hover(move |s| s.bg(p.control_hover))
                        .active(move |s| s.bg(p.press))
                        .on_click(cx.listener(|board, _, _, cx| {
                            board.quit_app(cx);
                        }))
                        .child(icon("icons/power.svg", 13.0, p.danger))
                        .child("退出"),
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

        let update_banner = (!self.settings.screen_locked)
            .then(|| {
                let rel = self.update_state.release.as_ref()?;
                if !matches!(
                    self.update_state.status,
                    UpdateStatus::Available | UpdateStatus::Downloaded
                ) {
                    return None;
                }
                if self.dismissed_update_version.as_deref() == Some(rel.version.as_str()) {
                    return None;
                }
                let ver = rel.version.clone();
                let ready = self.update_state.status == UpdateStatus::Downloaded;
                Some(
                    div()
                        .flex_shrink_0()
                        .mx(px(14.0))
                        .mt(px(10.0))
                        .px(px(11.0))
                        .py(px(7.0))
                        .rounded(px(6.0))
                        .bg(p.accent_tint)
                        .border_1()
                        .border_color(p.accent.opacity(0.4))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(icon("icons/sparkles.svg", 13.0, p.accent))
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.ink)
                                        .child(if ready {
                                            format!("v{ver} 安装包已就绪")
                                        } else {
                                            format!("发现新版本 v{ver}")
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap(px(5.0))
                                .child(
                                    div()
                                        .id("banner-open-update")
                                        .cursor_pointer()
                                        .h(px(22.0))
                                        .px(px(8.0))
                                        .rounded(px(4.0))
                                        .bg(p.accent)
                                        .flex()
                                        .items_center()
                                        .text_size(px(11.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.on_accent)
                                        .hover(move |s| s.bg(p.accent.opacity(0.88)))
                                        .on_click(cx.listener(|board, _, _, cx| {
                                            board.page = Page::Settings;
                                            cx.notify();
                                        }))
                                        .child(if ready {
                                            "立即安装"
                                        } else {
                                            "查看更新"
                                        }),
                                )
                                .child(
                                    div()
                                        .id("banner-dismiss-update")
                                        .cursor_pointer()
                                        .h(px(22.0))
                                        .px(px(7.0))
                                        .rounded(px(4.0))
                                        .bg(p.control)
                                        .flex()
                                        .items_center()
                                        .text_size(px(11.0))
                                        .text_color(p.ink_2)
                                        .hover(move |s| s.bg(p.control_hover).text_color(p.ink))
                                        .on_click(cx.listener(move |board, _, _, cx| {
                                            board.dismissed_update_version = Some(ver.clone());
                                            cx.notify();
                                        }))
                                        .child("稍后"),
                                ),
                        ),
                )
            })
            .flatten();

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
            ));

        let filtered = self.pinned_tasks.ordered_filtered(tasks, self.filter);
        let filtered_total = filtered.len();
        let limit = self.settings.max_visible_tasks.unwrap_or(usize::MAX);
        let visible: Vec<&Task> = filtered.into_iter().take(limit).collect();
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
                        "本次用时 · 状态"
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
            for (i, item) in visible.into_iter().enumerate() {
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
            .children(update_banner)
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

        let is_pinned = self.pinned_tasks.is_pinned(&item.id);
        let locked = self.settings.screen_locked;

        let mut main_area = div()
            .id(("task-open", index))
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .pl(px(10.0))
            .pr(px(if locked && !is_pinned { 10.0 } else { 4.0 }))
            .py(px(9.0))
            .gap(px(10.0))
            .rounded(px(5.0))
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
            main_area = main_area
                .cursor_pointer()
                .active(move |s| s.bg(p.press))
                .on_click(cx.listener(move |board, _, _, cx| {
                    let res = navigator::open_target(&target);
                    board.set_notice(res);
                    cx.notify();
                }))
                .child(icon("icons/arrow-up-right.svg", 13.0, p.ink_3));
        }

        let mut row = div()
            .id(("task-row", index))
            .flex_none()
            .flex()
            .items_center()
            .rounded(px(5.0))
            .border_1();

        if is_pinned {
            row = row
                .bg(p.accent.opacity(0.08))
                .border_color(p.accent.opacity(0.32))
                .hover(move |s| s.bg(p.accent.opacity(0.14)));
        } else if item.target.is_some() {
            row = row
                .border_color(Hsla::transparent_black())
                .hover(move |s| s.bg(p.hover_strong).border_color(p.stroke));
        } else {
            row = row
                .border_color(Hsla::transparent_black())
                .hover(move |s| s.bg(p.hover));
        }

        row = row.child(main_area);

        if !locked {
            let task_id = item.id.clone();
            let mut pin_btn = div()
                .id(("task-pin", index))
                .flex_shrink_0()
                .mr(px(6.0))
                .w(px(24.0))
                .h(px(24.0))
                .rounded(px(4.0))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .active(move |s| s.bg(p.press))
                .on_click(cx.listener(move |board, _, _, cx| {
                    board.toggle_task_pin(task_id.clone());
                    cx.notify();
                }));

            if is_pinned {
                pin_btn = pin_btn
                    .bg(p.accent_tint)
                    .hover(move |s| s.bg(p.accent.opacity(0.22)))
                    .child(icon("icons/pin-filled.svg", 12.0, p.accent));
            } else {
                pin_btn = pin_btn.hover(move |s| s.bg(p.control_hover)).child(icon(
                    "icons/pin.svg",
                    12.0,
                    p.ink_3,
                ));
            }

            row = row.child(pin_btn);
        } else if is_pinned {
            row = row.child(
                div()
                    .flex_shrink_0()
                    .mr(px(8.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon("icons/pin-filled.svg", 12.0, p.accent)),
            );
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

        let auto_update_switch = self.toggle_switch(
            "toggle-auto-update",
            p,
            self.settings.auto_check_updates,
            cx.listener(|board, _, _, cx| {
                board.toggle_auto_check_updates();
                cx.notify();
            }),
        );

        let close_to_tray_switch = self.toggle_switch(
            "toggle-close-to-tray",
            p,
            self.settings.close_to_tray,
            cx.listener(|board, _, _, cx| {
                board.toggle_close_to_tray();
                cx.notify();
            }),
        );

        let hide_taskbar_switch = self.toggle_switch(
            "toggle-hide-taskbar",
            p,
            self.settings.hide_from_taskbar,
            cx.listener(|board, _, _, cx| {
                board.toggle_hide_from_taskbar();
                cx.notify();
            }),
        );

        let update_card = self.render_update_card(p, cx);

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
                "显示本次任务用时",
                "在任务卡片右侧显示当前单次任务的运行或完成耗时",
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
            .child(div().pt(px(4.0)).child(section_heading(p, "后台与托盘")))
            .child(setting_card(
                p,
                "icons/tray.svg",
                "关闭窗口时隐藏到系统托盘",
                "点击关闭按钮保持后台运行与任务监控，可从托盘重新打开或退出",
                Some(close_to_tray_switch),
                None,
            ))
            .child(setting_card(
                p,
                "icons/eye-off.svg",
                "在任务栏隐藏图标",
                "仅在系统托盘显示图标，不占用任务栏空间",
                Some(hide_taskbar_switch),
                None,
            ))
            .child(div().pt(px(4.0)).child(section_heading(p, "软件更新")))
            .child(setting_card(
                p,
                "icons/sparkles.svg",
                "自动检查更新",
                "启动时及运行期间每 24 小时检查 GitHub 最新正式版",
                Some(auto_update_switch),
                None,
            ))
            .child(update_card)
            .into_any_element()
    }

    fn render_update_card(&self, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let u = &self.update_state;
        let current = &u.current_version;
        let subtitle = match u.status {
            UpdateStatus::Idle => format!("当前版本 v{current} · 点击检查 GitHub 最新正式版"),
            UpdateStatus::Checking => format!("当前版本 v{current} · 正在连接 GitHub 检查更新…"),
            UpdateStatus::UpToDate => format!("当前版本 v{current} · 已是最新正式版"),
            UpdateStatus::Available => {
                if let Some(rel) = &u.release {
                    let size_hint = if rel.asset_size > 0 {
                        format!("（{}）", update::format_bytes(rel.asset_size))
                    } else {
                        String::new()
                    };
                    format!("当前 v{current} → 发现新版本 v{}{size_hint}", rel.version)
                } else {
                    format!("当前版本 v{current} · 发现可用更新")
                }
            }
            UpdateStatus::Downloading => {
                let pct = if u.total > 0 {
                    ((u.downloaded as f64 / u.total as f64) * 100.0).min(100.0)
                } else {
                    0.0
                };
                if u.total > 0 {
                    format!(
                        "正在下载 {:.0}% · {} / {} · {}",
                        pct,
                        update::format_bytes(u.downloaded),
                        update::format_bytes(u.total),
                        update::format_speed(u.speed_bps)
                    )
                } else {
                    format!(
                        "正在下载 {} · {}",
                        update::format_bytes(u.downloaded),
                        update::format_speed(u.speed_bps)
                    )
                }
            }
            UpdateStatus::Downloaded => {
                let ver = u
                    .release
                    .as_ref()
                    .map(|r| format!("v{}", r.version))
                    .unwrap_or_else(|| "新版".to_owned());
                let badge = if u.verified {
                    "SHA-256 校验通过"
                } else {
                    "下载完成"
                };
                format!("{ver} 安装包已就绪（{badge}）")
            }
            UpdateStatus::Error => format!("当前版本 v{current} · 更新操作遇到问题"),
        };

        let mut body = div()
            .w_full()
            .pt(px(10.0))
            .pl(px(34.0))
            .flex()
            .flex_col()
            .gap(px(8.0));

        if u.status == UpdateStatus::Downloading {
            let ratio = if u.total > 0 {
                (u.downloaded as f32 / u.total as f32).clamp(0.02, 1.0)
            } else {
                0.25
            };
            body = body.child(
                div()
                    .w_full()
                    .h(px(5.0))
                    .rounded_full()
                    .bg(p.control)
                    .overflow_hidden()
                    .child(
                        div()
                            .h_full()
                            .w(gpui::relative(ratio))
                            .rounded_full()
                            .bg(p.accent),
                    ),
            );
        }

        if let Some(err) = &u.error {
            body = body.child(
                div()
                    .px(px(9.0))
                    .py(px(6.0))
                    .rounded(px(5.0))
                    .bg(p.control)
                    .border_1()
                    .border_color(p.danger.opacity(0.45))
                    .text_size(px(11.0))
                    .text_color(p.danger)
                    .child(err.clone()),
            );
        }

        let action_btn = |id: &'static str,
                          label: &'static str,
                          primary: bool,
                          on_click: Box<
            dyn Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
        >| {
            div()
                .id(id)
                .cursor_pointer()
                .h(px(26.0))
                .px(px(10.0))
                .rounded(px(5.0))
                .bg(if primary { p.accent } else { p.control })
                .border_1()
                .border_color(if primary { p.accent } else { p.stroke })
                .flex()
                .items_center()
                .gap(px(5.0))
                .text_size(px(12.0))
                .font_weight(if primary {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if primary { p.on_accent } else { p.ink })
                .hover(move |s| {
                    s.bg(if primary {
                        p.accent.opacity(0.88)
                    } else {
                        p.control_hover
                    })
                })
                .active(move |s| {
                    s.bg(if primary {
                        p.accent.opacity(0.76)
                    } else {
                        p.press
                    })
                })
                .on_click(move |ev, win, cx| on_click(ev, win, cx))
                .child(label)
        };

        let mut actions = div().flex().flex_wrap().items_center().gap(px(6.0));
        match u.status {
            UpdateStatus::Checking => {
                actions = actions.child(
                    div()
                        .h(px(26.0))
                        .px(px(10.0))
                        .rounded(px(5.0))
                        .bg(p.control)
                        .border_1()
                        .border_color(p.stroke)
                        .flex()
                        .items_center()
                        .text_size(px(12.0))
                        .text_color(p.ink_3)
                        .child("正在检查…"),
                );
            }
            UpdateStatus::Available => {
                actions = actions
                    .child(action_btn(
                        "update-download",
                        "下载安装包",
                        true,
                        Box::new(cx.listener(|board, _, _, cx| {
                            board.download_update();
                            cx.notify();
                        })),
                    ))
                    .child(action_btn(
                        "update-recheck",
                        "重新检查",
                        false,
                        Box::new(cx.listener(|board, _, _, cx| {
                            board.check_for_updates();
                            cx.notify();
                        })),
                    ))
                    .child(action_btn(
                        "update-open-page",
                        "GitHub 发布页",
                        false,
                        Box::new(cx.listener(|board, _, _, cx| {
                            board.open_release_page();
                            cx.notify();
                        })),
                    ));
            }
            UpdateStatus::Downloading => {
                actions = actions.child(action_btn(
                    "update-cancel",
                    "取消下载",
                    false,
                    Box::new(cx.listener(|board, _, _, cx| {
                        board.cancel_update_download();
                        cx.notify();
                    })),
                ));
            }
            UpdateStatus::Downloaded => {
                actions = actions
                    .child(action_btn(
                        "update-install",
                        "立即安装更新",
                        true,
                        Box::new(cx.listener(|board, _, _, cx| {
                            board.install_update();
                            cx.notify();
                        })),
                    ))
                    .child(action_btn(
                        "update-open-folder",
                        "打开下载目录",
                        false,
                        Box::new(cx.listener(|board, _, _, cx| {
                            board.open_update_folder();
                            cx.notify();
                        })),
                    ))
                    .child(action_btn(
                        "update-recheck",
                        "重新检查",
                        false,
                        Box::new(cx.listener(|board, _, _, cx| {
                            board.check_for_updates();
                            cx.notify();
                        })),
                    ));
            }
            UpdateStatus::Idle | UpdateStatus::UpToDate | UpdateStatus::Error => {
                actions = actions
                    .child(action_btn(
                        "update-check",
                        "检查更新",
                        true,
                        Box::new(cx.listener(|board, _, _, cx| {
                            board.check_for_updates();
                            cx.notify();
                        })),
                    ))
                    .child(action_btn(
                        "update-open-page",
                        "GitHub 发布页",
                        false,
                        Box::new(cx.listener(|board, _, _, cx| {
                            board.open_release_page();
                            cx.notify();
                        })),
                    ));
            }
        }
        body = body.child(actions);

        if let Some(rel) = &u.release
            && !rel.notes.is_empty()
        {
            let preview: String = rel.notes.lines().take(12).collect::<Vec<_>>().join("\n");
            body = body.child(
                div()
                    .w_full()
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(5.0))
                    .bg(p.control)
                    .border_1()
                    .border_color(p.stroke)
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.ink)
                            .child(format!("{} 更新说明", rel.name)),
                    )
                    .child(div().text_size(px(11.0)).text_color(p.ink_2).child(preview)),
            );
        }

        setting_card(
            p,
            "icons/download.svg",
            "GitHub 检查更新与安装",
            &subtitle,
            None,
            Some(body.into_any_element()),
        )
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

    fn render_status_bar(&self, p: Palette, cx: &mut Context<Self>) -> AnyElement {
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

        let update_badge = self
            .update_state
            .release
            .as_ref()
            .filter(|_| {
                matches!(
                    self.update_state.status,
                    UpdateStatus::Available | UpdateStatus::Downloaded
                )
            })
            .map(|r| {
                if self.update_state.status == UpdateStatus::Downloaded {
                    "更新就绪".to_owned()
                } else {
                    format!("新版本 v{}", r.version)
                }
            });

        let version_btn = div()
            .id("status-version")
            .flex()
            .items_center()
            .gap(px(5.0))
            .when(!self.settings.screen_locked, |el| {
                el.cursor_pointer()
                    .px(px(4.0))
                    .py(px(1.0))
                    .rounded(px(3.0))
                    .hover(move |s| s.bg(p.hover_strong).text_color(p.ink))
                    .on_click(cx.listener(|board, _, _, cx| {
                        board.page = Page::Settings;
                        cx.notify();
                    }))
            })
            .child(format!("v{}", env!("CARGO_PKG_VERSION")))
            .when_some(update_badge, |el, label| {
                el.child(
                    div()
                        .px(px(5.0))
                        .py(px(0.5))
                        .rounded(px(3.0))
                        .bg(p.accent_tint)
                        .text_color(p.accent)
                        .child(label),
                )
            });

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
                    .child(version_btn)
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
    desc: &str,
    right_control: Option<AnyElement>,
    below_body: Option<AnyElement>,
) -> AnyElement {
    let desc_owned = desc.to_owned();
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
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(p.ink_2)
                                        .child(desc_owned),
                                ),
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
            .child(self.render_status_bar(p, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_task(id: &str, status: Status) -> Task {
        Task {
            id: id.to_owned(),
            source: Source::Antigravity,
            title: id.to_owned(),
            status,
            detail: None,
            started_at: Some(100),
            duration_secs: None,
            updated_at: Some(200),
            target: None,
        }
    }

    fn sample_snapshot(
        mode: MonitorMode,
        tasks: Result<Vec<Task>, String>,
        antigravity_connected: bool,
        chatgpt_connected: bool,
    ) -> MonitorSnapshot {
        MonitorSnapshot {
            mode,
            tasks,
            antigravity_connected,
            chatgpt_connected,
            updated_at_epoch: 200,
            updated_at_label: "00:00:00".to_owned(),
        }
    }

    #[test]
    fn pinned_tasks_move_to_top_and_preserve_unpinned_order() {
        let tasks = vec![
            sample_task("r1", Status::Running),
            sample_task("r2", Status::Running),
            sample_task("w1", Status::Waiting),
            sample_task("w2", Status::Waiting),
        ];

        let mut pinned = PinnedTasks::default();
        assert!(pinned.toggle("w1"));
        let ids: Vec<&str> = pinned
            .ordered_filtered(&tasks, None)
            .into_iter()
            .map(|t| t.id.as_str())
            .collect();
        assert_eq!(ids, vec!["w1", "r1", "r2", "w2"]);

        assert!(pinned.toggle("r2"));
        let ids: Vec<&str> = pinned
            .ordered_filtered(&tasks, None)
            .into_iter()
            .map(|t| t.id.as_str())
            .collect();
        assert_eq!(ids, vec!["r2", "w1", "r1", "w2"]);

        // Status filter still applies cleanly.
        let waiting_ids: Vec<&str> = pinned
            .ordered_filtered(&tasks, Some(Status::Waiting))
            .into_iter()
            .map(|t| t.id.as_str())
            .collect();
        assert_eq!(waiting_ids, vec!["w1", "w2"]);

        // Toggling again unpins and restores original order.
        assert!(!pinned.toggle("r2"));
        assert!(!pinned.toggle("w1"));
        let ids: Vec<&str> = pinned
            .ordered_filtered(&tasks, None)
            .into_iter()
            .map(|t| t.id.as_str())
            .collect();
        assert_eq!(ids, vec!["r1", "r2", "w1", "w2"]);
    }

    #[test]
    fn pinned_tasks_auto_expire_when_removed_from_snapshot() {
        let mut pinned = PinnedTasks::default();
        pinned.toggle("antigravity:a1");
        pinned.toggle("chatgpt:c1");
        pinned.toggle("antigravity:a2");

        // Transient snapshot errors must not drop pins.
        pinned.prune(&sample_snapshot(
            MonitorMode::Live,
            Err("read failed".to_owned()),
            true,
            true,
        ));
        assert!(pinned.is_pinned("antigravity:a1"));
        assert!(pinned.is_pinned("chatgpt:c1"));
        assert!(pinned.is_pinned("antigravity:a2"));

        // Disconnected source keeps its pins, while missing task on connected source is pruned.
        pinned.prune(&sample_snapshot(
            MonitorMode::Live,
            Ok(vec![sample_task("antigravity:a1", Status::Running)]),
            true,
            false,
        ));
        assert!(pinned.is_pinned("antigravity:a1"));
        assert!(pinned.is_pinned("chatgpt:c1"));
        assert!(!pinned.is_pinned("antigravity:a2"));

        // Once the source reconnects and the task is still absent, its pin expires.
        pinned.prune(&sample_snapshot(
            MonitorMode::Live,
            Ok(vec![sample_task("antigravity:a1", Status::Running)]),
            true,
            true,
        ));
        assert!(pinned.is_pinned("antigravity:a1"));
        assert!(!pinned.is_pinned("chatgpt:c1"));
    }
}
