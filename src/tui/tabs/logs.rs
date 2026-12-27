use crate::show::{ActivitySummary, ConversationDetail};
use crate::tui::text::{truncate_display, wrap_text};
use crate::tui::ui::{ACCENT, ERR, FG, MUTED, OK, WARN};
use crate::watch::{ErrorEntry, WatchEntry, WatchEntryKind};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Wrap};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogsSubView {
    Watch,
    Errors,
    History,
}

pub struct LogsState {
    pub sub_view: LogsSubView,

    // Watch
    pub watch_entries: Vec<WatchEntry>,
    pub watch_selected: usize,
    pub watch_paused: bool,

    // Errors
    pub errors: Vec<ErrorEntry>,
    pub errors_last: usize,
    pub errors_watch: bool,
    pub errors_scroll: u16,
    pub errors_msg: Option<String>,

    // History / Show
    pub conversations: Vec<ActivitySummary>,
    pub conv_selected: usize,
    pub conv_detail: Option<ConversationDetail>,
    pub conv_error: Option<String>,
    pub show_follow: bool,
    pub show_history: bool,
    pub show_reasoning: bool,
    pub detail_focus: bool,
    pub detail_scroll: u16,
}

impl Default for LogsState {
    fn default() -> Self {
        Self {
            sub_view: LogsSubView::Watch,
            watch_entries: Vec::new(),
            watch_selected: 0,
            watch_paused: false,
            errors: Vec::new(),
            errors_last: 10,
            errors_watch: false,
            errors_scroll: 0,
            errors_msg: None,
            conversations: Vec::new(),
            conv_selected: 0,
            conv_detail: None,
            conv_error: None,
            show_follow: false,
            show_history: true,
            show_reasoning: true,
            detail_focus: false,
            detail_scroll: 0,
        }
    }
}

pub fn render(f: &mut Frame, area: Rect, state: &LogsState) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(5)])
        .split(area);

    render_subview_bar(f, chunks[0], state);
    match state.sub_view {
        LogsSubView::Watch => render_watch(f, chunks[1], state),
        LogsSubView::Errors => render_errors(f, chunks[1], state),
        LogsSubView::History => render_history(f, chunks[1], state),
    }
}

fn render_subview_bar(f: &mut Frame, area: Rect, state: &LogsState) {
    let item = |label: &str, active: bool| {
        if active {
            Span::styled(
                format!(" [{label}] "),
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
            )
        } else {
            Span::styled(format!("  {label}  "), Style::default().fg(MUTED))
        }
    };
    let line = Line::from(vec![
        item("w Watch", state.sub_view == LogsSubView::Watch),
        item("e Errors", state.sub_view == LogsSubView::Errors),
        item("h History/Show", state.sub_view == LogsSubView::History),
    ]);
    f.render_widget(Paragraph::new(line), area);
}

fn render_watch(f: &mut Frame, area: Rect, state: &LogsState) {
    let status = if state.watch_paused {
        "PAUSED (p resume)"
    } else {
        "live (p pause · Enter inspect #ID)"
    };
    let block = Block::default()
        .title(format!(" Live Request Watch — {status} "))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(if state.watch_paused { WARN } else { MUTED }));

    if state.watch_entries.is_empty() {
        f.render_widget(
            Paragraph::new(" Waiting for /api/events from llama-swap...")
                .block(block)
                .style(Style::default().fg(MUTED)),
            area,
        );
        return;
    }

    let items: Vec<ListItem> = state
        .watch_entries
        .iter()
        .map(|e| {
            let (sym, col) = match e.kind {
                WatchEntryKind::ModelStatus => ("◆", ACCENT),
                WatchEntryKind::InflightStart => ("→", WARN),
                WatchEntryKind::InflightLong => ("…", WARN),
                WatchEntryKind::FinishedOk => ("✓", OK),
                WatchEntryKind::FinishedError => ("✗", ERR),
                WatchEntryKind::Info => ("·", MUTED),
            };
            let mut lines = vec![Line::from(vec![
                Span::styled(format!("{sym} "), Style::default().fg(col)),
                Span::styled(format!("{} ", e.time), Style::default().fg(MUTED)),
                Span::raw(e.summary.clone()),
            ])];
            for dl in &e.detail_lines {
                lines.push(Line::from(Span::styled(
                    format!("    {dl}"),
                    Style::default().fg(MUTED),
                )));
            }
            ListItem::new(lines)
        })
        .collect();

    let list = List::new(items)
        .block(block)
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED));

    let mut ls = ListState::default();
    ls.select(Some(
        state
            .watch_selected
            .min(state.watch_entries.len().saturating_sub(1)),
    ));
    f.render_stateful_widget(list, area, &mut ls);
}

