//! Markdown rendering and file export for chat conversations.

use crate::session::{ChatMessage, ChatRole};
use crate::text::wrap_text;
use chrono::Local;
use std::fs;
use std::path::{Path, PathBuf};

/// Optional extra Markdown section appended after the transcript (e.g. Mercari listings).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkdownSection {
    pub heading: String,
    pub lines: Vec<String>,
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

/// Render a conversation (including reasoning details, notices, and optional extra sections) as Markdown.
pub fn render_chat_markdown_from_messages(
    model: &str,
    history: &[ChatMessage],
    extra_sections: &[MarkdownSection],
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
                out.push_str(&format!(
                    "> *Notice:* {}\n\n",
                    msg.content.replace('\n', " ")
                ));
            }
            ChatRole::Error => {
                out.push_str(&format!(
                    "> **Error:** {}\n\n",
                    msg.content.replace('\n', " ")
                ));
            }
        }
    }

    for section in extra_sections {
        if section.lines.is_empty() {
            continue;
        }
        out.push_str(&format!("## {}\n\n", section.heading));
        for line in &section.lines {
            out.push_str(line);
            out.push('\n');
        }
        out.push('\n');
    }

    out
}

/// Export a conversation to a Markdown file in `<home>/chats/` (or a custom path).
pub fn export_chat_markdown_messages(
    home_dir: &Path,
    model: &str,
    history: &[ChatMessage],
    extra_sections: &[MarkdownSection],
    custom_path: Option<&str>,
) -> anyhow::Result<PathBuf> {
    if history.is_empty() {
        anyhow::bail!("Nothing to export yet.");
    }
    let chats_dir = home_dir.join("chats");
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
        None => chats_dir.join(format!(
            "export_{}.md",
            Local::now().format("%Y%m%d_%H%M%S")
        )),
    };

    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let md = render_chat_markdown_from_messages(model, history, extra_sections);
    fs::write(&target, md)?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn test_render_and_export_chat_markdown() {
        let dir =
            std::env::temp_dir().join(format!("agent_chat_core_export_{}", std::process::id()));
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

        let path =
            export_chat_markdown_messages(&dir, "qwen3.5-9b", &history, &[], Some("my_chat"))
                .unwrap();
        assert!(path.ends_with("my_chat.md"));
        let body = fs::read_to_string(&path).unwrap();
        assert!(body.contains("## you"));
        assert!(body.contains("<summary>Details / Reasoning</summary>"));
        assert!(body.contains("## qwen3.5-9b"));
        assert!(body.contains("Hi there!"));

        let _ = fs::remove_dir_all(&dir);
    }
}
