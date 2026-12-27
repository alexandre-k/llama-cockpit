use crate::api::{RunStats, fmt_num};
pub use crate::chat_session::{
    ChatMessage, ChatRole, MercariChatMeta, SavedChatSession, append_chat_history_markdown,
    extract_mercari_cards_from_history, list_saved_chat_sessions, load_latest_chat_session,
    save_chat_session_snapshot,
};
use crate::mercari::MercariProductCard;
use crate::tui::text::{TextInput, truncate_display, wrap_text};
use crate::tui::ui::{ACCENT, ERR, FG, MUTED, OK, WARN};
use crate::video_maker::AvatarMode;
use agent_chat_core::{MentionTarget, filter_mention_candidates, find_active_mention_query};
use chrono::Local;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui_image::{Resize, StatefulImage, picker::Picker, protocol::StatefulProtocol};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MercariSortMode {
    #[default]
    Relevance,
    PriceAsc,
    PriceDesc,
}

impl MercariSortMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Relevance => "Relevance",
            Self::PriceAsc => "Price ↑",
            Self::PriceDesc => "Price ↓",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Relevance => Self::PriceAsc,
            Self::PriceAsc => Self::PriceDesc,
            Self::PriceDesc => Self::Relevance,
        }
    }
}

pub struct MercariCardPreview {
    pub card: MercariProductCard,
    pub thumb_state: Option<StatefulProtocol>,
}

impl MercariCardPreview {
    pub fn from_card(card: MercariProductCard, picker: &Picker) -> Self {
        let thumb_state = card
            .image_bytes
            .as_deref()
            .and_then(|b| image::load_from_memory(b).ok())
            .map(|img| picker.new_resize_protocol(img));
        Self { card, thumb_state }
    }

    pub fn refresh_image(&mut self, picker: &Picker) {
        self.thumb_state = self
            .card
            .image_bytes
            .as_deref()
            .and_then(|b| image::load_from_memory(b).ok())
            .map(|img| picker.new_resize_protocol(img));
    }
}

pub fn save_chat_session(llm_home: &Path, state: &ChatState) {
    if state.history.is_empty() {
        return;
    }
    let Some(ref log_path) = state.chat_log_path else {
        return;
    };
    let snap = SavedChatSession {
        model: state.model.clone(),
        log_path: log_path.clone(),
        scroll_from_bottom: state.scroll_from_bottom,
        history: state.history.clone(),
        api_messages: state.api_messages.clone(),
        updated_at: Local::now().format("%Y-%m-%d %H:%M").to_string(),
        extra: MercariChatMeta {
            mercari_cards: state.mercari_cards.iter().map(|p| p.card.clone()).collect(),
        },
    };
    save_chat_session_snapshot(llm_home, &snap);
}

