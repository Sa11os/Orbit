use serde::Deserialize;
use url::Url;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
pub enum Source {
    ChatGPT,
    Antigravity,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Self::ChatGPT => "ChatGPT",
            Self::Antigravity => "Antigravity",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Running,
    Waiting,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Self::Running => "进行中",
            Self::Waiting => "待确认",
        }
    }

    pub fn sort_rank(self) -> u8 {
        match self {
            Self::Running => 0,
            Self::Waiting => 1,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TaskTarget {
    Url(Url),
    ChatGptSession {
        thread_id: String,
        host_id: Option<String>,
        fallback_url: Option<Url>,
    },
    AntigravitySession {
        conversation_id: String,
        title: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Task {
    pub id: String,
    pub source: Source,
    pub title: String,
    pub status: Status,
    pub detail: Option<String>,
    pub started_at: Option<i64>,
    pub duration_secs: Option<u64>,
    pub updated_at: Option<i64>,
    pub target: Option<TaskTarget>,
}

impl Task {
    /// Returns the task's usage/elapsed duration in seconds.
    /// Running tasks tick live from `started_at`; waiting tasks report their recorded or elapsed span.
    pub fn usage_duration_secs(&self, now_epoch: i64) -> Option<u64> {
        match self.status {
            Status::Running => self
                .started_at
                .map(|s| now_epoch.saturating_sub(s).max(0) as u64)
                .or(self.duration_secs),
            Status::Waiting => {
                self.duration_secs
                    .or_else(|| match (self.started_at, self.updated_at) {
                        (Some(s), Some(u)) if u >= s => Some((u - s) as u64),
                        (Some(s), None) => Some(now_epoch.saturating_sub(s).max(0) as u64),
                        _ => None,
                    })
            }
        }
    }

    #[cfg(test)]
    pub fn url(&self) -> Option<&Url> {
        match self.target.as_ref() {
            Some(TaskTarget::Url(url)) => Some(url),
            _ => None,
        }
    }
}

#[derive(Deserialize)]
struct RawTask {
    source: Source,
    title: String,
    status: Status,
    #[serde(default)]
    url: Option<Url>,
    #[serde(default)]
    detail: Option<String>,
    #[serde(default)]
    started_at: Option<i64>,
    #[serde(default)]
    duration_secs: Option<u64>,
    #[serde(default)]
    conversation_id: Option<String>,
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default)]
    host_id: Option<String>,
}

fn validate_url(link: &Url) -> bool {
    match link.scheme() {
        "https" => link.username().is_empty() && link.password().is_none(),
        "antigravity" | "codex" => link.username().is_empty() && link.password().is_none(),
        _ => false,
    }
}

pub fn parse(text: &str) -> Result<Vec<Task>, String> {
    let raw_tasks: Vec<RawTask> = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|e| format!("请检查 JSON 第 {} 行", e.line()))?;
    let mut tasks = Vec::with_capacity(raw_tasks.len());
    for (i, raw) in raw_tasks.into_iter().enumerate() {
        let title = raw.title.trim().to_owned();
        if title.is_empty() {
            return Err(format!("请填写第 {} 项的标题", i + 1));
        }
        if let Some(link) = &raw.url
            && !validate_url(link)
        {
            return Err(format!(
                "第 {} 项需要有效的 HTTPS 或原生应用会话链接",
                i + 1
            ));
        }

        let target = if let Some(link) = raw.url {
            Some(TaskTarget::Url(link))
        } else if let Some(thread_id) = raw
            .thread_id
            .or_else(|| {
                (raw.source == Source::ChatGPT)
                    .then_some(raw.conversation_id.clone())
                    .flatten()
            })
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
        {
            Some(TaskTarget::ChatGptSession {
                thread_id,
                host_id: raw
                    .host_id
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty()),
                fallback_url: None,
            })
        } else {
            raw.conversation_id
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .map(|conversation_id| TaskTarget::AntigravitySession {
                    conversation_id,
                    title: title.clone(),
                })
        };

        let id = match &target {
            Some(TaskTarget::ChatGptSession { thread_id, .. }) => format!("chatgpt:{thread_id}"),
            Some(TaskTarget::AntigravitySession {
                conversation_id, ..
            }) => format!("antigravity:{conversation_id}"),
            _ => format!("file:{i}:{title}"),
        };

        tasks.push(Task {
            id,
            source: raw.source,
            title,
            status: raw.status,
            detail: raw
                .detail
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty()),
            started_at: raw.started_at,
            duration_secs: raw.duration_secs,
            updated_at: None,
            target,
        });
    }
    Ok(tasks)
}

