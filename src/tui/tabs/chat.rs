use crate::api::{fmt_num, RunStats};
use crate::mercari::MercariProductCard;
use crate::tui::text::{truncate_display, wrap_text, TextInput};
use crate::tui::ui::{ACCENT, ERR, FG, MUTED, OK, WARN};
use crate::video_maker::AvatarMode;
use chrono::Local;
use image::imageops::FilterType;
use image::GenericImageView;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::Frame;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::cell::RefCell;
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

#[derive(Debug, Clone)]
pub struct MercariCardPreview {
    pub card: MercariProductCard,
    pub thumb_lines: Vec<Line<'static>>,
}

impl MercariCardPreview {
    pub fn from_card(card: MercariProductCard) -> Self {
        let thumb_lines = card
            .image_bytes
            .as_deref()
            .map(|b| render_image_halfblocks(b, 16, 6))
            .unwrap_or_default();
        Self { card, thumb_lines }
    }
}

/// Render raw image bytes into Unicode half-block (`▀`) truecolor `Line`s for Ratatui.
pub fn render_image_halfblocks(bytes: &[u8], max_cols: u16, max_rows: u16) -> Vec<Line<'static>> {
    let Ok(img) = image::load_from_memory(bytes) else {
        return Vec::new();
    };
    let (iw, ih) = img.dimensions();
    if iw == 0 || ih == 0 || max_cols == 0 || max_rows == 0 {
        return Vec::new();
    }
    let max_px_w = max_cols as f32;
    let max_px_h = (max_rows as f32) * 2.0;
    let scale = (max_px_w / iw as f32).min(max_px_h / ih as f32).min(1.0);
    let target_w = ((iw as f32 * scale).round() as u32).max(1);
    let mut target_h = ((ih as f32 * scale).round() as u32).max(2);
    if target_h % 2 != 0 {
        target_h += 1;
    }
    let resized = img.resize_exact(target_w, target_h, FilterType::Lanczos3).to_rgb8();

    let mut lines = Vec::with_capacity((target_h / 2) as usize);
    for y in (0..target_h).step_by(2) {
        let mut spans = Vec::with_capacity(target_w as usize);
        for x in 0..target_w {
            let top = resized.get_pixel(x, y);
            let bot = resized.get_pixel(x, (y + 1).min(target_h - 1));
            spans.push(Span::styled(
                "▀",
                Style::default()
                    .fg(Color::Rgb(top[0], top[1], top[2]))
                    .bg(Color::Rgb(bot[0], bot[1], bot[2])),
            ));
        }
        lines.push(Line::from(spans));
    }
    lines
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

pub fn save_chat_session(llm_home: &Path, state: &ChatState) {
    if state.history.is_empty() {
        return;
    }
    let Some(ref log_path) = state.chat_log_path else {
        return;
    };
    let dir = llm_home.join("chats");
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let snap = SavedChatSession {
        model: state.model.clone(),
        log_path: log_path.clone(),
        scroll_from_bottom: state.scroll_from_bottom,
        history: state.history.clone(),
        api_messages: state.api_messages.clone(),
        updated_at: Local::now().format("%Y-%m-%d %H:%M").to_string(),
        mercari_cards: state
            .mercari_cards
            .iter()
            .map(|p| p.card.clone())
            .collect(),
    };
    let json_path = log_path.with_extension("json");
    if let Ok(raw) = serde_json::to_string_pretty(&snap) {
        let _ = fs::write(&json_path, raw);
    }
}