/// Export the current chat conversation to a Markdown file in `~/llm/chats/` (or a custom path).
pub fn export_chat_markdown(
    llm_home: &Path,
    state: &ChatState,
    custom_path: Option<&str>,
) -> anyhow::Result<PathBuf> {
    let cards: Vec<MercariProductCard> =
        state.mercari_cards.iter().map(|p| p.card.clone()).collect();
    crate::chat_session::export_chat_markdown_messages(
        llm_home,
        &state.model,
        &state.history,
        &cards,
        custom_path,
    )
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
        let clean =
            raw_url.trim_end_matches(|c: char| matches!(c, ')' | ']' | ',' | '.' | ';' | ':'));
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
    pub mercari_sort: MercariSortMode,
    pub show_mercari_overview: bool,
    pub image_picker: Picker,
    pub mercari_zoom_image: Option<(String, usize, StatefulProtocol)>,
    pub link_regions: RefCell<Vec<LinkHitbox>>,
    pub avatar_enabled: bool,
    pub avatar_mode: AvatarMode,
    pub avatar_record: bool,
    pub avatar_lang: String,
    pub avatar_voice: Option<String>,
    pub active_turn_id: Option<String>,
    pub memory_enabled: bool,
    pub last_user_prompt: Option<String>,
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
            mercari_sort: MercariSortMode::Relevance,
            show_mercari_overview: false,
            image_picker: Picker::halfblocks(),
            mercari_zoom_image: None,
            link_regions: RefCell::new(Vec::new()),
            avatar_enabled: false,
            avatar_mode: AvatarMode::Llm,
            avatar_record: false,
            avatar_lang: "en".to_string(),
            avatar_voice: None,
            active_turn_id: None,
            memory_enabled: true,
            last_user_prompt: None,
        }
    }

    pub fn restore_session(&mut self, s: SavedChatSession) {
        if !s.model.trim().is_empty() && !s.model.starts_with("doctor") {
            self.model = s.model;
        }
        self.chat_log_path = Some(s.log_path);
        self.scroll_from_bottom = s.scroll_from_bottom;
        let restored_cards = if !s.extra.mercari_cards.is_empty() {
            s.extra.mercari_cards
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
            .map(|c| MercariCardPreview::from_card(c, &self.image_picker))
            .collect();
        self.mercari_zoom_image = None;
        self.mercari_sel = 0;
        self.mercari_sort = MercariSortMode::Relevance;
        self.sort_mercari_cards();
        self.show_mercari_overview = !self.mercari_cards.is_empty();
    }

    pub fn sort_mercari_cards(&mut self) {
        let sel_id = self
            .mercari_cards
            .get(self.mercari_sel)
            .map(|p| p.card.id.clone());
        match self.mercari_sort {
            MercariSortMode::Relevance => {
                self.mercari_cards.sort_by_key(|p| p.card.relevance_rank);
            }
            MercariSortMode::PriceAsc => {
                self.mercari_cards
                    .sort_by_key(|p| (p.card.price, p.card.relevance_rank));
            }
            MercariSortMode::PriceDesc => {
                self.mercari_cards
                    .sort_by_key(|p| (std::cmp::Reverse(p.card.price), p.card.relevance_rank));
            }
        }
        if let Some(id) = sel_id {
            if let Some(pos) = self.mercari_cards.iter().position(|p| p.card.id == id) {
                self.mercari_sel = pos;
            }
        }
    }

    pub fn set_image_picker(&mut self, picker: Picker) {
        self.image_picker = picker;
        self.mercari_zoom_image = None;
        for preview in &mut self.mercari_cards {
            preview.refresh_image(&self.image_picker);
        }
    }

    pub fn apply_mercari_images(&mut self, images: Vec<(String, usize, Vec<u8>)>) {
        for (id, pic_idx, bytes) in images {
            for preview in &mut self.mercari_cards {
                if preview.card.id == id {
                    if preview.card.images_bytes.len() <= pic_idx {
                        preview.card.images_bytes.resize(pic_idx + 1, None);
                    }
                    preview.card.images_bytes[pic_idx] = Some(bytes.clone());
                    if pic_idx == 0 {
                        preview.card.image_bytes = Some(bytes.clone());
                        preview.refresh_image(&self.image_picker);
                    }
                }
            }
            if let Some((ref zoom_id, zoom_pic, _)) = self.mercari_zoom_image {
                if zoom_id == &id && zoom_pic == pic_idx {
                    self.mercari_zoom_image = None;
                }
            }
        }
    }

    pub fn push_user_message(&mut self, text: String) {
        self.history.push(ChatMessage {
            role: ChatRole::User,
            content: text.clone(),
        });
        self.api_messages
            .push(json!({"role": "user", "content": text}));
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
        self.mercari_zoom_image = None;
        self.mercari_sel = 0;
        self.show_mercari_overview = false;
        self.history.push(ChatMessage {
            role: ChatRole::Notice,
            content: "(new conversation: context emptied)".into(),
        });
    }
}

pub fn chat_mention_targets() -> Vec<MentionTarget> {
    vec![
        MentionTarget::new("doctor", "Doctor", "Ask Ayurveda & Chinese medicine models"),
        MentionTarget::new(
            "mercari",
            "Mercari",
            "Search jp.mercari.com via local mercari-mcp",
        ),
    ]
}

pub fn chat_autocomplete_candidates(input: &str) -> Vec<(String, String)> {
    const SLASH_COMMANDS: &[(&str, &str)] = &[
        ("/history", "Recover a saved conversation"),
        ("/retry", "Re-execute the last user message"),
        ("/export", "Export current chat to Markdown"),
        ("/new", "Start a new chat"),
        ("/remember", "Save a fact or preference to memory.db"),
        ("/memories", "List or search saved memories"),
        ("/forget", "Delete a memory by ID"),
        ("/memory", "Toggle automatic memory recall (on/off)"),
        ("/fast", "Disable thinking mode"),
        ("/think", "Enable thinking mode"),
        ("/reset", "Start a new conversation"),
        ("/stats", "Show last reply speed & token stats"),
    ];

    if let Some(q) = find_active_mention_query(input, input.len()) {
        let targets = chat_mention_targets();
        let low_q = q.query.to_ascii_lowercase();
        return filter_mention_candidates(&targets, &q.query)
            .into_iter()
            .filter(|t| t.handle.to_ascii_lowercase() != low_q)
            .map(|t| (format!("@{}", t.handle), t.description.clone()))
            .collect();
    }

    let trimmed = input.trim_start();
    if trimmed.is_empty() || trimmed.contains(' ') || trimmed.contains('\n') {
        return Vec::new();
    }
    if !trimmed.starts_with('/') {
        return Vec::new();
    }
    let low = trimmed.to_ascii_lowercase();
    SLASH_COMMANDS
        .iter()
        .filter(|(cmd, _)| cmd.starts_with(&low) && *cmd != low)
        .map(|(cmd, desc)| ((*cmd).to_string(), (*desc).to_string()))
        .collect()
}

