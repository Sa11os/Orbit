use crate::sqlite::SqliteDb;
use crate::task::{self, Source, Status, Task, TaskTarget};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use url::Url;

const UNREAD_RECENCY_SECS: i64 = 7 * 86_400;
const RUNNING_ROLLOUT_FRESH_SECS: i64 = 20 * 60;
const APPROVAL_ROLLOUT_FRESH_SECS: i64 = 6 * 3600;
const ACTIVE_TURN_FRESH_SECS: i64 = 30 * 60;
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(2);
const DEBOUNCE_WINDOW: Duration = Duration::from_millis(160);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MonitorMode {
    Live,
    File(PathBuf),
    Demo,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonitorSnapshot {
    pub mode: MonitorMode,
    pub tasks: Result<Vec<Task>, String>,
    pub antigravity_connected: bool,
    pub chatgpt_connected: bool,
    pub updated_at_epoch: i64,
    pub updated_at_label: String,
}

impl MonitorSnapshot {
    pub fn content_eq(&self, other: &Self) -> bool {
        self.mode == other.mode
            && self.tasks == other.tasks
            && self.antigravity_connected == other.antigravity_connected
            && self.chatgpt_connected == other.chatgpt_connected
    }
}

pub enum MonitorCommand {
    Refresh,
    Stop,
}

pub struct MonitorHandle {
    pub rx: mpsc::Receiver<MonitorSnapshot>,
    cmd_tx: mpsc::Sender<MonitorCommand>,
    stop: Arc<AtomicBool>,
    #[cfg(windows)]
    stop_event: Arc<win_watch::StopEvent>,
}

impl MonitorHandle {
    pub fn request_refresh(&self) {
        let _ = self.cmd_tx.send(MonitorCommand::Refresh);
    }
}

impl Drop for MonitorHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.cmd_tx.send(MonitorCommand::Stop);
        #[cfg(windows)]
        self.stop_event.signal();
    }
}

pub fn start(mode: MonitorMode) -> (MonitorSnapshot, MonitorHandle) {
    let initial = collect_snapshot(&mode);
    let (snap_tx, snap_rx) = mpsc::channel();
    let (cmd_tx, cmd_rx) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    #[cfg(windows)]
    let stop_event = Arc::new(win_watch::StopEvent::new());

    if mode != MonitorMode::Demo {
        let watch_dirs = watch_targets(&mode);
        let (fs_tx, fs_rx) = mpsc::channel::<()>();

        #[cfg(windows)]
        {
            for (dir, recursive) in watch_dirs {
                if dir.is_dir() {
                    let tx = fs_tx.clone();
                    let stop_flag = Arc::clone(&stop);
                    let stop_ev = Arc::clone(&stop_event);
                    thread::Builder::new()
                        .name("orbit-fs-watch".into())
                        .spawn(move || {
                            win_watch::watch_directory(&dir, recursive, stop_flag, stop_ev, tx);
                        })
                        .ok();
                }
            }
        }
        #[cfg(not(windows))]
        let _ = (watch_dirs, fs_tx);

        let worker_mode = mode.clone();
        let worker_stop = Arc::clone(&stop);
        let mut last = initial.clone();

        thread::Builder::new()
            .name("orbit-monitor".into())
            .spawn(move || {
                let mut pending_fs = false;
                let mut last_fs_at = Instant::now();
                let mut last_poll = Instant::now();

                while !worker_stop.load(Ordering::Relaxed) {
                    let mut force_refresh = false;
                    match cmd_rx.recv_timeout(Duration::from_millis(80)) {
                        Ok(MonitorCommand::Refresh) => force_refresh = true,
                        Ok(MonitorCommand::Stop) => break,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                    }

                    while let Ok(()) = fs_rx.try_recv() {
                        pending_fs = true;
                        last_fs_at = Instant::now();
                    }

                    let fs_ready = pending_fs && last_fs_at.elapsed() >= DEBOUNCE_WINDOW;
                    let heartbeat_ready = last_poll.elapsed() >= HEARTBEAT_INTERVAL;

                    if force_refresh || fs_ready || heartbeat_ready {
                        pending_fs = false;
                        last_poll = Instant::now();
                        let next = collect_snapshot(&worker_mode);
                        if force_refresh || !next.content_eq(&last) {
                            last = next.clone();
                            if snap_tx.send(next).is_err() {
                                break;
                            }
                        }
                    }
                }
            })
            .ok();
    }

    let handle = MonitorHandle {
        rx: snap_rx,
        cmd_tx,
        stop,
        #[cfg(windows)]
        stop_event,
    };
    (initial, handle)
}

fn watch_targets(mode: &MonitorMode) -> Vec<(PathBuf, bool)> {
    match mode {
        MonitorMode::Live => {
            let Some(home) = user_home_dir() else {
                return Vec::new();
            };
            let agy = home.join(".gemini").join("antigravity");
            let codex = home.join(".codex");
            vec![
                (agy.clone(), false),
                (agy.join("annotations"), false),
                (agy.join("brain"), true),
                (codex.clone(), false),
                (codex.join("sqlite"), false),
                (codex.join("sessions"), true),
            ]
        }
        MonitorMode::File(path) => {
            let parent = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .map(Path::to_path_buf)
                .or_else(|| std::env::current_dir().ok());
            parent.into_iter().map(|p| (p, false)).collect()
        }
        MonitorMode::Demo => Vec::new(),
    }
}