/// Render the full conversation (including reasoning details, notices, and Mercari cards) as Markdown.
pub fn render_chat_markdown(state: &ChatState) -> String {
    let mut out = String::new();
    let ts = Local::now().format("%Y-%m-%d %H:%M:%S");
    let model_lbl = if state.model.is_empty() {
        "default"
    } else {
        state.model.as_str()
    };
    out.push_str(&format!("# Chat Export ({ts})\n\n"));
    out.push_str(&format!("- **Model:** `{model_lbl}`\n\n"));

    for msg in &state.history {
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

    if !state.mercari_cards.is_empty() {
        out.push_str("## Mercari Listings\n\n");
        for prev in &state.mercari_cards {
            let c = &prev.card;
            out.push_str(&format!(
                "- [{}]({}) — ¥{} ({})\n",
                c.name, c.url, c.price, c.condition
            ));
        }
        out.push('\n');
    }

    out
}

/// Export the current chat conversation to a Markdown file in `~/llm/chats/` (or a custom path).
pub fn export_chat_markdown(
    llm_home: &Path,
    state: &ChatState,
    custom_path: Option<&str>,
) -> anyhow::Result<PathBuf> {
    if state.history.is_empty() {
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
    let md = render_chat_markdown(state);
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

#[derive(Debug, Clone)]
pub struct LinkHitbox {
    pub rect: Rect,
    pub url: String,
}

/// Extract `(display_col_start, display_col_end, clean_url)` for all `http://`/`https://` URLs in a line.
pub fn extract_urls_from_line(line: &str) -> Vec<(u16, u16, String)> {
    let mut out = Vec::new();
    let mut search_from = 0;
    while search_from < line.len() {
        let rest = &line[search_from..];
        let next_http = rest.find("http://");
        let next_https = rest.find("https://");
        let rel_idx = match (next_http, next_https) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => break,
        };
        let start = search_from + rel_idx;
        let tail = &line[start..];
        let raw_len = tail
            .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\''))
            .unwrap_or(tail.len());
        let raw_url = &tail[..raw_len];
        let clean = raw_url.trim_end_matches(|c: char| matches!(c, ')' | ']' | ',' | '.' | ';' | ':'));
        if !clean.is_empty() {
            let col_start = line[..start]
                .chars()
                .map(crate::tui::text::char_width)
                .sum::<usize>() as u16;
            let col_end = col_start.saturating_add(
                clean
                    .chars()
                    .map(crate::tui::text::char_width)
                    .sum::<usize>() as u16,
            );
            out.push((col_start, col_end, clean.to_string()));
        }
        search_from = start + raw_len.max(1);
    }
    out
}

pub struct ChatState {
    pub model: String,
    pub fast: bool,
    pub show_reasoning: bool,
    pub history: Vec<ChatMessage>,
    pub api_messages: Vec<Value>,
    pub input: TextInput,
    pub streaming: bool,
    pub stream_status: String,
    pub live_reasoning: String,
    pub live_answer: String,
    pub live_tokens: u64,
    pub live_tps: f64,
    pub live_ctx_used: u64,
    pub live_ctx_total: Option<u64>,
    pub last_stats: Option<RunStats>,
    pub scroll_from_bottom: usize,
    pub chat_log_path: Option<PathBuf>,
    pub mercari_cards: Vec<MercariCardPreview>,
    pub mercari_sel: usize,
    pub show_mercari_overview: bool,
    pub link_regions: RefCell<Vec<LinkHitbox>>,
    pub avatar_enabled: bool,
    pub avatar_mode: AvatarMode,
    pub avatar_record: bool,
    pub avatar_lang: String,
    pub avatar_voice: Option<String>,
    pub active_turn_id: Option<String>,
}

impl ChatState {
    pub fn new(default_model: String) -> Self {
        Self {
            model: default_model,
            fast: false,
            show_reasoning: true,
            history: Vec::new(),
            api_messages: Vec::new(),
            input: TextInput::default(),
            streaming: false,
            stream_status: String::new(),
            live_reasoning: String::new(),
            live_answer: String::new(),
            live_tokens: 0,
            live_tps: 0.0,
            live_ctx_used: 0,
            live_ctx_total: None,
            last_stats: None,
            scroll_from_bottom: 0,
            chat_log_path: None,
            mercari_cards: Vec::new(),
            mercari_sel: 0,
            show_mercari_overview: false,
            link_regions: RefCell::new(Vec::new()),
            avatar_enabled: false,
            avatar_mode: AvatarMode::Llm,
            avatar_record: false,
            avatar_lang: "en".to_string(),
            avatar_voice: None,
            active_turn_id: None,
        }
    }