fn render_errors(f: &mut Frame, area: Rect, state: &LogsState) {
    let w_badge = if state.errors_watch {
        "watch: ON"
    } else {
        "watch: off"
    };
    let block = Block::default()
        .title(format!(
            " Errors (last {} · {w_badge} · +/- limit · W watch · r refresh) ",
            state.errors_last
        ))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(MUTED));

    if let Some(ref msg) = state.errors_msg {
        f.render_widget(
            Paragraph::new(format!(" {msg}"))
                .wrap(Wrap { trim: false })
                .block(block)
                .style(Style::default().fg(WARN)),
            area,
        );
        return;
    }

    if state.errors.is_empty() {
        f.render_widget(
            Paragraph::new(" No failed requests in llama-swap's recent history.")
                .block(block)
                .style(Style::default().fg(OK)),
            area,
        );
        return;
    }

    let wrap_w = area.width.saturating_sub(6).max(20) as usize;
    let mut lines: Vec<Line<'static>> = Vec::new();
    for err in &state.errors {
        lines.push(Line::from(vec![
            Span::styled("✗ ", Style::default().fg(ERR).add_modifier(Modifier::BOLD)),
            Span::styled(format!("{} ", err.time), Style::default().fg(MUTED)),
            Span::styled(
                err.explanation.header.clone(),
                Style::default().fg(ERR).add_modifier(Modifier::BOLD),
            ),
        ]));
        for l in wrap_text(
            &format!("Server said: {}", err.explanation.server_said),
            wrap_w,
        ) {
            lines.push(Line::from(Span::styled(
                format!("   {l}"),
                Style::default().fg(MUTED),
            )));
        }
        for l in wrap_text(&format!("Why: {}", err.explanation.why), wrap_w) {
            lines.push(Line::from(format!("   {l}")));
        }
        for l in wrap_text(&format!("Fix: {}", err.explanation.fix), wrap_w) {
            lines.push(Line::from(Span::styled(
                format!("   {l}"),
                Style::default().fg(ACCENT),
            )));
        }
        lines.push(Line::from(""));
    }

    f.render_widget(
        Paragraph::new(lines)
            .block(block)
            .scroll((state.errors_scroll, 0)),
        area,
    );
}