pub fn collect_snapshot(mode: &MonitorMode) -> MonitorSnapshot {
    let now = now_epoch_secs();
    let updated_at_label = local_clock_hms();
    match mode {
        MonitorMode::Demo => {
            let tasks = task::parse(include_str!("../example.json")).map(|mut list| {
                let demo_spans: [(i64, Option<u64>, i64); 3] =
                    [(402, None, 12), (78, None, 4), (325, Some(325), 90)];
                for (i, item) in list.iter_mut().enumerate() {
                    if let Some(&(start_ago, fixed_dur, updated_ago)) = demo_spans.get(i) {
                        if item.started_at.is_none() {
                            item.started_at = Some(now.saturating_sub(start_ago));
                        }
                        if item.duration_secs.is_none() {
                            item.duration_secs = fixed_dur;
                        }
                        if item.updated_at.is_none() {
                            item.updated_at = Some(now.saturating_sub(updated_ago));
                        }
                    }
                }
                list
            });
            MonitorSnapshot {
                mode: mode.clone(),
                tasks,
                antigravity_connected: false,
                chatgpt_connected: false,
                updated_at_epoch: now,
                updated_at_label,
            }
        }
        MonitorMode::File(path) => {
            let tasks = std::fs::read_to_string(path)
                .map_err(|_| "读取失败，请检查文件路径和编码".to_owned())
                .and_then(|text| task::parse(&text));
            MonitorSnapshot {
                mode: mode.clone(),
                tasks,
                antigravity_connected: false,
                chatgpt_connected: false,
                updated_at_epoch: now,
                updated_at_label,
            }
        }
        MonitorMode::Live => {
            let Some(home) = user_home_dir() else {
                return MonitorSnapshot {
                    mode: MonitorMode::Live,
                    tasks: Err("无法定位当前用户目录".to_owned()),
                    antigravity_connected: false,
                    chatgpt_connected: false,
                    updated_at_epoch: now,
                    updated_at_label,
                };
            };

            let agy_root = home.join(".gemini").join("antigravity");
            let codex_root = home.join(".codex");

            let (agy_connected, mut tasks) = scan_antigravity(&agy_root, now);
            let (chatgpt_connected, chatgpt_tasks) = scan_chatgpt(&codex_root, now);
            tasks.extend(chatgpt_tasks);

            sort_tasks(&mut tasks);

            MonitorSnapshot {
                mode: MonitorMode::Live,
                tasks: Ok(tasks),
                antigravity_connected: agy_connected,
                chatgpt_connected,
                updated_at_epoch: now,
                updated_at_label,
            }
        }
    }
}

fn task_sort_time(task: &Task) -> Option<i64> {
    task.started_at.or(task.updated_at)
}

fn sort_tasks(tasks: &mut [Task]) {
    tasks.sort_by(|a, b| {
        a.status
            .sort_rank()
            .cmp(&b.status.sort_rank())
            .then_with(|| task_sort_time(b).cmp(&task_sort_time(a)))
            .then_with(|| a.title.cmp(&b.title))
            .then_with(|| a.id.cmp(&b.id))
    });
}

fn user_home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

pub fn now_epoch_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn local_clock_hms() -> String {
    #[cfg(windows)]
    {
        #[repr(C)]
        struct SystemTimeWin {
            year: u16,
            month: u16,
            day_of_week: u16,
            day: u16,
            hour: u16,
            minute: u16,
            second: u16,
            milliseconds: u16,
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetLocalTime(lp_system_time: *mut SystemTimeWin);
        }
        let mut st = SystemTimeWin {
            year: 0,
            month: 0,
            day_of_week: 0,
            day: 0,
            hour: 0,
            minute: 0,
            second: 0,
            milliseconds: 0,
        };
        unsafe { GetLocalTime(&mut st) };
        format!("{:02}:{:02}:{:02}", st.hour, st.minute, st.second)
    }
    #[cfg(not(windows))]
    {
        let secs = now_epoch_secs().rem_euclid(86_400);
        format!(
            "{:02}:{:02}:{:02}",
            secs / 3600,
            (secs % 3600) / 60,
            secs % 60
        )
    }
}

// ============================================================================
// Antigravity Real Task Monitor
// ============================================================================

struct AgySummaryRow {
    conversation_id: String,
    title: String,
    preview: String,
    status: String,
    not_fully_idle: i64,
    last_modified_time: String,
    last_user_input_time: String,
}

#[derive(Default)]
struct AgyAnnotation {
    title: Option<String>,
    archived: bool,
    last_user_view_secs: Option<i64>,
}

fn scan_antigravity(agy_root: &Path, now: i64) -> (bool, Vec<Task>) {
    let db_path = agy_root.join("conversation_summaries.db");
    let Ok(db) = SqliteDb::open_readonly(&db_path) else {
        return (false, Vec::new());
    };

    let rows = match db.query(
        "SELECT conversation_id, title, preview, status, not_fully_idle, \
                last_modified_time, COALESCE(last_user_input_time, '') \
         FROM conversation_summaries \
         WHERE parent_conversation_id = '' AND killed = 0 \
         ORDER BY last_modified_time DESC \
         LIMIT 50",
        |row| AgySummaryRow {
            conversation_id: row.text(0),
            title: row.text(1),
            preview: row.text(2),
            status: row.text(3),
            not_fully_idle: row.i64(4),
            last_modified_time: row.text(5),
            last_user_input_time: row.text(6),
        },
    ) {
        Ok(rows) => rows,
        Err(_) => return (true, Vec::new()),
    };

    let annotations_dir = agy_root.join("annotations");
    let brain_dir = agy_root.join("brain");
    let mut tasks = Vec::new();

    for row in rows {
        if row.conversation_id.trim().is_empty() {
            continue;
        }
        let ann = read_antigravity_annotation(
            &annotations_dir.join(format!("{}.pbtxt", row.conversation_id)),
        );
        if ann.archived {
            continue;
        }

        let db_updated_at = parse_rfc3339_to_epoch(&row.last_modified_time);
        let is_active = row.not_fully_idle != 0
            || matches!(
                row.status.as_str(),
                "CASCADE_RUN_STATUS_RUNNING"
                    | "CASCADE_RUN_STATUS_BUSY"
                    | "CASCADE_RUN_STATUS_CANCELING"
            );

        let transcript_path = brain_dir
            .join(&row.conversation_id)
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        let transcript_info = if is_active
            || db_updated_at.is_some_and(|lmt| now.saturating_sub(lmt) <= UNREAD_RECENCY_SECS)
        {
            inspect_antigravity_transcript(&transcript_path)
        } else {
            AgyTranscriptInfo::default()
        };

        let updated_at = match (db_updated_at, transcript_info.last_event_at) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };

        let classified = if is_active {
            if transcript_info.waiting {
                Some((Status::Waiting, Some("等待回复或确认".to_owned())))
            } else {
                Some((Status::Running, None))
            }
        } else if let Some(lmt) = updated_at {
            let is_recent = now.saturating_sub(lmt) <= UNREAD_RECENCY_SECS;
            let is_unread = match ann.last_user_view_secs {
                Some(view_secs) => lmt > view_secs + 2,
                None => now.saturating_sub(lmt) <= 86_400,
            };
            if is_recent && is_unread {
                Some((Status::Waiting, Some("已完成 · 待查看".to_owned())))
            } else {
                None
            }
        } else {
            None
        };

        let Some((status, detail)) = classified else {
            continue;
        };

        // Prefer the latest explicit USER_INPUT timestamp from transcript.jsonl (exact start of the
        // current message/turn), because conversation_summaries.db's last_user_input_time lags
        // behind while the new turn is still running.
        let started_at = transcript_info.turn_started_at.or_else(|| {
            parse_rfc3339_to_epoch(&row.last_user_input_time)
                .filter(|&ts| ts > 0 && updated_at.is_none_or(|u| ts <= u + 5))
        });

        let duration_secs = match status {
            Status::Running => None,
            Status::Waiting => {
                let end_ts = transcript_info.last_event_at.or(updated_at);
                started_at.and_then(|s| end_ts.filter(|&u| u >= s).map(|u| (u - s) as u64))
            }
        };

        let title = first_non_empty(&[
            row.title.as_str(),
            ann.title.as_deref().unwrap_or(""),
            row.preview.as_str(),
            "未命名会话",
        ]);

        tasks.push(Task {
            id: format!("antigravity:{}", row.conversation_id),
            source: Source::Antigravity,
            title: title.clone(),
            status,
            detail,
            started_at,
            duration_secs,
            updated_at,
            target: Some(TaskTarget::AntigravitySession {
                conversation_id: row.conversation_id,
                title,
            }),
        });
    }

    (true, tasks)
}

