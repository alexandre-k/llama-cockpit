//! UI-independent chat session persistence and Markdown export/import,
//! backed by `agent-chat-core` with `MercariChatMeta` for Mercari card recovery.

use crate::mercari::MercariProductCard;
pub use agent_chat_core::{
    append_chat_history_markdown, save_chat_session_snapshot, ChatMessage, ChatRole,
    MarkdownSection,
};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MercariChatMeta {
    #[serde(default)]
    pub mercari_cards: Vec<MercariProductCard>,
}

pub type SavedChatSession = agent_chat_core::SavedChatSession<MercariChatMeta>;

fn mercari_markdown_sections(mercari_cards: &[MercariProductCard]) -> Vec<MarkdownSection> {
    if mercari_cards.is_empty() {
        return Vec::new();
    }
    let lines = mercari_cards
        .iter()
        .map(|c| format!("- [{}]({}) — ¥{} ({})", c.name, c.url, c.price, c.condition))
        .collect();
    vec![MarkdownSection {
        heading: "Mercari Listings".to_string(),
        lines,
    }]
}

/// Render a conversation (including reasoning details, notices, and Mercari cards) as Markdown.
pub fn render_chat_markdown_from_messages(
    model: &str,
    history: &[ChatMessage],
    mercari_cards: &[MercariProductCard],
) -> String {
    let sections = mercari_markdown_sections(mercari_cards);
    agent_chat_core::render_chat_markdown_from_messages(model, history, &sections)
}

/// Export a conversation to a Markdown file in `~/llm/chats/` (or a custom path).
pub fn export_chat_markdown_messages(
    llm_home: &Path,
    model: &str,
    history: &[ChatMessage],
    mercari_cards: &[MercariProductCard],
    custom_path: Option<&str>,
) -> anyhow::Result<std::path::PathBuf> {
    let sections = mercari_markdown_sections(mercari_cards);
    agent_chat_core::export_chat_markdown_messages(llm_home, model, history, &sections, custom_path)
}

pub fn parse_chat_markdown_session(md_path: &Path) -> Option<SavedChatSession> {
    let mut snap = agent_chat_core::parse_chat_markdown_session::<MercariChatMeta>(md_path)?;
    snap.extra.mercari_cards = extract_mercari_cards_from_history(&snap.history);
    Some(snap)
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
    let mut out = agent_chat_core::list_saved_chat_sessions::<MercariChatMeta>(llm_home);
    for s in &mut out {
        if s.extra.mercari_cards.is_empty() {
            s.extra.mercari_cards = extract_mercari_cards_from_history(&s.history);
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
    use std::fs;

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
