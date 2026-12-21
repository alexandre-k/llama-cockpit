use crate::api::{fmt_num, RunStats};
use crate::tui::text::{wrap_text, TextInput};
use crate::tui::ui::{ACCENT, ERR, FG, MUTED, OK, WARN};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::Frame;
use serde_json::{json, Value};

#[derive(Debug, Clone)]
pub enum ChatRole {
    User,
    Reasoning,
    Assistant,
    Notice,
    Error,
}

#[derive(Debug, Clone)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub content: String,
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
        self.history.push(ChatMessage {
            role: ChatRole::Notice,
            content: "(new conversation: context emptied)".into(),
        });
    }
}

pub fn render(f: &mut Frame, area: Rect, state: &ChatState, editing: bool, spinner: char) {
    let input_lines = (state.input.value().split('\n').count() as u16).clamp(1, 5);
    let composer_h = input_lines + 2;
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Min(5),
            Constraint::Length(composer_h),
        ])
        .split(area);

    render_controls_bar(f, chunks[0], state, spinner);
    render_transcript(f, chunks[1], state);
    render_composer(f, chunks[2], state, editing);
}

fn render_controls_bar(f: &mut Frame, area: Rect, state: &ChatState, spinner: char) {
    let think_span = if state.fast {
        Span::styled("thinking: off (:fast)", Style::default().fg(WARN))
    } else {
        Span::styled("thinking: on", Style::default().fg(OK))
    };
    let show_r = if state.show_reasoning {
        Span::styled("reasoning: shown", Style::default().fg(FG))
    } else {
        Span::styled("reasoning: hidden", Style::default().fg(MUTED))
    };
    let top_line = Line::from(vec![
        Span::styled(" Model: ", Style::default().fg(MUTED)),
        Span::styled(
            format!("{}", state.model),
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
        ),
        Span::styled("  ·  ", Style::default().fg(MUTED)),
        think_span,
        Span::styled("  ·  ", Style::default().fg(MUTED)),
        show_r,
    ]);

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
            " Press 'i' or Enter to type · /fast /think /reset /stats exit",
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
                for l in wrap_text(&msg.content, wrap_w) {
                    lines.push(Line::from(format!("  {l}")));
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
    let lines: Vec<Line<'static>> = if text.is_empty() && !editing {
        vec![Line::from(Span::styled(
            "Ask anything, or /fast, /think, /reset, /stats",
            Style::default().fg(MUTED),
        ))]
    } else {
        text.split('\n')
            .map(|l| Line::from(l.to_string()))
            .collect()
    };
    f.render_widget(Paragraph::new(lines), inner);

    if editing {
        let (row, col) = state.input.cursor_line_col();
        let x = inner.x + (col as u16).min(inner.width.saturating_sub(1));
        let y = inner.y + (row as u16).min(inner.height.saturating_sub(1));
        f.set_cursor_position((x, y));
    }
}