fn read_antigravity_annotation(path: &Path) -> AgyAnnotation {
    let Ok(text) = std::fs::read_to_string(path) else {
        return AgyAnnotation::default();
    };
    parse_antigravity_annotation(&text)
}

fn parse_antigravity_annotation(text: &str) -> AgyAnnotation {
    AgyAnnotation {
        archived: has_pbtxt_bool_true(text, "archived"),
        title: extract_pbtxt_string(text, "title"),
        last_user_view_secs: extract_pbtxt_timestamp_secs(text, "last_user_view_time"),
    }
}

fn has_pbtxt_bool_true(text: &str, field: &str) -> bool {
    let needle = format!("{field}:");
    let mut offset = 0;
    while let Some(pos) = text[offset..].find(&needle) {
        let abs = offset + pos;
        let boundary_ok = abs == 0
            || !text[..abs]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        if boundary_ok {
            let rest = text[abs + needle.len()..].trim_start();
            if rest.starts_with("true")
                && !rest[4..]
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                return true;
            }
        }
        offset = abs + needle.len();
    }
    false
}

fn extract_pbtxt_timestamp_secs(text: &str, field: &str) -> Option<i64> {
    let needle = format!("{field}:");
    let pos = text.find(&needle)?;
    let after = &text[pos + needle.len()..];
    let brace = after.find('{')?;
    let inside = &after[brace + 1..];
    let close = inside.find('}')?;
    let body = &inside[..close];
    let sec_pos = body.find("seconds:")?;
    let digits = body[sec_pos + "seconds:".len()..]
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '-')
        .collect::<String>();
    digits.parse::<i64>().ok()
}