pub fn render(f: &mut Frame, area: Rect, state: &mut ChatState, editing: bool, spinner: char) {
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
        let mut spans = vec![Span::styled(" Tab complete: ", Style::default().fg(MUTED))];
        for (i, (cmd, desc)) in ac.iter().enumerate() {
            if i > 0 {
                spans.push(Span::styled("  ·  ", Style::default().fg(MUTED)));
            }
            spans.push(Span::styled(
                cmd.clone(),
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

fn render_mercari_overview(f: &mut Frame, area: Rect, state: &mut ChatState) {
    let n = state.mercari_cards.len();
    let sel = state.mercari_sel.min(n.saturating_sub(1));
    let sel_url = state
        .mercari_cards
        .get(sel)
        .map(|c| c.card.url.as_str())
        .unwrap_or("");
    let title = format!(
        " Mercari Overview ({}/{n} · Sort: {} · ←/→ select · s: sort · z: zoom · o: open · v: hide) {} ",
        sel + 1,
        state.mercari_sort.label(),
        sel_url
    );
    let block = Block::default()
        .title(truncate_display(
            &title,
            area.width.saturating_sub(2) as usize,
        ))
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

        let (card_name, card_price, card_condition, card_url, card_note, photo_cnt) = {
            let item = &mut state.mercari_cards[idx];
            if let Some(ref mut img_state) = item.thumb_state {
                f.render_stateful_widget(
                    StatefulImage::default().resize(Resize::Fit(None)),
                    split[0],
                    img_state,
                );
            } else {
                f.render_widget(
                    Paragraph::new(" (no img)").style(Style::default().fg(MUTED)),
                    split[0],
                );
            }
            (
                item.card.name.clone(),
                item.card.price,
                item.card.condition.clone(),
                item.card.url.clone(),
                item.card.relevance_note.clone(),
                item.card.photo_count(),
            )
        };

        let info_w = split[1].width.saturating_sub(1) as usize;
        let meta_line = if photo_cnt > 1 {
            format!("{card_condition} · {photo_cnt} pics")
        } else {
            card_condition
        };
        let mut info_lines = vec![
            Line::from(Span::styled(
                truncate_display(&card_name, info_w),
                Style::default().fg(FG).add_modifier(Modifier::BOLD),
            )),
            Line::from(Span::styled(
                format!("¥{card_price}"),
                Style::default().fg(OK).add_modifier(Modifier::BOLD),
            )),
            Line::from(Span::styled(
                truncate_display(&meta_line, info_w),
                Style::default().fg(MUTED),
            )),
        ];
        let link_row_offset: u16;
        if !card_note.is_empty() && split[1].height >= 5 {
            info_lines.push(Line::from(Span::styled(
                truncate_display(&card_note, info_w),
                Style::default().fg(ACCENT),
            )));
            link_row_offset = 4;
        } else {
            link_row_offset = 3;
        }
        info_lines.push(Line::from(Span::styled(
            card_url.clone(),
            Style::default()
                .fg(ACCENT)
                .add_modifier(Modifier::UNDERLINED),
        )));
        f.render_widget(Paragraph::new(info_lines), split[1]);
        if !card_url.is_empty() && split[1].height > link_row_offset {
            state.link_regions.borrow_mut().push(LinkHitbox {
                rect: Rect {
                    x: split[1].x,
                    y: split[1].y + link_row_offset,
                    width: split[1].width,
                    height: 1,
                },
                url: card_url,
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
            format!(
                "avatar:{} ({})",
                state.avatar_mode.label(),
                state.avatar_lang
            ),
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
        if !state.stream_status.is_empty()
            && state.live_answer.is_empty()
            && state.live_reasoning.is_empty()
        {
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
        let generated = tm.get("predicted_n").and_then(|v| v.as_u64()).unwrap_or(0);
        let pps = tm
            .get("predicted_per_second")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        let used = tm.get("cache_n").and_then(|v| v.as_u64()).unwrap_or(0)
            + tm.get("prompt_n").and_then(|v| v.as_u64()).unwrap_or(0)
            + generated;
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
                format!(" {} tok @ {pps:.1} tok/s{th_s}", fmt_num(generated)),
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
                            Style::default()
                                .fg(ACCENT)
                                .add_modifier(Modifier::UNDERLINED),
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
                    format!(
                        "  [thinking: {} chars]",
                        state.live_reasoning.chars().count()
                    ),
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
    fn test_extract_urls_from_line() {
        let urls = extract_urls_from_line(
            "  See [item](https://jp.mercari.com/item/m123) and https://example.com/a.",
        );
        assert_eq!(urls.len(), 2);
        assert_eq!(urls[0].2, "https://jp.mercari.com/item/m123");
        assert_eq!(urls[1].2, "https://example.com/a");
    }
}