fn render_history(f: &mut Frame, area: Rect, state: &LogsState) {
    let dir = if area.width < 100 {
        Direction::Vertical
    } else {
        Direction::Horizontal
    };
    let constraints = if area.width < 100 {
        [Constraint::Percentage(38), Constraint::Percentage(62)]
    } else {
        [Constraint::Percentage(38), Constraint::Percentage(62)]
    };
    let panes = Layout::default()
        .direction(dir)
        .constraints(constraints)
        .split(area);

    let list_border = if !state.detail_focus { ACCENT } else { MUTED };
    let f_tag = if state.show_follow {
        "follow:ON"
    } else {
        "follow:off"
    };
    let list_block = Block::default()
        .title(format!(" Requests ({f_tag} · F/r/g/G) "))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(list_border));

    if let Some(ref err) = state.conv_error {
        f.render_widget(
            Paragraph::new(format!(" {err}"))
                .wrap(Wrap { trim: false })
                .block(list_block)
                .style(Style::default().fg(WARN)),
            panes[0],
        );
    } else if state.conversations.is_empty() {
        f.render_widget(
            Paragraph::new(" No requests yet. Press 'r' to refresh.")
                .block(list_block)
                .style(Style::default().fg(MUTED)),
            panes[0],
        );
    } else {
        let max_w = panes[0].width.saturating_sub(4) as usize;
        let items: Vec<ListItem> = state
            .conversations
            .iter()
            .map(|c| {
                let (mark, col) = if c.status < 400 {
                    ("✓", OK)
                } else {
                    ("✗", ERR)
                };
                let s = format!(
                    "#{id} {} {} · {}s",
                    c.time,
                    c.model,
                    format!("{:.1}", c.duration_s),
                    id = c.id
                );
                ListItem::new(Line::from(vec![
                    Span::styled(format!("{mark} "), Style::default().fg(col)),
                    Span::raw(truncate_display(&s, max_w.saturating_sub(2))),
                ]))
            })
            .collect();
        let list = List::new(items)
            .block(list_block)
            .highlight_style(Style::default().fg(ACCENT).add_modifier(Modifier::BOLD))
            .highlight_symbol("▸ ");
        let mut ls = ListState::default();
        ls.select(Some(
            state
                .conv_selected
                .min(state.conversations.len().saturating_sub(1)),
        ));
        f.render_stateful_widget(list, panes[0], &mut ls);
    }

    let detail_border = if state.detail_focus { ACCENT } else { MUTED };
    let h_tag = if state.show_history {
        "H:all"
    } else {
        "H:last"
    };
    let r_tag = if state.show_reasoning {
        "R:on"
    } else {
        "R:off"
    };
    let detail_block = Block::default()
        .title(format!(" Detail ({h_tag} · {r_tag} · Space focus) "))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(detail_border));

    let Some(ref d) = state.conv_detail else {
        f.render_widget(
            Paragraph::new(" Select a request to inspect its capture.")
                .block(detail_block)
                .style(Style::default().fg(MUTED)),
            panes[1],
        );
        return;
    };

    let wrap_w = panes[1].width.saturating_sub(6).max(20) as usize;
    let mut lines: Vec<Line<'static>> = Vec::new();
    let s = &d.summary;
    let mark_col = if s.status < 400 { OK } else { ERR };
    lines.push(Line::from(vec![
        Span::styled(
            format!("{} #{}", if s.status < 400 { "✓" } else { "✗" }, s.id),
            Style::default().fg(mark_col).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" {} {} · ", s.time, s.src),
            Style::default().fg(MUTED),
        ),
        Span::styled(
            s.model.clone(),
            Style::default().add_modifier(Modifier::BOLD),
        ),
        Span::raw(format!(
            " · in {} · out {} · {:.1}s",
            s.input_tokens
                .map(|n| n.to_string())
                .unwrap_or_else(|| "?".into()),
            s.output_tokens
                .map(|n| n.to_string())
                .unwrap_or_else(|| "?".into()),
            s.duration_s
        )),
    ]));

    if !d.has_capture {
        lines.push(Line::from(Span::styled(
            "  (no stored copy: too large or evicted from capture buffer)",
            Style::default().fg(MUTED),
        )));
    } else {
        if !d.settings.is_empty() {
            lines.push(Line::from(Span::styled(
                format!("  settings: {}", d.settings.join(", ")),
                Style::default().fg(MUTED),
            )));
        }
        let msgs: Vec<_> = if state.show_history {
            d.messages.iter().collect()
        } else {
            d.messages
                .iter()
                .filter(|m| m.role == "user")
                .last()
                .into_iter()
                .collect()
        };
        if !state.show_history && d.messages.len() > 1 {
            lines.push(Line::from(Span::styled(
                format!(
                    "  ({} earlier messages hidden — press H to show)",
                    d.messages.len() - 1
                ),
                Style::default().fg(MUTED),
            )));
        }
        for m in msgs {
            let role_col = match m.role.as_str() {
                "user" => WARN,
                "system" | "tool" => MUTED,
                _ => FG,
            };
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                format!("  {}", m.role),
                Style::default().fg(role_col).add_modifier(Modifier::BOLD),
            )));
            if m.body.is_empty() {
                lines.push(Line::from(Span::styled(
                    "    (empty)",
                    Style::default().fg(MUTED),
                )));
            } else {
                for l in wrap_text(&m.body, wrap_w) {
                    lines.push(Line::from(Span::styled(
                        format!("    {l}"),
                        Style::default().fg(role_col),
                    )));
                }
            }
        }
        if !d.reasoning.is_empty() {
            lines.push(Line::from(""));
            if state.show_reasoning {
                lines.push(Line::from(Span::styled(
                    "  reasoning",
                    Style::default().fg(MUTED).add_modifier(Modifier::BOLD),
                )));
                for l in wrap_text(&d.reasoning, wrap_w) {
                    lines.push(Line::from(Span::styled(
                        format!("    {l}"),
                        Style::default().fg(MUTED),
                    )));
                }
            } else {
                lines.push(Line::from(Span::styled(
                    format!(
                        "  (reasoning hidden: {} chars — press R to show)",
                        d.reasoning.chars().count()
                    ),
                    Style::default().fg(MUTED),
                )));
            }
        }
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "  answer",
            Style::default().fg(OK).add_modifier(Modifier::BOLD),
        )));
        if d.answer.is_empty() {
            lines.push(Line::from(Span::styled(
                "    (no text)",
                Style::default().fg(MUTED),
            )));
        } else {
            for l in wrap_text(&d.answer, wrap_w) {
                lines.push(Line::from(format!("    {l}")));
            }
        }
        for (name, args) in &d.tool_calls {
            lines.push(Line::from(Span::styled(
                format!("    [tool call: {name}({args})]"),
                Style::default().fg(ACCENT),
            )));
        }
    }

    f.render_widget(
        Paragraph::new(lines)
            .block(detail_block)
            .wrap(Wrap { trim: false })
            .scroll((state.detail_scroll, 0)),
        panes[1],
    );
}