fn extract_pbtxt_string(text: &str, field: &str) -> Option<String> {
    let needle = format!("{field}:");
    let pos = text.find(&needle)?;
    let rest = text[pos + needle.len()..].trim_start();
    if !rest.starts_with('"') {
        return None;
    }
    let bytes = rest.as_bytes();
    let mut out = Vec::new();
    let mut i = 1;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => return Some(String::from_utf8_lossy(&out).into_owned()),
            b'\\' if i + 1 < bytes.len() => {
                i += 1;
                match bytes[i] {
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'\\' => out.push(b'\\'),
                    b'"' => out.push(b'"'),
                    b'0'..=b'7' => {
                        let mut val = (bytes[i] - b'0') as u16;
                        for _ in 0..2 {
                            if i + 1 < bytes.len() && (b'0'..=b'7').contains(&bytes[i + 1]) {
                                i += 1;
                                val = val * 8 + (bytes[i] - b'0') as u16;
                            } else {
                                break;
                            }
                        }
                        out.push((val & 0xff) as u8);
                    }
                    other => out.push(other),
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    None
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct AgyTranscriptInfo {
    waiting: bool,
    turn_started_at: Option<i64>,
    last_event_at: Option<i64>,
}

fn inspect_antigravity_transcript(path: &Path) -> AgyTranscriptInfo {
    let Ok(meta) = std::fs::metadata(path) else {
        return AgyTranscriptInfo::default();
    };
    let file_len = meta.len();
    if file_len == 0 {
        return AgyTranscriptInfo::default();
    }

    let windows: [u64; 5] = [
        64 * 1024,
        256 * 1024,
        1024 * 1024,
        4 * 1024 * 1024,
        file_len,
    ];
    let mut best = AgyTranscriptInfo::default();
    for max_bytes in windows {
        let Some(tail) = read_file_tail(path, max_bytes) else {
            break;
        };
        best = parse_antigravity_transcript_tail(&tail);
        if best.turn_started_at.is_some() || max_bytes >= file_len {
            break;
        }
    }
    best
}

fn parse_antigravity_transcript_tail(tail: &str) -> AgyTranscriptInfo {
    let mut info = AgyTranscriptInfo::default();
    let mut last_val: Option<serde_json::Value> = None;

    for line in tail.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            continue;
        };
        let ts = val
            .get("created_at")
            .and_then(|v| v.as_str())
            .and_then(parse_rfc3339_to_epoch);
        if let Some(t) = ts {
            info.last_event_at = Some(info.last_event_at.map_or(t, |cur| cur.max(t)));
        }

        let is_user_input = val.get("type").and_then(|v| v.as_str()) == Some("USER_INPUT");
        if is_user_input {
            let source = val.get("source").and_then(|v| v.as_str());
            let content = val.get("content").and_then(|v| v.as_str()).unwrap_or("");
            let is_explicit = match source {
                Some("USER_EXPLICIT") => true,
                Some(_) => false,
                None => !content.contains("<SYSTEM_MESSAGE>"),
            };
            if is_explicit && let Some(t) = ts {
                info.turn_started_at = Some(t);
            }
        }
        last_val = Some(val);
    }

    if let Some(val) = last_val {
        if let Some(status) = val.get("status").and_then(|v| v.as_str()) {
            let upper = status.to_ascii_uppercase();
            if upper.contains("WAITING") || upper.contains("APPROVAL") {
                info.waiting = true;
            }
        }
        if val.get("type").and_then(|v| v.as_str()) == Some("PLANNER_RESPONSE")
            && let Some(calls) = val.get("tool_calls").and_then(|v| v.as_array())
            && calls
                .iter()
                .any(|c| c.get("name").and_then(|n| n.as_str()) == Some("ask_question"))
        {
            info.waiting = true;
        }
    }

    info
}

// ============================================================================
// ChatGPT / Codex Desktop Real Task Monitor
// ============================================================================

struct CatalogEntry {
    host_id: String,
    display_title: String,
    source_kind: String,
    source_updated_at: i64,
    chatgpt_async_status: Option<i64>,
    missing_candidate: i64,
    conversation_origin: Option<String>,
}

struct StateThreadRow {
    id: String,
    name: Option<String>,
    title: String,
    rollout_path: String,
    updated_at: i64,
    first_unread_turn: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RolloutState {
    Idle,
    Running,
    WaitingApproval,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RolloutInfo {
    state: RolloutState,
    turn_started_at: Option<i64>,
    last_event_at: Option<i64>,
}

impl Default for RolloutInfo {
    fn default() -> Self {
        Self {
            state: RolloutState::Idle,
            turn_started_at: None,
            last_event_at: None,
        }
    }
}

fn scan_chatgpt(codex_root: &Path, now: i64) -> (bool, Vec<Task>) {
    let codex_db_path = codex_root.join("sqlite").join("codex.db");
    let state_db_path = codex_root.join("state_5.sqlite");

    let mut connected = false;
    let mut catalog: HashMap<String, CatalogEntry> = HashMap::new();
    let mut active_turn_ids: HashMap<String, i64> = HashMap::new();
    let mut inbox_waiting: Vec<(String, String, i64)> = Vec::new();
    let mut automation_tasks: Vec<(String, String, Status, String, i64, i64)> = Vec::new();

    if let Ok(db) = SqliteDb::open_readonly(&codex_db_path) {
        connected = true;

        if let Ok(rows) = db.query(
            "SELECT thread_id, host_id, display_title, source_kind, \
                    source_updated_at, chatgpt_async_status, missing_candidate, conversation_origin \
             FROM local_thread_catalog \
             ORDER BY source_updated_at DESC \
             LIMIT 250",
            |row| {
                (
                    row.text(0),
                    CatalogEntry {
                        host_id: row.text(1),
                        display_title: row.text(2),
                        source_kind: row.text(3),
                        source_updated_at: normalize_unix_secs(
                            row.opt_f64(4).unwrap_or(0.0) as i64,
                        ),
                        chatgpt_async_status: row.opt_i64(5),
                        missing_candidate: row.i64(6),
                        conversation_origin: row.opt_text(7),
                    },
                )
            },
        ) {
            for (tid, entry) in rows {
                catalog.entry(tid).or_insert(entry);
            }
        }

        if let Ok(rows) = db.query(
            "SELECT thread_id, observed_at_ms FROM active_chat_turns",
            |row| (row.text(0), row.i64(1) / 1000),
        ) {
            for (tid, obs_secs) in rows {
                if now.saturating_sub(obs_secs) <= ACTIVE_TURN_FRESH_SECS {
                    active_turn_ids
                        .entry(tid)
                        .and_modify(|cur| *cur = (*cur).max(obs_secs))
                        .or_insert(obs_secs);
                }
            }
        }

        if let Ok(rows) = db.query(
            "SELECT thread_id, COALESCE(title, ''), created_at \
             FROM inbox_items \
             WHERE read_at IS NULL AND thread_id IS NOT NULL \
             ORDER BY created_at DESC LIMIT 20",
            |row| (row.text(0), row.text(1), normalize_unix_secs(row.i64(2))),
        ) {
            for (tid, title, created) in rows {
                if !tid.is_empty() && now.saturating_sub(created) <= UNREAD_RECENCY_SECS {
                    inbox_waiting.push((tid, title, created));
                }
            }
        }

        if let Ok(rows) = db.query(
            "SELECT thread_id, COALESCE(NULLIF(TRIM(thread_title), ''), inbox_title, ''), \
                    status, read_at, created_at, updated_at \
             FROM automation_runs \
             ORDER BY updated_at DESC LIMIT 20",
            |row| {
                (
                    row.text(0),
                    row.text(1),
                    row.text(2),
                    row.opt_i64(3),
                    normalize_unix_secs(row.i64(4)),
                    normalize_unix_secs(row.i64(5)),
                )
            },
        ) {
            for (tid, title, status_str, read_at, created, upd) in rows {
                let upper = status_str.to_ascii_uppercase();
                if matches!(upper.as_str(), "RUNNING" | "IN_PROGRESS" | "PENDING") {
                    automation_tasks.push((
                        tid,
                        title,
                        Status::Running,
                        "自动化运行中".to_owned(),
                        created,
                        upd,
                    ));
                } else if read_at.is_none() && now.saturating_sub(upd) <= UNREAD_RECENCY_SECS {
                    automation_tasks.push((
                        tid,
                        title,
                        Status::Waiting,
                        "自动化结果待查看".to_owned(),
                        created,
                        upd,
                    ));
                }
            }
        }
    }

    let mut tasks_by_id: HashMap<String, Task> = HashMap::new();
    let mut seen_state_threads: HashSet<String> = HashSet::new();

    if let Ok(db) = SqliteDb::open_readonly(&state_db_path) {
        connected = true;

        if let Ok(rows) = db.query(
            "SELECT t.id, t.name, t.title, t.rollout_path, t.updated_at, r.first_unread_turn \
             FROM threads t \
             LEFT JOIN thread_read_receipts r ON t.id = r.thread_id \
             WHERE t.archived = 0 \
               AND (t.thread_source IS NULL OR t.thread_source IN ('user', 'chatgpt_handoff')) \
             ORDER BY t.updated_at DESC \
             LIMIT 40",
            |row| StateThreadRow {
                id: row.text(0),
                name: row.opt_text(1),
                title: row.text(2),
                rollout_path: row.text(3),
                updated_at: normalize_unix_secs(row.i64(4)),
                first_unread_turn: row.opt_text(5),
            },
        ) {
            for (idx, row) in rows.into_iter().enumerate() {
                seen_state_threads.insert(row.id.clone());

                let mut status_detail: Option<(Status, Option<String>)> = None;
                let mut updated = row.updated_at;
                let mut rollout_info: Option<RolloutInfo> = None;

                if let Some(&obs_secs) = active_turn_ids.get(&row.id) {
                    updated = updated.max(obs_secs);
                    let info = inspect_codex_rollout(Path::new(&row.rollout_path));
                    rollout_info = Some(info);
                    status_detail = Some((Status::Running, None));
                } else if idx < 15 && now.saturating_sub(row.updated_at) <= 86_400 {
                    let rollout = Path::new(&row.rollout_path);
                    let mtime = file_mtime_secs(rollout).unwrap_or(row.updated_at);
                    let info = inspect_codex_rollout(rollout);
                    rollout_info = Some(info);
                    match info.state {
                        RolloutState::WaitingApproval
                            if now.saturating_sub(mtime) <= APPROVAL_ROLLOUT_FRESH_SECS =>
                        {
                            updated = updated.max(mtime);
                            status_detail =
                                Some((Status::Waiting, Some("等待审批或输入".to_owned())));
                        }
                        RolloutState::Running
                            if now.saturating_sub(mtime) <= RUNNING_ROLLOUT_FRESH_SECS =>
                        {
                            updated = updated.max(mtime);
                            status_detail = Some((Status::Running, None));
                        }
                        _ => {}
                    }
                }

                if status_detail.is_none()
                    && row.first_unread_turn.is_some()
                    && now.saturating_sub(row.updated_at) <= UNREAD_RECENCY_SECS
                {
                    if rollout_info.is_none() && idx < 25 {
                        rollout_info = Some(inspect_codex_rollout(Path::new(&row.rollout_path)));
                    }
                    status_detail = Some((Status::Waiting, Some("已完成 · 待查看".to_owned())));
                }

                if let Some((status, detail)) = status_detail {
                    let cat = catalog.get(&row.id);
                    let title = clean_chatgpt_title(
                        cat.map(|c| c.display_title.as_str()).unwrap_or(""),
                        row.name.as_deref().unwrap_or(""),
                        &row.title,
                    );
                    let target = build_chatgpt_target(&row.id, cat);
                    // Only use the current single turn's start timestamp — never fall back to the
                    // conversation's initial `created_at`.
                    let started_at = rollout_info.and_then(|i| i.turn_started_at).or_else(|| {
                        (status == Status::Running)
                            .then(|| active_turn_ids.get(&row.id).copied())
                            .flatten()
                    });
                    let duration_secs = match status {
                        Status::Running => None,
                        Status::Waiting => {
                            let end_ts = rollout_info
                                .and_then(|i| i.last_event_at)
                                .unwrap_or(updated);
                            started_at
                                .filter(|&s| end_ts >= s)
                                .map(|s| (end_ts - s) as u64)
                        }
                    };
                    tasks_by_id.insert(
                        row.id.clone(),
                        Task {
                            id: format!("chatgpt:{}", row.id),
                            source: Source::ChatGPT,
                            title,
                            status,
                            detail,
                            started_at,
                            duration_secs,
                            updated_at: Some(updated),
                            target: Some(target),
                        },
                    );
                }
            }
        }
    }

    // Active turns from codex.db that are not already in state_5.sqlite (e.g., cloud ChatGPT or remote-control).
    for (tid, obs_secs) in active_turn_ids {
        if tasks_by_id.contains_key(&tid) {
            continue;
        }
        let cat = catalog.get(&tid);
        let title = clean_chatgpt_title(
            cat.map(|c| c.display_title.as_str()).unwrap_or(""),
            "",
            "ChatGPT 进行中的会话",
        );
        let target = build_chatgpt_target(&tid, cat);
        tasks_by_id.insert(
            tid.clone(),
            Task {
                id: format!("chatgpt:{tid}"),
                source: Source::ChatGPT,
                title,
                status: Status::Running,
                detail: Some("对话生成中".to_owned()),
                started_at: Some(obs_secs),
                duration_secs: None,
                updated_at: Some(obs_secs),
                target: Some(target),
            },
        );
    }

    // Async ChatGPT cloud tasks in local_thread_catalog (chatgpt_async_status == 4).
    for (tid, cat) in &catalog {
        if tasks_by_id.contains_key(tid) {
            continue;
        }
        if cat.missing_candidate == 0
            && cat.chatgpt_async_status == Some(4)
            && cat.conversation_origin.as_deref() != Some("tpp")
        {
            let title = clean_chatgpt_title(&cat.display_title, "", "ChatGPT 异步任务");
            let target = build_chatgpt_target(tid, Some(cat));
            tasks_by_id.insert(
                tid.clone(),
                Task {
                    id: format!("chatgpt:{tid}"),
                    source: Source::ChatGPT,
                    title,
                    status: Status::Running,
                    detail: Some("云端异步执行".to_owned()),
                    started_at: None,
                    duration_secs: None,
                    updated_at: Some(cat.source_updated_at),
                    target: Some(target),
                },
            );
        }
    }

    // Automation runs and unread inbox items.
    for (tid, raw_title, status, detail, created, upd) in automation_tasks {
        if tasks_by_id.contains_key(&tid) {
            continue;
        }
        let cat = catalog.get(&tid);
        let title = clean_chatgpt_title(
            cat.map(|c| c.display_title.as_str()).unwrap_or(""),
            &raw_title,
            "自动化任务",
        );
        let target = build_chatgpt_target(&tid, cat);
        let started_at = (created > 0).then_some(created);
        let duration_secs = match status {
            Status::Running => None,
            Status::Waiting => started_at.filter(|&s| upd >= s).map(|s| (upd - s) as u64),
        };
        tasks_by_id.insert(
            tid.clone(),
            Task {
                id: format!("chatgpt:{tid}"),
                source: Source::ChatGPT,
                title,
                status,
                detail: Some(detail),
                started_at,
                duration_secs,
                updated_at: Some(upd),
                target: Some(target),
            },
        );
    }

    for (tid, raw_title, created) in inbox_waiting {
        if tasks_by_id.contains_key(&tid) {
            continue;
        }
        let cat = catalog.get(&tid);
        let title = clean_chatgpt_title(
            cat.map(|c| c.display_title.as_str()).unwrap_or(""),
            &raw_title,
            "待查看会话",
        );
        let target = build_chatgpt_target(&tid, cat);
        tasks_by_id.insert(
            tid.clone(),
            Task {
                id: format!("chatgpt:{tid}"),
                source: Source::ChatGPT,
                title,
                status: Status::Waiting,
                detail: Some("有未读通知".to_owned()),
                started_at: None,
                duration_secs: None,
                updated_at: Some(created),
                target: Some(target),
            },
        );
    }

    let _ = seen_state_threads;
    (connected, tasks_by_id.into_values().collect())
}

fn build_chatgpt_target(thread_id: &str, cat: Option<&CatalogEntry>) -> TaskTarget {
    let host_id = cat
        .map(|c| c.host_id.trim())
        .filter(|h| !h.is_empty() && *h != "local")
        .map(ToOwned::to_owned);
    let fallback_url = cat
        .filter(|c| c.source_kind == "chatgpt")
        .and_then(|_| Url::parse(&format!("https://chatgpt.com/c/{thread_id}")).ok());
    TaskTarget::ChatGptSession {
        thread_id: thread_id.to_owned(),
        host_id,
        fallback_url,
    }
}

fn inspect_codex_rollout(path: &Path) -> RolloutInfo {
    let Ok(meta) = std::fs::metadata(path) else {
        return RolloutInfo::default();
    };
    let file_len = meta.len();
    if file_len == 0 {
        return RolloutInfo::default();
    }

    // Progressively widen the tail window so long tool-heavy turns still locate the exact
    // current-turn `task_started` / `user_message` boundary without reading entire multi-MB files
    // on short turns.
    let windows: [u64; 6] = [
        64 * 1024,
        256 * 1024,
        1024 * 1024,
        4 * 1024 * 1024,
        16 * 1024 * 1024,
        file_len,
    ];
    let mut best = RolloutInfo::default();
    for max_bytes in windows {
        let Some(tail) = read_file_tail(path, max_bytes) else {
            break;
        };
        best = classify_codex_rollout_tail(&tail, max_bytes >= file_len);
        if best.turn_started_at.is_some() || max_bytes >= file_len {
            break;
        }
    }
    best
}

fn classify_codex_rollout_tail(tail: &str, reached_file_start: bool) -> RolloutInfo {
    let mut info = RolloutInfo::default();
    let mut explicit_turn_started_at: Option<i64> = None;
    let mut current_turn_id: Option<String> = None;
    let mut current_turn_first_ts: Option<i64> = None;
    let mut saw_earlier_turn = false;

    for line in tail.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            continue;
        };
        let ts = val
            .get("timestamp")
            .and_then(|v| v.as_str())
            .and_then(parse_rfc3339_to_epoch);
        if let Some(t) = ts {
            info.last_event_at = Some(info.last_event_at.map_or(t, |cur| cur.max(t)));
        }

        let top_type = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let payload = val.get("payload");
        let ptype = payload
            .and_then(|p| p.get("type"))
            .and_then(|v| v.as_str())
            .unwrap_or("");

        if let Some(tid) = payload
            .and_then(|p| p.get("turn_id").or_else(|| p.get("root_turn_id")))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            if current_turn_id.as_deref() != Some(tid) {
                if current_turn_id.is_some() {
                    saw_earlier_turn = true;
                }
                current_turn_id = Some(tid.to_owned());
                current_turn_first_ts = ts;
            } else if current_turn_first_ts.is_none() {
                current_turn_first_ts = ts;
            }
        }

        match top_type {
            "event_msg" => match ptype {
                "task_started" | "turn_started" | "user_message" => {
                    info.state = RolloutState::Running;
                    if let Some(t) = ts {
                        explicit_turn_started_at = Some(t);
                    }
                }
                "exec_approval_request"
                | "apply_patch_approval_request"
                | "request_user_input"
                | "elicitation_request" => {
                    info.state = RolloutState::WaitingApproval;
                }
                "task_complete" | "turn_aborted" => {
                    info.state = RolloutState::Idle;
                }
                _ => {}
            },
            "response_item" => match ptype {
                "message"
                    if payload.and_then(|p| p.get("role")).and_then(|v| v.as_str())
                        == Some("user") =>
                {
                    if let Some(t) = ts {
                        explicit_turn_started_at = Some(t);
                    }
                }
                "function_call" => {
                    let name = payload
                        .and_then(|p| p.get("name"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    if name == "request_user_input" {
                        info.state = RolloutState::WaitingApproval;
                    } else if info.state == RolloutState::Idle {
                        info.state = RolloutState::Running;
                    }
                }
                "function_call_output" if info.state == RolloutState::WaitingApproval => {
                    info.state = RolloutState::Running;
                }
                _ => {}
            },
            _ => {}
        }
    }

    info.turn_started_at = explicit_turn_started_at.or_else(|| {
        if saw_earlier_turn || reached_file_start {
            current_turn_first_ts
        } else {
            None
        }
    });
    info
}

fn clean_chatgpt_title(primary: &str, secondary: &str, fallback: &str) -> String {
    let raw = first_non_empty(&[primary, secondary, fallback]);
    let stripped = if let Some(idx) = raw.find("## My request:") {
        raw[idx + "## My request:".len()..].trim()
    } else {
        raw.as_str()
    };
    let single_line: String = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
    if single_line.is_empty() {
        "未命名会话".to_owned()
    } else {
        single_line
    }
}

fn first_non_empty(candidates: &[&str]) -> String {
    for candidate in candidates {
        let trimmed = candidate.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    "未命名会话".to_owned()
}

fn normalize_unix_secs(raw: i64) -> i64 {
    if raw > 10_000_000_000 {
        raw / 1000
    } else {
        raw
    }
}

fn file_mtime_secs(path: &Path) -> Option<i64> {
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    modified
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs() as i64)
}

fn read_file_tail(path: &Path, max_bytes: u64) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(max_bytes);
    if start > 0 {
        file.seek(SeekFrom::Start(start)).ok()?;
    }
    let mut buf = Vec::with_capacity((len - start) as usize);
    file.read_to_end(&mut buf).ok()?;
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if start > 0
        && let Some(pos) = text.find('\n')
    {
        text = text[pos + 1..].to_owned();
    }
    Some(text)
}

/// Parses RFC 3339 / SQLite UTC timestamps like `2027-01-01 04:46:59.8582192+00:00` or `...Z`.
pub fn parse_rfc3339_to_epoch(input: &str) -> Option<i64> {
    let s = input.trim();
    if s.len() < 19 {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: i64 = s.get(5..7)?.parse().ok()?;
    let day: i64 = s.get(8..10)?.parse().ok()?;
    let hour: i64 = s.get(11..13)?.parse().ok()?;
    let min: i64 = s.get(14..16)?.parse().ok()?;
    let sec: i64 = s.get(17..19)?.parse().ok()?;

    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&min)
        || !(0..=60).contains(&sec)
    {
        return None;
    }

    let rest = &s[19..];
    let rest = if let Some(after_dot) = rest.strip_prefix('.') {
        after_dot.trim_start_matches(|c: char| c.is_ascii_digit())
    } else {
        rest
    };

    let tz_offset_secs = if rest.is_empty() || rest == "Z" || rest == "z" {
        0
    } else if rest.len() >= 6 && (rest.starts_with('+') || rest.starts_with('-')) {
        let sign = if rest.starts_with('+') { 1 } else { -1 };
        let tz_h: i64 = rest.get(1..3)?.parse().ok()?;
        let tz_m: i64 = rest.get(4..6)?.parse().ok()?;
        sign * (tz_h * 3600 + tz_m * 60)
    } else {
        0
    };

    let days = days_from_civil(year, month, day);
    Some(days * 86_400 + hour * 3600 + min * 60 + sec - tz_offset_secs)
}

/// Howard Hinnant's algorithm: days since 1970-01-01.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = month;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

// ============================================================================
// Windows ReadDirectoryChangesW Real-Time Directory Watcher
// ============================================================================

#[cfg(windows)]
mod win_watch {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::Sender;

    type Handle = *mut c_void;
    const INVALID_HANDLE_VALUE: Handle = -1isize as Handle;

    const FILE_LIST_DIRECTORY: u32 = 0x0001;
    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    const FILE_SHARE_DELETE: u32 = 0x0000_0004;
    const OPEN_EXISTING: u32 = 3;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;

    const FILE_NOTIFY_CHANGE_FILE_NAME: u32 = 0x0000_0001;
    const FILE_NOTIFY_CHANGE_DIR_NAME: u32 = 0x0000_0002;
    const FILE_NOTIFY_CHANGE_SIZE: u32 = 0x0000_0008;
    const FILE_NOTIFY_CHANGE_LAST_WRITE: u32 = 0x0000_0010;

    const WAIT_OBJECT_0: u32 = 0x0000_0000;
    const INFINITE: u32 = 0xFFFF_FFFF;

    #[repr(C)]
    struct Overlapped {
        internal: usize,
        internal_high: usize,
        offset: u32,
        offset_high: u32,
        h_event: Handle,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateFileW(
            lp_file_name: *const u16,
            dw_desired_access: u32,
            dw_share_mode: u32,
            lp_security_attributes: *const c_void,
            dw_creation_disposition: u32,
            dw_flags_and_attributes: u32,
            h_template_file: Handle,
        ) -> Handle;
        fn CreateEventW(
            lp_event_attributes: *const c_void,
            b_manual_reset: i32,
            b_initial_state: i32,
            lp_name: *const u16,
        ) -> Handle;
        fn SetEvent(h_event: Handle) -> i32;
        fn ResetEvent(h_event: Handle) -> i32;
        fn CloseHandle(h_object: Handle) -> i32;
        fn CancelIoEx(h_file: Handle, lp_overlapped: *const Overlapped) -> i32;
        fn ReadDirectoryChangesW(
            h_directory: Handle,
            lp_buffer: *mut c_void,
            n_buffer_length: u32,
            b_watch_subtree: i32,
            dw_notify_filter: u32,
            lp_bytes_returned: *mut u32,
            lp_overlapped: *mut Overlapped,
            lp_completion_routine: *const c_void,
        ) -> i32;
        fn GetOverlappedResult(
            h_file: Handle,
            lp_overlapped: *const Overlapped,
            lp_number_of_bytes_transferred: *mut u32,
            b_wait: i32,
        ) -> i32;
        fn WaitForMultipleObjects(
            n_count: u32,
            lp_handles: *const Handle,
            b_wait_all: i32,
            dw_milliseconds: u32,
        ) -> u32;
    }

    pub struct StopEvent(Handle);

    // SAFETY: Win32 event handles are thread-safe kernel objects.
    unsafe impl Send for StopEvent {}
    unsafe impl Sync for StopEvent {}

    impl StopEvent {
        pub fn new() -> Self {
            Self(unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) })
        }

        pub fn signal(&self) {
            if !self.0.is_null() {
                unsafe { SetEvent(self.0) };
            }
        }

        fn raw(&self) -> Handle {
            self.0
        }
    }

    impl Drop for StopEvent {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CloseHandle(self.0) };
            }
        }
    }

    pub fn watch_directory(
        dir: &Path,
        recursive: bool,
        stop: Arc<AtomicBool>,
        stop_event: Arc<StopEvent>,
        tx: Sender<()>,
    ) {
        let mut wide: Vec<u16> = dir.as_os_str().encode_wide().collect();
        wide.push(0);

        let dir_handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                FILE_LIST_DIRECTORY,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                ptr::null_mut(),
            )
        };
        if dir_handle == INVALID_HANDLE_VALUE || dir_handle.is_null() {
            return;
        }

        let io_event = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
        if io_event.is_null() {
            unsafe { CloseHandle(dir_handle) };
            return;
        }

        let mut buf = vec![0u8; 16 * 1024];
        let filter = FILE_NOTIFY_CHANGE_FILE_NAME
            | FILE_NOTIFY_CHANGE_DIR_NAME
            | FILE_NOTIFY_CHANGE_SIZE
            | FILE_NOTIFY_CHANGE_LAST_WRITE;
        let stop_handle = stop_event.raw();

        while !stop.load(Ordering::Relaxed) {
            unsafe { ResetEvent(io_event) };
            let mut overlapped = Overlapped {
                internal: 0,
                internal_high: 0,
                offset: 0,
                offset_high: 0,
                h_event: io_event,
            };
            let ok = unsafe {
                ReadDirectoryChangesW(
                    dir_handle,
                    buf.as_mut_ptr().cast(),
                    buf.len() as u32,
                    i32::from(recursive),
                    filter,
                    ptr::null_mut(),
                    &mut overlapped,
                    ptr::null(),
                )
            };
            if ok == 0 {
                break;
            }

            let handles = [io_event, stop_handle];
            let count = if stop_handle.is_null() { 1 } else { 2 };
            let wait = unsafe { WaitForMultipleObjects(count, handles.as_ptr(), 0, INFINITE) };
            if wait == WAIT_OBJECT_0 {
                let mut bytes = 0u32;
                let res = unsafe { GetOverlappedResult(dir_handle, &overlapped, &mut bytes, 0) };
                if res != 0 && tx.send(()).is_err() {
                    break;
                }
            } else {
                unsafe { CancelIoEx(dir_handle, &overlapped) };
                break;
            }
        }

        unsafe {
            CloseHandle(io_event);
            CloseHandle(dir_handle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rfc3339_timestamps() {
        assert_eq!(parse_rfc3339_to_epoch("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_rfc3339_to_epoch("2027-01-01 04:46:59.8582192+00:00"),
            Some(1_798_778_819)
        );
        assert_eq!(
            parse_rfc3339_to_epoch("2027-01-01T12:46:59+08:00"),
            Some(1_798_778_819)
        );
    }

    #[test]
    fn parses_antigravity_annotation_pbtxt() {
        let txt = r#"title:"Real-Time Task Monitoring"  archived:false  last_user_view_time:{seconds:1798778820  nanos:751000000}"#;
        let ann = parse_antigravity_annotation(txt);
        assert_eq!(ann.title.as_deref(), Some("Real-Time Task Monitoring"));
        assert!(!ann.archived);
        assert_eq!(ann.last_user_view_secs, Some(1_798_778_820));

        let archived_txt = r#"title:"\345\274\200\345\217\221" archived:true"#;
        let ann2 = parse_antigravity_annotation(archived_txt);
        assert_eq!(ann2.title.as_deref(), Some("开发"));
        assert!(ann2.archived);
    }

    #[test]
    fn classifies_codex_rollout_states() {
        let running = r#"
{"timestamp":"2027-01-01T04:00:00Z","type":"event_msg","payload":{"type":"task_complete"}}
{"timestamp":"2027-01-01T04:05:00Z","type":"event_msg","payload":{"type":"task_started"}}
{"timestamp":"2027-01-01T04:06:30Z","type":"event_msg","payload":{"type":"token_count"}}
"#;
        let info = classify_codex_rollout_tail(running, true);
        assert_eq!(info.state, RolloutState::Running);
        assert_eq!(
            info.turn_started_at,
            parse_rfc3339_to_epoch("2027-01-01T04:05:00Z")
        );
        assert_eq!(
            info.last_event_at,
            parse_rfc3339_to_epoch("2027-01-01T04:06:30Z")
        );

        let waiting = r#"
{"type":"event_msg","payload":{"type":"task_started"}}
{"type":"event_msg","payload":{"type":"exec_approval_request"}}
"#;
        assert_eq!(
            classify_codex_rollout_tail(waiting, true).state,
            RolloutState::WaitingApproval
        );

        let idle = r#"
{"type":"event_msg","payload":{"type":"task_started"}}
{"type":"event_msg","payload":{"type":"task_complete"}}
"#;
        assert_eq!(
            classify_codex_rollout_tail(idle, true).state,
            RolloutState::Idle
        );

        // Multi-turn rollout: turn_id fallback uses the latest turn's start, not an earlier turn.
        let multi_turn = r#"
{"timestamp":"2027-01-01T01:00:00Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-1"}}
{"timestamp":"2027-01-01T05:10:00Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-2"}}
{"timestamp":"2027-01-01T05:11:45Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-2"}}
"#;
        let multi = classify_codex_rollout_tail(multi_turn, false);
        assert_eq!(multi.state, RolloutState::Idle);
        assert_eq!(
            multi.turn_started_at,
            parse_rfc3339_to_epoch("2027-01-01T05:10:00Z")
        );
        assert_eq!(
            multi.last_event_at,
            parse_rfc3339_to_epoch("2027-01-01T05:11:45Z")
        );
    }

    #[test]
    fn extracts_antigravity_latest_explicit_turn_duration() {
        let transcript = r#"
{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2027-01-01T05:00:00Z","content":"first msg"}
{"step_index":50,"source":"MODEL","type":"PLANNER_RESPONSE","created_at":"2027-01-01T05:05:00Z"}
{"step_index":80,"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2027-01-01T10:30:00Z","content":"second msg"}
{"step_index":81,"source":"SYSTEM","type":"USER_INPUT","created_at":"2027-01-01T10:30:20Z","content":"<SYSTEM_MESSAGE>task done</SYSTEM_MESSAGE>"}
{"step_index":82,"source":"MODEL","type":"PLANNER_RESPONSE","created_at":"2027-01-01T10:31:15Z"}
"#;
        let info = parse_antigravity_transcript_tail(transcript);
        assert!(!info.waiting);
        assert_eq!(
            info.turn_started_at,
            parse_rfc3339_to_epoch("2027-01-01T10:30:00Z")
        );
        assert_eq!(
            info.last_event_at,
            parse_rfc3339_to_epoch("2027-01-01T10:31:15Z")
        );
    }

    #[test]
    fn cleans_chatgpt_prompt_titles() {
        let messy = "# Files mentioned by the user:\n\n## My request:\n修复图标\n保存逻辑";
        assert_eq!(clean_chatgpt_title("", "", messy), "修复图标 保存逻辑");
        assert_eq!(clean_chatgpt_title("自定义标题", "", messy), "自定义标题");
    }

    #[test]
    fn watches_local_file_changes_in_realtime() {
        let dir = std::env::temp_dir().join(format!("orbit_watch_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join("tasks.json");
        std::fs::write(
            &file,
            r#"[{"source":"ChatGPT","title":"初始任务","status":"running"}]"#,
        )
        .unwrap();

        let (initial, handle) = start(MonitorMode::File(file.clone()));
        assert_eq!(initial.tasks.as_ref().unwrap().len(), 1);
        assert_eq!(initial.tasks.as_ref().unwrap()[0].status, Status::Running);

        std::thread::sleep(Duration::from_millis(120));
        std::fs::write(
            &file,
            r#"[{"source":"ChatGPT","title":"初始任务","status":"waiting"}]"#,
        )
        .unwrap();

        let updated = handle
            .rx
            .recv_timeout(Duration::from_secs(3))
            .expect("should receive realtime update after file modification");
        assert_eq!(updated.tasks.as_ref().unwrap()[0].status, Status::Waiting);

        drop(handle);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sorts_tasks_by_status_then_turn_start_time() {
        let make = |id: &str,
                    title: &str,
                    status: Status,
                    started_at: Option<i64>,
                    updated_at: Option<i64>| Task {
            id: id.into(),
            source: Source::Antigravity,
            title: title.into(),
            status,
            detail: None,
            started_at,
            duration_secs: None,
            updated_at,
            target: None,
        };

        let mut tasks = vec![
            make("w-old", "等待旧", Status::Waiting, Some(100), Some(999)),
            make("r-old", "进行旧", Status::Running, Some(200), Some(999)),
            make("r-tie-b", "同秒 B", Status::Running, Some(300), Some(800)),
            make("r-tie-a", "同秒 A", Status::Running, Some(300), Some(305)),
            make("r-new", "进行新", Status::Running, Some(400), Some(401)),
            make(
                "w-fallback",
                "等待无开始时间",
                Status::Waiting,
                None,
                Some(250),
            ),
            make("w-new", "等待新", Status::Waiting, Some(300), Some(301)),
            make("r-tie-a2", "同秒 A", Status::Running, Some(300), Some(999)),
        ];

        sort_tasks(&mut tasks);
        let ids: Vec<&str> = tasks.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "r-new",
                "r-tie-a",
                "r-tie-a2",
                "r-tie-b",
                "r-old",
                "w-new",
                "w-fallback",
                "w-old",
            ]
        );
    }

    #[cfg(windows)]
    #[test]
    fn live_snapshot_succeeds_without_panicking() {
        let snap = collect_snapshot(&MonitorMode::Live);
        assert!(snap.tasks.is_ok(), "live snapshot should succeed");
    }
}