pub fn format_duration(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}秒")
    } else if secs < 3600 {
        format!("{}分{:02}秒", secs / 60, secs % 60)
    } else if secs < 86_400 {
        format!("{}小时{:02}分", secs / 3600, (secs % 3600) / 60)
    } else {
        format!("{}天{}小时", secs / 86_400, (secs % 86_400) / 3600)
    }
}

pub fn format_relative_time(updated_at: i64, now_epoch: i64) -> String {
    let delta = now_epoch.saturating_sub(updated_at);
    if delta < 45 {
        "刚刚".to_owned()
    } else if delta < 3600 {
        format!("{} 分钟前", (delta / 60).max(1))
    } else if delta < 86_400 {
        format!("{} 小时前", delta / 3600)
    } else {
        format!("{} 天前", delta / 86_400)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demo_is_offline() {
        let tasks = parse(include_str!("../example.json")).unwrap();
        assert_eq!(
            tasks.iter().filter(|t| t.status == Status::Running).count(),
            2
        );
        assert!(tasks.iter().all(|t| t.url().is_none()));
    }

    #[test]
    fn preserves_conversation_link() {
        let input = r#"[{"source":"ChatGPT","title":"Review","status":"waiting","url":"https://example.org/c/123?view=1#msg"}]"#;
        let tasks = parse(input).unwrap();
        assert_eq!(
            tasks[0].url().unwrap().as_str(),
            "https://example.org/c/123?view=1#msg"
        );
        assert!(parse(&input.replace("https://example.org", "file:///tmp")).is_err());
        assert!(parse(&input.replace("Review", " ")).is_err());
    }

    #[test]
    fn supports_native_session_links_and_ids() {
        let input = r#"[
            {"source":"ChatGPT","title":"本地线程","status":"running","url":"codex://threads/01a2cf7c"},
            {"source":"Antigravity","title":"实时监控","status":"waiting","conversation_id":"1a3ffb31-89b4"}
        ]"#;
        let tasks = parse(input).unwrap();
        assert_eq!(tasks[0].url().unwrap().as_str(), "codex://threads/01a2cf7c");
        assert_eq!(
            tasks[1].target,
            Some(TaskTarget::AntigravitySession {
                conversation_id: "1a3ffb31-89b4".to_owned(),
                title: "实时监控".to_owned(),
            })
        );
    }

    #[test]
    fn formats_relative_time_labels() {
        assert_eq!(format_relative_time(1000, 1020), "刚刚");
        assert_eq!(format_relative_time(1000, 1180), "3 分钟前");
        assert_eq!(format_relative_time(1000, 8200), "2 小时前");
        assert_eq!(format_relative_time(1000, 200_000), "2 天前");
    }

    #[test]
    fn formats_task_usage_durations() {
        assert_eq!(format_duration(0), "0秒");
        assert_eq!(format_duration(42), "42秒");
        assert_eq!(format_duration(65), "1分05秒");
        assert_eq!(format_duration(3_720), "1小时02分");
        assert_eq!(format_duration(90_000), "1天1小时");
    }

    #[test]
    fn computes_usage_duration_for_running_and_waiting_tasks() {
        let running = Task {
            id: "1".into(),
            source: Source::Antigravity,
            title: "Build".into(),
            status: Status::Running,
            detail: None,
            started_at: Some(1000),
            duration_secs: None,
            updated_at: Some(1020),
            target: None,
        };
        assert_eq!(running.usage_duration_secs(1185), Some(185));

        let waiting = Task {
            id: "2".into(),
            source: Source::ChatGPT,
            title: "Review".into(),
            status: Status::Waiting,
            detail: None,
            started_at: Some(1000),
            duration_secs: None,
            updated_at: Some(1240),
            target: None,
        };
        assert_eq!(waiting.usage_duration_secs(2000), Some(240));
    }
}