    pub fn restore_session(&mut self, s: SavedChatSession) {
        if !s.model.trim().is_empty() && !s.model.starts_with("doctor") {
            self.model = s.model;
        }
        self.chat_log_path = Some(s.log_path);
        self.scroll_from_bottom = s.scroll_from_bottom;
        let restored_cards = if !s.mercari_cards.is_empty() {
            s.mercari_cards
        } else {
            extract_mercari_cards_from_history(&s.history)
        };
        self.history = s.history;
        self.api_messages = s.api_messages;
        self.live_reasoning.clear();
        self.live_answer.clear();
        self.live_tokens = 0;
        self.live_tps = 0.0;
        self.live_ctx_used = 0;
        self.live_ctx_total = None;
        self.streaming = false;
        self.last_stats = None;
        self.mercari_cards = restored_cards
            .into_iter()
            .map(MercariCardPreview::from_card)
            .collect();
        self.mercari_sel = 0;
        self.show_mercari_overview = !self.mercari_cards.is_empty();
    }

    pub fn apply_mercari_images(&mut self, images: Vec<(String, Vec<u8>)>) {
        for (id, bytes) in images {
            let thumb = render_image_halfblocks(&bytes, 16, 6);
            for preview in &mut self.mercari_cards {
                if preview.card.id == id {
                    preview.card.image_bytes = Some(bytes.clone());
                    preview.thumb_lines = thumb.clone();
                }
            }
        }
    }

    pub fn push_user_message(&mut self, text: String) {
        self.history.push(ChatMessage {
            role: ChatRole::User,
            content: text.clone(),
        });
        self.api_messages.push(json!({"role": "user", "content": text}));
    }

    pub fn reset(&mut self) {
        self.history.clear();
        self.api_messages.clear();
        self.live_reasoning.clear();
        self.live_answer.clear();
        self.live_tokens = 0;
        self.live_tps = 0.0;
        self.live_ctx_used = 0;
        self.live_ctx_total = None;
        self.last_stats = None;
        self.scroll_from_bottom = 0;
        self.chat_log_path = None;
        self.mercari_cards.clear();
        self.mercari_sel = 0;
        self.show_mercari_overview = false;
        self.history.push(ChatMessage {
            role: ChatRole::Notice,
            content: "(new conversation: context emptied)".into(),
        });
    }
}

pub fn chat_autocomplete_candidates(input: &str) -> Vec<(&'static str, &'static str)> {
    const ITEMS: &[(&str, &str)] = &[
        ("@doctor", "Ask Ayurveda & Chinese medicine models"),
        ("@mercari", "Search jp.mercari.com via local mercari-mcp"),
        ("/history", "Recover a saved conversation"),
        ("/retry", "Re-execute the last user message"),
        ("/export", "Export current chat to Markdown"),
        ("/new", "Start a new chat"),
        ("/fast", "Disable thinking mode"),
        ("/think", "Enable thinking mode"),
        ("/reset", "Start a new conversation"),
        ("/stats", "Show last reply speed & token stats"),
    ];
    let trimmed = input.trim_start();
    if trimmed.is_empty() || trimmed.contains(' ') || trimmed.contains('\n') {
        return Vec::new();
    }
    if !trimmed.starts_with('@') && !trimmed.starts_with('/') {
        return Vec::new();
    }
    let low = trimmed.to_ascii_lowercase();
    ITEMS
        .iter()
        .copied()
        .filter(|(cmd, _)| cmd.starts_with(&low) && *cmd != low)
        .collect()
}

