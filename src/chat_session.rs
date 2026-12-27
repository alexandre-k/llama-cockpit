//! UI-independent chat session persistence and Markdown export/import.

use crate::mercari::MercariProductCard;
use crate::text::{truncate_display, wrap_text};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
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

/// Format text nicely for human reading & `grep`: wrap prose at 88 cols while keeping URLs intact.
pub fn format_chat_markdown_lines(content: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw_line in content.lines() {
        let trimmed = raw_line.trim_end();
        if trimmed.is_empty() {
            out.push(String::new());
        } else if trimmed.contains("http://") || trimmed.contains("https://") {
            out.push(trimmed.to_string());
        } else {
            for wrapped in wrap_text(trimmed, 88) {
                out.push(wrapped);
            }
        }
    }
    out
}

/// Append a chat message to `~/llm/chats/chat_YYYYMMDD_HHMMSS.md` for easy grepping.
pub fn append_chat_history_markdown(
    llm_home: &Path,
    path_opt: &mut Option<PathBuf>,
    speaker: &str,
    content: &str,
) {
    let dir = llm_home.join("chats");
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
pub struct SavedChatSession {
    pub model: String,
    pub log_path: PathBuf,
    pub scroll_from_bottom: usize,
    pub history: Vec<ChatMessage>,
    pub api_messages: Vec<Value>,
    pub updated_at: String,
    #[serde(default)]
    pub mercari_cards: Vec<MercariProductCard>,
}

impl SavedChatSession {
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
pub fn save_chat_session_snapshot(llm_home: &Path, snap: &SavedChatSession) {
    if snap.history.is_empty() {
        return;
    }
    let dir = llm_home.join("chats");
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let json_path = snap.log_path.with_extension("json");
    if let Ok(raw) = serde_json::to_string_pretty(snap) {
        let _ = fs::write(&json_path, raw);
    }
}

/// Render a conversation (including reasoning details, notices, and Mercari cards) as Markdown.
pub fn render_chat_markdown_from_messages(
    model: &str,
    history: &[ChatMessage],
    mercari_cards: &[MercariProductCard],
) -> String {
    let mut out = String::new();
    let ts = Local::now().format("%Y-%m-%d %H:%M:%S");
    let model_lbl = if model.is_empty() { "default" } else { model };
    out.push_str(&format!("# Chat Export ({ts})\n\n"));
    out.push_str(&format!("- **Model:** `{model_lbl}`\n\n"));

    for msg in history {
        match msg.role {
            ChatRole::User => {
                out.push_str("## you\n\n");
                for line in format_chat_markdown_lines(&msg.content) {
                    out.push_str(&line);
                    out.push('\n');
                }
                out.push('\n');
            }
            ChatRole::Reasoning => {
                out.push_str("<details>\n<summary>Details / Reasoning</summary>\n\n");
                for line in format_chat_markdown_lines(&msg.content) {
                    out.push_str(&line);
                    out.push('\n');
                }
                out.push_str("\n</details>\n\n");
            }
            ChatRole::Assistant => {
                out.push_str(&format!("## {model_lbl}\n\n"));
                for line in format_chat_markdown_lines(&msg.content) {
                    out.push_str(&line);
                    out.push('\n');
                }
                out.push('\n');
            }
            ChatRole::Notice => {
                out.push_str(&format!("> *Notice:* {}\n\n", msg.content.replace('\n', " ")));
            }
            ChatRole::Error => {
                out.push_str(&format!("> **Error:** {}\n\n", msg.content.replace('\n', " ")));
            }
        }
    }

    if !mercari_cards.is_empty() {
        out.push_str("## Mercari Listings\n\n");
        for c in mercari_cards {
            out.push_str(&format!(
                "- [{}]({}) — ¥{} ({})\n",
                c.name, c.url, c.price, c.condition
            ));
        }
        out.push('\n');
    }

    out
}

/// Export a conversation to a Markdown file in `~/llm/chats/` (or a custom path).
pub fn export_chat_markdown_messages(
    llm_home: &Path,
    model: &str,
    history: &[ChatMessage],
    mercari_cards: &[MercariProductCard],
    custom_path: Option<&str>,
) -> anyhow::Result<PathBuf> {
    if history.is_empty() {
        anyhow::bail!("Nothing to export yet.");
    }
    let chats_dir = llm_home.join("chats");
    fs::create_dir_all(&chats_dir)?;

    let target = match custom_path.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => {
            let p = PathBuf::from(raw);
            let mut resolved = if p.is_absolute() {
                p
            } else {
                chats_dir.join(p)
            };
            if resolved.extension().is_none() {
                resolved.set_extension("md");
            }
            resolved
        }
        None => chats_dir.join(format!("export_{}.md", Local::now().format("%Y%m%d_%H%M%S"))),
    };

    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let md = render_chat_markdown_from_messages(model, history, mercari_cards);
    fs::write(&target, md)?;
    Ok(target)
}

pub fn parse_chat_markdown_session(md_path: &Path) -> Option<SavedChatSession> {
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
        mercari_cards: extract_mercari_cards_from_history(&history),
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
    })
}

