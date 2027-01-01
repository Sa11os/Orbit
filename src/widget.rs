use crate::monitor::{self, MonitorHandle, MonitorMode, MonitorSnapshot};
use crate::navigator;
use crate::task::{self, Status};
use gpui::{Context, FontWeight, Window, div, prelude::*, px, rgb};
use std::time::{Duration, Instant};

struct Notice {
    text: String,
    is_error: bool,
    created_at: Instant,
}

pub struct Orbit {
    snapshot: MonitorSnapshot,
    monitor: MonitorHandle,
    filter: Option<Status>,
    notice: Option<Notice>,
    now_epoch: i64,
}

impl Orbit {
    pub fn new(mode: MonitorMode, cx: &mut Context<Self>) -> Self {
        let (snapshot, monitor) = monitor::start(mode);
        let now_epoch = snapshot.updated_at_epoch;

        cx.spawn(async move |this, cx| {
            let mut last_clock_tick = Instant::now();
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;

                let keep_running = this
                    .update(cx, |board, cx| {
                        let mut changed = false;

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

                        if last_clock_tick.elapsed() >= Duration::from_secs(15) {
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
            filter: None,
            notice: None,
            now_epoch,
        }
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
}

impl Render for Orbit {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tasks = self.snapshot.tasks.as_deref().unwrap_or_default();

        let (mode_label, mode_dot, mode_bg, mode_fg) = match &self.snapshot.mode {
            MonitorMode::Live => ("实时监控", Some(0x65e2c2), 0x1b3430, 0x8ef0d5),
            MonitorMode::File(_) => ("本地文件", Some(0xb2a2ff), 0x2c2846, 0xd4ccff),
            MonitorMode::Demo => ("示例数据", None, 0x302b49, 0xc4bafa),
        };

        let mut mode_badge = div()
            .flex()
            .items_center()
            .gap_1()
            .text_xs()
            .text_color(rgb(mode_fg))
            .rounded_md()
            .bg(rgb(mode_bg))
            .px_2()
            .py_1();
        if let Some(dot_color) = mode_dot {
            mode_badge = mode_badge.child(div().size(px(6.)).rounded_full().bg(rgb(dot_color)));
        }
        mode_badge = mode_badge.child(mode_label);

        let mut header = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .size(px(21.))
                    .border_2()
                    .border_color(rgb(0xb2a2ff))
                    .rounded_full()
                    .child(div().size(px(7.)).bg(rgb(0x65e2c2)).rounded_full()),
            )
            .child(div().text_xl().font_weight(FontWeight::BOLD).child("Orbit"))
            .child(mode_badge)
            .child(div().flex_1());

        if self.snapshot.mode != MonitorMode::Demo {
            header = header.child(
                div()
                    .id("reload")
                    .cursor_pointer()
                    .rounded_md()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .text_color(rgb(0xbeb6ff))
                    .hover(|s| s.bg(rgb(0x252a3a)).text_color(rgb(0xffffff)))
                    .on_click(cx.listener(|board, _, _, cx| {
                        board.monitor.request_refresh();
                        board.set_notice(Ok("正在刷新状态…".to_owned()));
                        cx.notify();
                    }))
                    .child("刷新"),
            );
        }

        let mut tabs = div().flex().gap_1();
        for (label, status) in [
            ("全部", None),
            ("进行中", Some(Status::Running)),
            ("待确认", Some(Status::Waiting)),
        ] {
            let count = tasks
                .iter()
                .filter(|t| status.is_none_or(|s| s == t.status))
                .count();
            tabs = tabs.child(
                div()
                    .id(label)
                    .cursor_pointer()
                    .rounded_md()
                    .px_2()
                    .py_1()
                    .text_sm()
                    .text_color(rgb(0xb2b9cb))
                    .hover(|s| s.bg(rgb(0x242937)))
                    .when(self.filter == status, |s| {
                        s.bg(rgb(0x343056)).text_color(rgb(0xe1dbff))
                    })
                    .on_click(cx.listener(move |board, _, _, cx| {
                        board.filter = status;
                        cx.notify();
                    }))
                    .child(format!("{label}  {count}")),
            );
        }

        let mut list = div()
            .id("tasks")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_2();

        let mut empty = true;
        for (i, item) in tasks
            .iter()
            .enumerate()
            .filter(|(_, t)| self.filter.is_none_or(|s| s == t.status))
        {
            empty = false;
            let mut meta_parts = vec![item.source.label().to_owned()];
            if let Some(detail) = &item.detail {
                meta_parts.push(detail.clone());
            }
            if let Some(ts) = item.updated_at {
                meta_parts.push(task::format_relative_time(ts, self.now_epoch));
            }
            let subtitle = meta_parts.join(" · ");

            let mut row = div()
                .id(i)
                .flex_none()
                .flex()
                .items_center()
                .p_3()
                .gap_3()
                .rounded_lg()
                .bg(rgb(0x202431))
                .child(
                    div()
                        .w(px(3.))
                        .h(px(34.))
                        .rounded_full()
                        .bg(rgb(item.source.accent_rgb())),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(div().text_sm().truncate().child(item.title.clone()))
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(0xa8b1c8))
                                .truncate()
                                .child(subtitle),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(item.status.color_rgb()))
                        .child(item.status.label()),
                );

            if let Some(target) = item.target.clone() {
                row = row
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(0x2e3447)))
                    .on_click(cx.listener(move |board, _, _, cx| {
                        let res = navigator::open_target(&target);
                        board.set_notice(res);
                        cx.notify();
                    }))
                    .child(div().text_xs().text_color(rgb(0x9ca6c2)).child("↗"));
            }
            list = list.child(row);
        }

        if empty {
            let empty_text = if let Err(err) = &self.snapshot.tasks {
                err.clone()
            } else if self.snapshot.mode == MonitorMode::Live && self.filter.is_none() {
                "当前没有进行中或待确认的任务".to_owned()
            } else {
                "暂无任务".to_owned()
            };
            list = list.child(
                div()
                    .py_6()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1()
                    .child(div().text_sm().text_color(rgb(0xb2b9cb)).child(empty_text))
                    .when(
                        self.snapshot.mode == MonitorMode::Live && self.snapshot.tasks.is_ok(),
                        |el| {
                            el.child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(0x7c859e))
                                    .child("有新任务运行或等待确认时会自动出现"),
                            )
                        },
                    ),
            );
        }

        let (footer_left, footer_left_color) = match &self.notice {
            Some(n) if n.is_error => (n.text.clone(), 0xffb38a),
            Some(n) => (n.text.clone(), 0x8ef0d5),
            None => (self.connection_summary(), 0x7e87a1),
        };

        let footer = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .pt_1()
            .border_t_1()
            .border_color(rgb(0x232838))
            .text_xs()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(rgb(footer_left_color))
                    .child(footer_left),
            )
            .child(
                div()
                    .text_color(rgb(0x6e7791))
                    .child(format!("同步 {}", self.snapshot.updated_at_label)),
            );

        div()
            .size_full()
            .flex()
            .flex_col()
            .p_4()
            .gap_3()
            .font_family("Microsoft YaHei UI")
            .bg(rgb(0x141720))
            .text_color(rgb(0xf3f5fc))
            .child(header)
            .child(tabs)
            .child(list)
            .child(footer)
    }
}