pub fn render(f: &mut Frame, area: Rect, state: &ChatState, editing: bool, spinner: char) {
    state.link_regions.borrow_mut().clear();
    let composer_inner_w = area.width.saturating_sub(2).max(1) as usize;
    let (wrapped_input, _, _) = state.input.wrap_with_cursor(composer_inner_w);
    let input_lines = (wrapped_input.len() as u16).clamp(1, 6);
    let composer_h = input_lines + 2;
    let show_overview = state.show_mercari_overview && !state.mercari_cards.is_empty();
    let ac = if editing {
        chat_autocomplete_candidates(state.input.value())
    } else {
        Vec::new()
    };
    let mut constraints = vec![Constraint::Length(2), Constraint::Min(5)];
    if show_overview {
        constraints.push(Constraint::Length(12));
    }
    if !ac.is_empty() {
        constraints.push(Constraint::Length(1));
    }
    constraints.push(Constraint::Length(composer_h));
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .split(area);

    render_controls_bar(f, chunks[0], state, spinner);
    render_transcript(f, chunks[1], state);
    let mut idx = 2;
    if show_overview {
        render_mercari_overview(f, chunks[idx], state);
        idx += 1;
    }
    if !ac.is_empty() {
        let mut spans = vec![Span::styled(
            " Tab complete: ",
            Style::default().fg(MUTED),
        )];
        for (i, (cmd, desc)) in ac.iter().enumerate() {
            if i > 0 {
                spans.push(Span::styled("  ·  ", Style::default().fg(MUTED)));
            }
            spans.push(Span::styled(
                *cmd,
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::styled(
                format!(" ({desc})"),
                Style::default().fg(MUTED),
            ));
        }
        f.render_widget(Paragraph::new(Line::from(spans)), chunks[idx]);
        idx += 1;
    }
    render_composer(f, chunks[idx], state, editing);
}

fn render_mercari_overview(f: &mut Frame, area: Rect, state: &ChatState) {
    let n = state.mercari_cards.len();
    let sel = state.mercari_sel.min(n.saturating_sub(1));
    let sel_url = state
        .mercari_cards
        .get(sel)
        .map(|c| c.card.url.as_str())
        .unwrap_or("");
    let title = format!(
        " Mercari Overview ({}/{n} · ←/→ select · z: zoom · c: copy · o: open · v: hide) {} ",
        sel + 1,
        sel_url
    );
    let block = Block::default()
        .title(truncate_display(&title, area.width.saturating_sub(2) as usize))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(ACCENT));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let max_visible = (inner.width / 22).max(1).min(4) as usize;
    let start = if sel >= max_visible {
        (sel + 1 - max_visible).min(n.saturating_sub(max_visible))
    } else {
        0
    };
    let end = (start + max_visible).min(n);
    let count = end - start;
    if count == 0 {
        return;
    }

    let col_constraints: Vec<Constraint> = (0..count)
        .map(|_| Constraint::Ratio(1, count as u32))
        .collect();
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints(col_constraints)
        .split(inner);

    for (slot, idx) in (start..end).enumerate() {
        let item = &state.mercari_cards[idx];
        let is_sel = idx == sel;
        let card_block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(if is_sel { OK } else { MUTED }));
        let card_inner = card_block.inner(cols[slot]);
        f.render_widget(card_block, cols[slot]);

        let split = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(17), Constraint::Min(10)])
            .split(card_inner);

        if item.thumb_lines.is_empty() {
            f.render_widget(
                Paragraph::new(" (no img)").style(Style::default().fg(MUTED)),
                split[0],
            );
        } else {
            f.render_widget(Paragraph::new(item.thumb_lines.clone()), split[0]);
        }

        let info_w = split[1].width.saturating_sub(1) as usize;
        let info_lines = vec![
            Line::from(Span::styled(
                truncate_display(&item.card.name, info_w),
                Style::default().fg(FG).add_modifier(Modifier::BOLD),
            )),
            Line::from(Span::styled(
                format!("¥{}", item.card.price),
                Style::default().fg(OK).add_modifier(Modifier::BOLD),
            )),
            Line::from(Span::styled(
                truncate_display(&item.card.condition, info_w),
                Style::default().fg(MUTED),
            )),
            Line::from(Span::styled(
                item.card.url.clone(),
                Style::default().fg(ACCENT).add_modifier(Modifier::UNDERLINED),
            )),
        ];
        f.render_widget(Paragraph::new(info_lines), split[1]);
        if !item.card.url.is_empty() && split[1].height >= 4 {
            state.link_regions.borrow_mut().push(LinkHitbox {
                rect: Rect {
                    x: split[1].x,
                    y: split[1].y + 3,
                    width: split[1].width,
                    height: 1,
                },
                url: item.card.url.clone(),
            });
        }
    }
}