/// Fallback parser for older saved chats that have `Verified jp.mercari.com listings` in assistant text
/// but no serialized `mercari_cards` array in JSON.
pub fn extract_mercari_cards_from_history(history: &[ChatMessage]) -> Vec<MercariProductCard> {
    let mut cards = Vec::new();
    for msg in history.iter().rev() {
        if !matches!(msg.role, ChatRole::Assistant) {
            continue;
        }
        let Some(pos) = msg.content.find("Verified jp.mercari.com listings") else {
            continue;
        };
        let block = &msg.content[pos..];
        let mut cur_name = String::new();
        let mut cur_price: u64 = 0;
        let mut cur_cond = String::new();
        let mut cur_url = String::new();
        let mut cur_id = String::new();

        for raw_line in block.lines().skip(1) {
            let line = raw_line.trim();
            if line.is_empty() {
                continue;
            }
            if let Some(dot_idx) = line.find(". ") {
                let prefix = &line[..dot_idx];
                if !prefix.is_empty() && prefix.chars().all(|c| c.is_ascii_digit()) {
                    let rest = line[dot_idx + 2..].trim();
                    cur_name = rest.to_string();
                    cur_price = 0;
                    cur_cond.clear();
                    cur_url.clear();
                    cur_id.clear();
                    if let Some(dash) = rest.rfind(" — ¥") {
                        cur_name = rest[..dash].trim().to_string();
                        let after_yen = &rest[dash + " — ¥".len()..];
                        let digits: String =
                            after_yen.chars().take_while(|c| c.is_ascii_digit()).collect();
                        cur_price = digits.parse().unwrap_or(0);
                        if let (Some(op), Some(cl)) = (after_yen.find('('), after_yen.rfind(')')) {
                            if cl > op {
                                cur_cond = after_yen[op + 1..cl].trim().to_string();
                            }
                        }
                    }
                    continue;
                }
            }
            if line.starts_with("https://jp.mercari.com/") {
                cur_url = line.to_string();
                cur_id = cur_url
                    .trim_end_matches('/')
                    .rsplit('/')
                    .next()
                    .unwrap_or("")
                    .to_string();
                continue;
            }
            if let Some(photo_rest) = line.strip_prefix("Photo:") {
                let photo = photo_rest.trim();
                let photo_url = if photo == "(none)" {
                    String::new()
                } else {
                    photo.to_string()
                };
                if !cur_url.is_empty() || !photo_url.is_empty() {
                    cards.push(MercariProductCard {
                        id: if cur_id.is_empty() {
                            format!("item_{}", cards.len() + 1)
                        } else {
                            cur_id.clone()
                        },
                        name: cur_name.clone(),
                        price: cur_price,
                        condition: cur_cond.clone(),
                        url: cur_url.clone(),
                        photo_url,
                        description: String::new(),
                        image_bytes: None,
                    });
                    cur_url.clear();
                }
            }
        }
        if !cards.is_empty() {
            break;
        }
    }
    cards
}

