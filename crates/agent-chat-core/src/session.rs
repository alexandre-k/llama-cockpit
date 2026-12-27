//! UI-independent chat session persistence, Markdown log recovery, and date-bucket grouping.

use crate::markdown::format_chat_markdown_lines;
use crate::text::truncate_display;
use chrono::{Local, NaiveDate, NaiveDateTime};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ChatRole {
    User,
    Reasoning,
    Assistant,
    Notice,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub content: String,
}

/// Append a chat message to `<home>/chats/chat_YYYYMMDD_HHMMSS.md` for easy grepping.
pub fn append_chat_history_markdown(
    home_dir: &Path,
    path_opt: &mut Option<PathBuf>,
    speaker: &str,
    content: &str,
) {
    let dir = home_dir.join("chats");
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let path = path_opt.get_or_insert_with(|| {
        dir.join(format!("chat_{}.md", Local::now().format("%Y%m%d_%H%M%S")))
    });
    let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) else {
        return;
    };
    let ts = Local::now().format("%Y-%m-%d %H:%M:%S");
    let _ = writeln!(file, "## [{ts}] {speaker}");
    for line in format_chat_markdown_lines(content) {
        let _ = writeln!(file, "{line}");
    }
    let _ = writeln!(file);
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedChatSession<M = Value> {
    pub model: String,
    pub log_path: PathBuf,
    pub scroll_from_bottom: usize,
    pub history: Vec<ChatMessage>,
    pub api_messages: Vec<Value>,
    pub updated_at: String,
    #[serde(flatten)]
    pub extra: M,
}

impl<M> SavedChatSession<M> {
    pub fn preview(&self) -> String {
        let first_user = self
            .history
            .iter()
            .find(|m| matches!(m.role, ChatRole::User))
            .map(|m| m.content.replace('\n', " "))
            .unwrap_or_else(|| "(empty)".to_string());
        let model_lbl = if self.model.is_empty() {
            "default".to_string()
        } else {
            self.model.clone()
        };
        format!(
            "[{}] {} ({} msgs) — {}",
            self.updated_at,
            model_lbl,
            self.history.len(),
            truncate_display(&first_user, 48)
        )
    }
}

/// Persist a `SavedChatSession` snapshot as JSON alongside its Markdown log.
pub fn save_chat_session_snapshot<M: Serialize>(home_dir: &Path, snap: &SavedChatSession<M>) {
    if snap.history.is_empty() {
        return;
    }
    let dir = home_dir.join("chats");
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let json_path = snap.log_path.with_extension("json");
    if let Ok(raw) = serde_json::to_string_pretty(snap) {
        let _ = fs::write(&json_path, raw);
    }
}

pub fn parse_chat_markdown_session<M: Default>(md_path: &Path) -> Option<SavedChatSession<M>> {
    let raw = fs::read_to_string(md_path).ok()?;
    let mut history = Vec::new();
    let mut api_messages = Vec::new();
    let mut last_ts = String::new();
    let mut last_model = String::new();
    let mut cur_speaker: Option<String> = None;
    let mut cur_body = String::new();

    let flush = |speaker_opt: &mut Option<String>,
                 body: &mut String,
                 history: &mut Vec<ChatMessage>,
                 api_messages: &mut Vec<Value>,
                 last_model: &mut String| {
        let Some(speaker) = speaker_opt.take() else {
            return;
        };
        let content = body.trim().to_string();
        body.clear();
        if content.is_empty() {
            return;
        }
        if speaker == "you" {
            history.push(ChatMessage {
                role: ChatRole::User,
                content: content.clone(),
            });
            api_messages.push(json!({"role": "user", "content": content}));
        } else {
            if !speaker.starts_with("doctor") {
                *last_model = speaker;
            }
            history.push(ChatMessage {
                role: ChatRole::Assistant,
                content: content.clone(),
            });
            api_messages.push(json!({"role": "assistant", "content": content}));
        }
    };

    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("## [") {
            if let Some(close) = rest.find(']') {
                flush(
                    &mut cur_speaker,
                    &mut cur_body,
                    &mut history,
                    &mut api_messages,
                    &mut last_model,
                );
                let ts = rest[..close].trim();
                if ts.len() >= 16 {
                    last_ts = ts[..16].to_string();
                } else if !ts.is_empty() {
                    last_ts = ts.to_string();
                }
                cur_speaker = Some(rest[close + 1..].trim().to_string());
                continue;
            }
        }
        if cur_speaker.is_some() {
            if !cur_body.is_empty() {
                cur_body.push('\n');
            }
            cur_body.push_str(line);
        }
    }
    flush(
        &mut cur_speaker,
        &mut cur_body,
        &mut history,
        &mut api_messages,
        &mut last_model,
    );

    if history.is_empty() {
        return None;
    }

    Some(SavedChatSession {
        model: last_model,
        log_path: md_path.to_path_buf(),
        scroll_from_bottom: 0,
        history,
        api_messages,
        updated_at: if last_ts.is_empty() {
            md_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("saved")
                .to_string()
        } else {
            last_ts
        },
        extra: M::default(),
    })
}