fn render_controls_bar(f: &mut Frame, area: Rect, state: &ChatState, spinner: char) {
    let think_span = if state.fast {
        Span::styled("thinking: off (:fast)", Style::default().fg(WARN))
    } else {
        Span::styled("thinking: on", Style::default().fg(OK))
    };
    let show_r = if state.show_reasoning {
        Span::styled("details/reasoning: shown (R)", Style::default().fg(FG))
    } else {
        Span::styled("details/reasoning: hidden (R)", Style::default().fg(MUTED))
    };
    let mut top_spans = vec![
        Span::styled(" Model: ", Style::default().fg(MUTED)),
        Span::styled(
            format!("{}", state.model),
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
        ),
        Span::styled("  ·  ", Style::default().fg(MUTED)),
        think_span,
        Span::styled("  ·  ", Style::default().fg(MUTED)),
        show_r,
    ];
    if state.avatar_enabled {
        let mode_color = match state.avatar_mode {
            AvatarMode::Llm => OK,
            AvatarMode::Repeat => WARN,
        };
        top_spans.push(Span::styled("  ·  ", Style::default().fg(MUTED)));
        top_spans.push(Span::styled(
            format!("avatar:{} ({})", state.avatar_mode.label(), state.avatar_lang),
            Style::default().fg(mode_color).add_modifier(Modifier::BOLD),
        ));
        if state.avatar_record {
            top_spans.push(Span::styled(
                " [REC]",
                Style::default().fg(ERR).add_modifier(Modifier::BOLD),
            ));
        }
    }
    let top_line = Line::from(top_spans);

    let stats_line = if state.streaming {
        let mut s = format!(" {spinner} ");
        if !state.stream_status.is_empty() && state.live_answer.is_empty() && state.live_reasoning.is_empty() {
            s.push_str(&state.stream_status);
        } else {
            s.push_str(&format!(
                "{} tok @ {:.1} tok/s",
                fmt_num(state.live_tokens),
                state.live_tps
            ));
            if let Some(tot) = state.live_ctx_total.filter(|&t| t > 0) {
                let pct = (state.live_ctx_used as f64 / tot as f64) * 100.0;
                s.push_str(&format!(
                    " · ctx {}/{} ({pct:.0}%)",
                    fmt_num(state.live_ctx_used),
                    fmt_num(tot)
                ));
            }
        }
        Line::from(Span::styled(s, Style::default().fg(ACCENT)))
    } else if let Some(ref st) = state.last_stats {
        let tm = &st.timings;
        let gen = tm.get("predicted_n").and_then(|v| v.as_u64()).unwrap_or(0);
        let pps = tm.get("predicted_per_second").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let used = tm.get("cache_n").and_then(|v| v.as_u64()).unwrap_or(0)
            + tm.get("prompt_n").and_then(|v| v.as_u64()).unwrap_or(0)
            + gen;
        let (ctx_s, ctx_col) = match st.info.n_ctx.filter(|&t| t > 0) {
            Some(tot) => {
                let pct = (used as f64 / tot as f64) * 100.0;
                (
                    format!(" · ctx {}/{} ({pct:.0}%)", fmt_num(used), fmt_num(tot)),
                    if pct > 85.0 { WARN } else { MUTED },
                )
            }
            None => (format!(" · ctx {}", fmt_num(used)), MUTED),
        };
        let th_s = if st.think_tokens > 0 {
            format!(" ({} thinking)", fmt_num(st.think_tokens))
        } else {
            String::new()
        };
        Line::from(vec![
            Span::styled(
                format!(" {} tok @ {pps:.1} tok/s{th_s}", fmt_num(gen)),
                Style::default().fg(MUTED),
            ),
            Span::styled(ctx_s, Style::default().fg(ctx_col)),
        ])
    } else {
        Line::from(Span::styled(
            " Press 'i'/Enter to type · 'r' retry · 'n' new · '['/']' switch · 'H' history · 'E' export .md",
            Style::default().fg(MUTED),
        ))
    };

    f.render_widget(Paragraph::new(vec![top_line, stats_line]), area);
}