pub fn list_saved_chat_sessions(llm_home: &Path) -> Vec<SavedChatSession> {
    let dir = llm_home.join("chats");
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut by_stem: std::collections::BTreeMap<String, (Option<PathBuf>, Option<PathBuf>)> =
        std::collections::BTreeMap::new();
    for p in entries.flatten().map(|e| e.path()) {
        let Some(stem) = p.file_stem().and_then(|s| s.to_str()).map(|s| s.to_string()) else {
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
                if let Ok(s) = serde_json::from_str::<SavedChatSession>(&raw) {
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

pub fn load_latest_chat_session(llm_home: &Path) -> Option<SavedChatSession> {
    list_saved_chat_sessions(llm_home).into_iter().next()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_and_list_markdown_chat_history_utf8() {
        let dir = std::env::temp_dir().join(format!("llama_cockpit_hist_{}", std::process::id()));
        let chats = dir.join("chats");
        let _ = fs::create_dir_all(&chats);
        let md_path = chats.join("chat_20261226_154537.md");
        let content = "## [2026-12-26 15:45:37] you\n@doctor 頭痛に効く漢方は？\n\n## [2026-12-26 15:45:50] shizhengpt-7b-llm.i1-q4_k_m\n葛根湯（かっこんとう）などが知られています。\n";
        fs::write(&md_path, content).unwrap();

        let sessions = list_saved_chat_sessions(&dir);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].model, "shizhengpt-7b-llm.i1-q4_k_m");
        assert_eq!(sessions[0].history.len(), 2);
        assert!(sessions[0].history[1].content.contains("葛根湯"));
        assert!(sessions[0].preview().contains("頭痛"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_format_chat_markdown_lines_wraps_prose_and_preserves_urls() {
        let long_prose = "This is a fairly long sentence that should be wrapped nicely so that it is easy for humans to read and grep in ~/llm/chats without super long lines.";
        let url = "   https://jp.mercari.com/item/m123456789012345678901234567890123456789012345678901234567890";
        let input = format!("{long_prose}\n{url}");
        let lines = format_chat_markdown_lines(&input);
        assert!(lines.len() >= 3);
        assert!(lines[0].chars().count() <= 88);
        assert_eq!(lines.last().unwrap(), url);
    }

    #[test]
    fn test_extract_mercari_cards_from_history() {
        let hist = vec![ChatMessage {
            role: ChatRole::Assistant,
            content: "Here are some picks.\n\nVerified jp.mercari.com listings (model: qwen):\n\n1. Pixel 10 White — ¥85000 (目立った傷や汚れなし)\n   https://jp.mercari.com/item/m998877\n   Photo: https://static.mercdn.net/item/detail/orig/photos/m998877_1.jpg\n".into(),
        }];
        let cards = extract_mercari_cards_from_history(&hist);
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].id, "m998877");
        assert_eq!(cards[0].name, "Pixel 10 White");
        assert_eq!(cards[0].price, 85000);
        assert_eq!(cards[0].condition, "目立った傷や汚れなし");
        assert_eq!(
            cards[0].photo_url,
            "https://static.mercdn.net/item/detail/orig/photos/m998877_1.jpg"
        );
    }

    #[test]
    fn test_render_and_export_chat_markdown() {
        let dir = std::env::temp_dir().join(format!("llama_cockpit_export_{}", std::process::id()));
        let history = vec![
            ChatMessage {
                role: ChatRole::User,
                content: "Hello".into(),
            },
            ChatMessage {
                role: ChatRole::Reasoning,
                content: "thinking step".into(),
            },
            ChatMessage {
                role: ChatRole::Assistant,
                content: "Hi there!".into(),
            },
        ];

        let path = export_chat_markdown_messages(&dir, "qwen3.5-9b", &history, &[], Some("my_chat")).unwrap();
        assert!(path.ends_with("my_chat.md"));
        let body = fs::read_to_string(&path).unwrap();
        assert!(body.contains("## you"));
        assert!(body.contains("<summary>Details / Reasoning</summary>"));
        assert!(body.contains("## qwen3.5-9b"));
        assert!(body.contains("Hi there!"));

        let _ = fs::remove_dir_all(&dir);
    }
}