pub fn list_saved_chat_sessions<M: DeserializeOwned + Default>(
    home_dir: &Path,
) -> Vec<SavedChatSession<M>> {
    let dir = home_dir.join("chats");
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut by_stem: std::collections::BTreeMap<String, (Option<PathBuf>, Option<PathBuf>)> =
        std::collections::BTreeMap::new();
    for p in entries.flatten().map(|e| e.path()) {
        let Some(stem) = p
            .file_stem()
            .and_then(|s| s.to_str())
            .map(|s| s.to_string())
        else {
            continue;
        };
        match p.extension().and_then(|s| s.to_str()) {
            Some("json") => {
                by_stem.entry(stem).or_default().0 = Some(p);
            }
            Some("md") => {
                by_stem.entry(stem).or_default().1 = Some(p);
            }
            _ => {}
        }
    }

    let mut out = Vec::new();
    // Filename format `chat_YYYYMMDD_HHMMSS` sorts chronologically; iterate in reverse for newest first.
    for (_, (json_opt, md_opt)) in by_stem.into_iter().rev().take(40) {
        if let Some(jp) = json_opt {
            if let Ok(raw) = fs::read_to_string(&jp) {
                if let Ok(s) = serde_json::from_str::<SavedChatSession<M>>(&raw) {
                    out.push(s);
                    continue;
                }
            }
        }
        if let Some(mp) = md_opt {
            if let Some(s) = parse_chat_markdown_session(&mp) {
                out.push(s);
            }
        }
    }
    out
}

pub fn load_latest_chat_session<M: DeserializeOwned + Default>(
    home_dir: &Path,
) -> Option<SavedChatSession<M>> {
    list_saved_chat_sessions(home_dir).into_iter().next()
}

/// Date bucket for session history sidebars (mirrors `page-side-agent` `history.js` `groupChats`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionBucket {
    Today,
    Yesterday,
    Previous7Days,
    Older,
}

impl SessionBucket {
    pub fn label(self) -> &'static str {
        match self {
            SessionBucket::Today => "Today",
            SessionBucket::Yesterday => "Yesterday",
            SessionBucket::Previous7Days => "Previous 7 days",
            SessionBucket::Older => "Older",
        }
    }
}

/// A non-empty date bucket of saved chat sessions.
#[derive(Debug, Clone)]
pub struct SessionGroup<'a, M> {
    pub bucket: SessionBucket,
    pub items: Vec<&'a SavedChatSession<M>>,
}

fn parse_session_date(updated_at: &str) -> Option<NaiveDate> {
    NaiveDateTime::parse_from_str(updated_at.trim(), "%Y-%m-%d %H:%M")
        .or_else(|_| NaiveDateTime::parse_from_str(updated_at.trim(), "%Y-%m-%d %H:%M:%S"))
        .map(|dt| dt.date())
        .ok()
        .or_else(|| NaiveDate::parse_from_str(updated_at.trim(), "%Y-%m-%d").ok())
}

/// Group saved sessions into `Today`, `Yesterday`, `Previous 7 days`, and `Older`.
pub fn group_sessions_by_date<'a, M>(
    sessions: &'a [SavedChatSession<M>],
    today: NaiveDate,
) -> Vec<SessionGroup<'a, M>> {
    let mut today_items = Vec::new();
    let mut yesterday_items = Vec::new();
    let mut week_items = Vec::new();
    let mut older_items = Vec::new();

    for s in sessions {
        match parse_session_date(&s.updated_at) {
            Some(d) if d >= today => today_items.push(s),
            Some(d) if (today - d).num_days() == 1 => yesterday_items.push(s),
            Some(d) if (today - d).num_days() <= 7 => week_items.push(s),
            _ => older_items.push(s),
        }
    }

    let mut groups = Vec::new();
    for (bucket, items) in [
        (SessionBucket::Today, today_items),
        (SessionBucket::Yesterday, yesterday_items),
        (SessionBucket::Previous7Days, week_items),
        (SessionBucket::Older, older_items),
    ] {
        if !items.is_empty() {
            groups.push(SessionGroup { bucket, items });
        }
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_and_list_markdown_chat_history_utf8() {
        let dir = std::env::temp_dir().join(format!("agent_chat_core_hist_{}", std::process::id()));
        let chats = dir.join("chats");
        let _ = fs::create_dir_all(&chats);
        let md_path = chats.join("chat_20261226_154537.md");
        let content = "## [2026-12-26 15:45:37] you\n@doctor 頭痛に効く漢方は？\n\n## [2026-12-26 15:45:50] shizhengpt-7b-llm.i1-q4_k_m\n葛根湯（かっこんとう）などが知られています。\n";
        fs::write(&md_path, content).unwrap();

        let sessions: Vec<SavedChatSession> = list_saved_chat_sessions(&dir);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].model, "shizhengpt-7b-llm.i1-q4_k_m");
        assert_eq!(sessions[0].history.len(), 2);
        assert!(sessions[0].history[1].content.contains("葛根湯"));
        assert!(sessions[0].preview().contains("頭痛"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_group_sessions_by_date() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 27).unwrap();
        let mk = |ts: &str| SavedChatSession {
            model: "m".into(),
            log_path: PathBuf::from("chat.md"),
            scroll_from_bottom: 0,
            history: vec![],
            api_messages: vec![],
            updated_at: ts.into(),
            extra: Value::Null,
        };
        let sessions = vec![
            mk("2026-12-27 09:00"),
            mk("2026-12-26 18:00"),
            mk("2026-12-22 10:00"),
            mk("2026-11-01 10:00"),
        ];
        let groups = group_sessions_by_date(&sessions, today);
        assert_eq!(groups.len(), 4);
        assert_eq!(groups[0].bucket, SessionBucket::Today);
        assert_eq!(groups[1].bucket, SessionBucket::Yesterday);
        assert_eq!(groups[2].bucket, SessionBucket::Previous7Days);
        assert_eq!(groups[3].bucket, SessionBucket::Older);
    }
}