fn render_transcript(f: &mut Frame, area: Rect, state: &ChatState) {
    let block = Block::default()
        .title(" Conversation ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(MUTED));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let wrap_w = inner.width.saturating_sub(2).max(10) as usize;
    let mut lines: Vec<Line<'static>> = Vec::new();

    if state.history.is_empty() && !state.streaming {
        lines.push(Line::from(Span::styled(
            "Start a conversation below. Supports multi-line input and CJK wrapping.",
            Style::default().fg(MUTED),
        )));
    }

    for msg in &state.history {
        match msg.role {
            ChatRole::User => {
                lines.push(Line::from(Span::styled(
                    "you",
                    Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
                )));
                for l in wrap_text(&msg.content, wrap_w) {
                    lines.push(Line::from(format!("  {l}")));
                }
                lines.push(Line::from(""));
            }
            ChatRole::Reasoning => {
                if !state.show_reasoning {
                    let count = msg.content.chars().count();
                    lines.push(Line::from(Span::styled(
                        format!("  [reasoning hidden: {count} chars — press R to show]"),
                        Style::default().fg(MUTED),
                    )));
                } else {
                    lines.push(Line::from(Span::styled(
                        "reasoning",
                        Style::default().fg(MUTED).add_modifier(Modifier::ITALIC),
                    )));
                    for l in wrap_text(&msg.content, wrap_w) {
                        lines.push(Line::from(Span::styled(
                            format!("  {l}"),
                            Style::default().fg(MUTED),
                        )));
                    }
                    lines.push(Line::from(""));
                }
            }
            ChatRole::Assistant => {
                lines.push(Line::from(Span::styled(
                    state.model.clone(),
                    Style::default().fg(OK).add_modifier(Modifier::BOLD),
                )));
                for raw_l in msg.content.lines() {
                    if raw_l.contains("http://") || raw_l.contains("https://") {
                        lines.push(Line::from(Span::styled(
                            format!("  {raw_l}"),
                            Style::default().fg(ACCENT).add_modifier(Modifier::UNDERLINED),
                        )));
                    } else {
                        for l in wrap_text(raw_l, wrap_w) {
                            lines.push(Line::from(format!("  {l}")));
                        }
                    }
                }
                lines.push(Line::from(""));
            }
            ChatRole::Notice => {
                for l in wrap_text(&msg.content, wrap_w) {
                    lines.push(Line::from(Span::styled(l, Style::default().fg(MUTED))));
                }
                lines.push(Line::from(""));
            }
            ChatRole::Error => {
                for l in wrap_text(&msg.content, wrap_w) {
                    lines.push(Line::from(Span::styled(l, Style::default().fg(ERR))));
                }
                lines.push(Line::from(""));
            }
        }
    }

    if state.streaming {
        if !state.live_reasoning.is_empty() {
            if state.show_reasoning {
                lines.push(Line::from(Span::styled(
                    "reasoning",
                    Style::default().fg(MUTED).add_modifier(Modifier::ITALIC),
                )));
                for l in wrap_text(&state.live_reasoning, wrap_w) {
                    lines.push(Line::from(Span::styled(
                        format!("  {l}"),
                        Style::default().fg(MUTED),
                    )));
                }
            } else {
                lines.push(Line::from(Span::styled(
                    format!("  [thinking: {} chars]", state.live_reasoning.chars().count()),
                    Style::default().fg(MUTED),
                )));
            }
        }
        if !state.live_answer.is_empty() {
            lines.push(Line::from(Span::styled(
                state.model.clone(),
                Style::default().fg(OK).add_modifier(Modifier::BOLD),
            )));
            for l in wrap_text(&state.live_answer, wrap_w) {
                lines.push(Line::from(format!("  {l}")));
            }
        }
    }

    let visible = inner.height as usize;
    let total = lines.len();
    let max_scroll = total.saturating_sub(visible);
    let from_bottom = state.scroll_from_bottom.min(max_scroll);
    let start = max_scroll.saturating_sub(from_bottom);
    let view: Vec<Line<'static>> = lines.into_iter().skip(start).take(visible).collect();
    {
        let mut regions = state.link_regions.borrow_mut();
        for (row_idx, line) in view.iter().enumerate() {
            let line_text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
            let urls = extract_urls_from_line(&line_text);
            if urls.is_empty() {
                continue;
            }
            let y = inner.y + row_idx as u16;
            if urls.len() == 1 {
                regions.push(LinkHitbox {
                    rect: Rect {
                        x: inner.x,
                        y,
                        width: inner.width,
                        height: 1,
                    },
                    url: urls[0].2.clone(),
                });
            } else {
                for (c_start, c_end, url) in urls {
                    let x = inner.x.saturating_add(c_start);
                    let max_w = inner.x.saturating_add(inner.width).saturating_sub(x);
                    let w = c_end.saturating_sub(c_start).min(max_w).max(1);
                    regions.push(LinkHitbox {
                        rect: Rect {
                            x,
                            y,
                            width: w,
                            height: 1,
                        },
                        url,
                    });
                }
            }
        }
    }
    f.render_widget(Paragraph::new(view), inner);
}

fn render_composer(f: &mut Frame, area: Rect, state: &ChatState, editing: bool) {
    let border_col = if editing { ACCENT } else { MUTED };
    let title = if state.streaming {
        " Message (Esc cancels stream) "
    } else if editing {
        " Message (EDIT · Enter send · Alt+Enter newline · Esc normal) "
    } else {
        " Message (i/Enter to edit) "
    };
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(border_col));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let text = state.input.value();
    if text.is_empty() && !editing {
        let lines = vec![Line::from(Span::styled(
            "Ask anything, @doctor <question>, @mercari <criteria>, or /retry /new /export /history /fast",
            Style::default().fg(MUTED),
        ))];
        f.render_widget(Paragraph::new(lines), inner);
    } else {
        let wrap_w = inner.width.max(1) as usize;
        let (wrapped, cur_row, cur_col) = state.input.wrap_with_cursor(wrap_w);
        let vis_h = inner.height.max(1) as usize;
        let scroll_y = cur_row.saturating_sub(vis_h - 1);
        let lines: Vec<Line<'static>> = wrapped
            .into_iter()
            .skip(scroll_y)
            .take(vis_h)
            .map(Line::from)
            .collect();
        f.render_widget(Paragraph::new(lines), inner);

        if editing {
            let x = inner.x + (cur_col as u16).min(inner.width.saturating_sub(1));
            let y = inner.y + ((cur_row - scroll_y) as u16).min(inner.height.saturating_sub(1));
            f.set_cursor_position((x, y));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_chat_autocomplete_candidates() {
        let m = chat_autocomplete_candidates("@me");
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].0, "@mercari");
        let d = chat_autocomplete_candidates("@do");
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].0, "@doctor");
        assert!(chat_autocomplete_candidates("@mercari pixel").is_empty());
        assert!(!chat_autocomplete_candidates("/f").is_empty());
        assert!(!chat_autocomplete_candidates("/h").is_empty());
    }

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
    fn test_extract_urls_from_line() {
        let urls = extract_urls_from_line("  See [item](https://jp.mercari.com/item/m123) and https://example.com/a.");
        assert_eq!(urls.len(), 2);
        assert_eq!(urls[0].2, "https://jp.mercari.com/item/m123");
        assert_eq!(urls[1].2, "https://example.com/a");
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
        let mut st = ChatState::new("qwen3.5-9b".into());
        st.push_user_message("Hello".into());
        st.history.push(ChatMessage {
            role: ChatRole::Reasoning,
            content: "thinking step".into(),
        });
        st.history.push(ChatMessage {
            role: ChatRole::Assistant,
            content: "Hi there!".into(),
        });

        let path = export_chat_markdown(&dir, &st, Some("my_chat")).unwrap();
        assert!(path.ends_with("my_chat.md"));
        let body = fs::read_to_string(&path).unwrap();
        assert!(body.contains("## you"));
        assert!(body.contains("<summary>Details / Reasoning</summary>"));
        assert!(body.contains("## qwen3.5-9b"));
        assert!(body.contains("Hi there!"));

        let _ = fs::remove_dir_all(&dir);
    }
}
