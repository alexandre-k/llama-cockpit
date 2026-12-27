use crate::tui::text::{TextInput, wrap_text};
use crate::tui::ui::{ACCENT, ERR, FG, MUTED, OK, WARN};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnalyzeOcrSubView {
    Analyze,
    Ocr,
}

pub const LANG_PRESETS: &[&str] = &[
    "the same language as the article",
    "ja",
    "en",
    "fr",
    "de",
    "es",
    "zh",
    "ko",
];

pub const OCR_MODES: &[&str] = &["text", "formula", "table", "latex"];

pub struct AnalyzeOcrState {
    pub sub_view: AnalyzeOcrSubView,

    // Analyze form (0=source, 1=lang, 2=model, 3=fast, 4=show_thinking, 5=host, 6=run)
    pub a_field: usize,
    pub a_source: TextInput,
    pub a_lang: TextInput,
    pub a_model: TextInput,
    pub a_fast: bool,
    pub a_show_thinking: bool,
    pub a_host: TextInput,
    pub a_running: bool,
    pub a_status: String,
    pub a_reasoning: String,
    pub a_output: String,
    pub a_summary: String,
    pub a_saved_path: Option<String>,
    pub a_error: Option<String>,
    pub a_scroll: u16,

    // OCR form (0=image, 1=mode, 2=split, 3=crop, 4=model, 5=max_tokens, 6=out, 7=run)
    pub o_field: usize,
    pub o_image: TextInput,
    pub o_mode_idx: usize,
    pub o_split: TextInput,
    pub o_crop: TextInput,
    pub o_model: TextInput,
    pub o_max_tokens: TextInput,
    pub o_out: TextInput,
    pub o_running: bool,
    pub o_status: String,
    pub o_output: String,
    pub o_stuck: bool,
    pub o_saved_path: Option<String>,
    pub o_error: Option<String>,
    pub o_scroll: u16,
}

impl Default for AnalyzeOcrState {
    fn default() -> Self {
        Self {
            sub_view: AnalyzeOcrSubView::Analyze,
            a_field: 0,
            a_source: TextInput::default(),
            a_lang: TextInput::new("the same language as the article"),
            a_model: TextInput::default(),
            a_fast: false,
            a_show_thinking: false,
            a_host: TextInput::default(),
            a_running: false,
            a_status: String::new(),
            a_reasoning: String::new(),
            a_output: String::new(),
            a_summary: String::new(),
            a_saved_path: None,
            a_error: None,
            a_scroll: 0,
            o_field: 0,
            o_image: TextInput::default(),
            o_mode_idx: 0,
            o_split: TextInput::new("auto"),
            o_crop: TextInput::default(),
            o_model: TextInput::default(),
            o_max_tokens: TextInput::new("4096"),
            o_out: TextInput::default(),
            o_running: false,
            o_status: String::new(),
            o_output: String::new(),
            o_stuck: false,
            o_saved_path: None,
            o_error: None,
            o_scroll: 0,
        }
    }
}

impl AnalyzeOcrState {
    pub fn active_text_input_mut(&mut self) -> Option<&mut TextInput> {
        match self.sub_view {
            AnalyzeOcrSubView::Analyze => match self.a_field {
                0 => Some(&mut self.a_source),
                1 => Some(&mut self.a_lang),
                2 => Some(&mut self.a_model),
                5 => Some(&mut self.a_host),
                _ => None,
            },
            AnalyzeOcrSubView::Ocr => match self.o_field {
                0 => Some(&mut self.o_image),
                2 => Some(&mut self.o_split),
                3 => Some(&mut self.o_crop),
                4 => Some(&mut self.o_model),
                5 => Some(&mut self.o_max_tokens),
                6 => Some(&mut self.o_out),
                _ => None,
            },
        }
    }
}

pub fn render(f: &mut Frame, area: Rect, state: &AnalyzeOcrState, editing: bool, spinner: char) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(6)])
        .split(area);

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
    f.render_widget(
        Paragraph::new(Line::from(vec![
            item("a Analyze", state.sub_view == AnalyzeOcrSubView::Analyze),
            item("o OCR", state.sub_view == AnalyzeOcrSubView::Ocr),
        ])),
        chunks[0],
    );

    match state.sub_view {
        AnalyzeOcrSubView::Analyze => render_analyze(f, chunks[1], state, editing, spinner),
        AnalyzeOcrSubView::Ocr => render_ocr(f, chunks[1], state, editing, spinner),
    }
}

fn form_line(
    idx: usize,
    selected: usize,
    editing: bool,
    label: &str,
    val: &str,
    hint: &str,
) -> Line<'static> {
    let active = idx == selected;
    let marker = if active { "▸ " } else { "  " };
    let l_style = if active {
        Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(MUTED)
    };
    let cursor = if active && editing { "▏" } else { "" };
    let v_str = if val.is_empty() && !hint.is_empty() {
        Span::styled(hint.to_string(), Style::default().fg(MUTED))
    } else {
        Span::raw(format!("{val}{cursor}"))
    };
    Line::from(vec![
        Span::styled(marker, l_style),
        Span::styled(format!("{label:<14}"), l_style),
        v_str,
    ])
}

fn render_analyze(
    f: &mut Frame,
    area: Rect,
    state: &AnalyzeOcrState,
    editing: bool,
    spinner: char,
) {
    let dir = if area.width < 100 {
        Direction::Vertical
    } else {
        Direction::Horizontal
    };
    let panes = Layout::default()
        .direction(dir)
        .constraints(if area.width < 100 {
            [Constraint::Length(9), Constraint::Min(5)]
        } else {
            [Constraint::Length(42), Constraint::Min(20)]
        })
        .split(area);

    let model_disp = if state.a_model.is_empty() {
        "(default)"
    } else {
        state.a_model.value()
    };
    let lines = vec![
        form_line(
            0,
            state.a_field,
            editing,
            "Source",
            state.a_source.value(),
            "file path or URL",
        ),
        form_line(
            1,
            state.a_field,
            editing,
            "Lang (Space)",
            state.a_lang.value(),
            "",
        ),
        form_line(2, state.a_field, editing, "Model (m)", model_disp, ""),
        form_line(
            3,
            state.a_field,
            editing,
            "Fast",
            if state.a_fast {
                "[x] :fast"
            } else {
                "[ ] thinking on"
            },
            "",
        ),
        form_line(
            4,
            state.a_field,
            editing,
            "Show think",
            if state.a_show_thinking {
                "[x] shown"
            } else {
                "[ ] hidden"
            },
            "",
        ),
        form_line(
            5,
            state.a_field,
            editing,
            "Host",
            state.a_host.value(),
            "(local default)",
        ),
        Line::from(vec![
            Span::styled(
                if state.a_field == 6 { "▸ " } else { "  " },
                Style::default().fg(if state.a_field == 6 { ACCENT } else { MUTED }),
            ),
            Span::styled(
                if state.a_running {
                    format!("[ {spinner} Running — Esc cancel ]")
                } else {
                    "[ Run Analyze (Enter / R) ]".to_string()
                },
                Style::default()
                    .fg(if state.a_running { WARN } else { OK })
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
    ];

    f.render_widget(
        Paragraph::new(lines).block(
            Block::default()
                .title(" Analyze Options ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(MUTED)),
        ),
        panes[0],
    );

    let out_title = if state.a_running {
        format!(" {spinner} Output — {} ", state.a_status)
    } else if let Some(ref p) = state.a_saved_path {
        format!(" Output (saved: {p}) ")
    } else {
        " Output ".into()
    };
    let out_block = Block::default()
        .title(out_title)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(if state.a_error.is_some() { ERR } else { MUTED }));
    let inner = out_block.inner(panes[1]);
    f.render_widget(out_block, panes[1]);

    let wrap_w = inner.width.saturating_sub(2).max(12) as usize;
    let mut out_lines: Vec<Line<'static>> = Vec::new();
    if let Some(ref err) = state.a_error {
        for l in wrap_text(&format!("Error: {err}"), wrap_w) {
            out_lines.push(Line::from(Span::styled(l, Style::default().fg(ERR))));
        }
    }
    if state.a_show_thinking && !state.a_reasoning.is_empty() {
        out_lines.push(Line::from(Span::styled(
            "reasoning:",
            Style::default().fg(MUTED),
        )));
        for l in wrap_text(&state.a_reasoning, wrap_w) {
            out_lines.push(Line::from(Span::styled(l, Style::default().fg(MUTED))));
        }
        out_lines.push(Line::from(""));
    }
    if !state.a_output.is_empty() {
        for l in wrap_text(&state.a_output, wrap_w) {
            out_lines.push(Line::from(Span::styled(l, Style::default().fg(FG))));
        }
    } else if state.a_error.is_none() && !state.a_running {
        out_lines.push(Line::from(Span::styled(
            "Enter a file path or article URL and press Run.",
            Style::default().fg(MUTED),
        )));
    }
    if !state.a_summary.is_empty() {
        out_lines.push(Line::from(""));
        for l in state.a_summary.lines() {
            out_lines.push(Line::from(Span::styled(
                l.to_string(),
                Style::default().fg(MUTED),
            )));
        }
    }
    if let Some(ref p) = state.a_saved_path {
        out_lines.push(Line::from(""));
        out_lines.push(Line::from(Span::styled(
            format!("Saved: {p}"),
            Style::default().fg(OK),
        )));
    }

    f.render_widget(Paragraph::new(out_lines).scroll((state.a_scroll, 0)), inner);
}

fn render_ocr(f: &mut Frame, area: Rect, state: &AnalyzeOcrState, editing: bool, spinner: char) {
    let dir = if area.width < 100 {
        Direction::Vertical
    } else {
        Direction::Horizontal
    };
    let panes = Layout::default()
        .direction(dir)
        .constraints(if area.width < 100 {
            [Constraint::Length(10), Constraint::Min(5)]
        } else {
            [Constraint::Length(42), Constraint::Min(20)]
        })
        .split(area);

    let mode = OCR_MODES[state.o_mode_idx % OCR_MODES.len()];
    let model_disp = if state.o_model.is_empty() {
        "(auto)"
    } else {
        state.o_model.value()
    };
    let lines = vec![
        form_line(
            0,
            state.o_field,
            editing,
            "Image",
            state.o_image.value(),
            "path to image",
        ),
        form_line(1, state.o_field, editing, "Mode (Space)", mode, ""),
        form_line(
            2,
            state.o_field,
            editing,
            "Split",
            state.o_split.value(),
            "auto | none | 0.5",
        ),
        form_line(
            3,
            state.o_field,
            editing,
            "Crop",
            state.o_crop.value(),
            "X,Y,W,H (optional)",
        ),
        form_line(4, state.o_field, editing, "Model (m)", model_disp, ""),
        form_line(
            5,
            state.o_field,
            editing,
            "Max tokens",
            state.o_max_tokens.value(),
            "4096",
        ),
        form_line(
            6,
            state.o_field,
            editing,
            "Output (-o)",
            state.o_out.value(),
            "optional .tex/.txt",
        ),
        Line::from(vec![
            Span::styled(
                if state.o_field == 7 { "▸ " } else { "  " },
                Style::default().fg(if state.o_field == 7 { ACCENT } else { MUTED }),
            ),
            Span::styled(
                if state.o_running {
                    format!("[ {spinner} Reading — Esc cancel ]")
                } else {
                    "[ Run OCR (Enter / R) ]".to_string()
                },
                Style::default()
                    .fg(if state.o_running { WARN } else { OK })
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
    ];

    f.render_widget(
        Paragraph::new(lines).block(
            Block::default()
                .title(" OCR Options ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(MUTED)),
        ),
        panes[0],
    );

    let out_title = if state.o_running {
        format!(" {spinner} OCR Output — {} ", state.o_status)
    } else if let Some(ref p) = state.o_saved_path {
        format!(" OCR Output (saved: {p}) ")
    } else {
        " OCR Output ".into()
    };
    let out_block = Block::default()
        .title(out_title)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(if state.o_error.is_some() {
            ERR
        } else if state.o_stuck {
            WARN
        } else {
            MUTED
        }));
    let inner = out_block.inner(panes[1]);
    f.render_widget(out_block, panes[1]);

    let wrap_w = inner.width.saturating_sub(2).max(12) as usize;
    let mut out_lines: Vec<Line<'static>> = Vec::new();
    if state.o_stuck {
        out_lines.push(Line::from(Span::styled(
            "⚠ Loop detected: model got stuck repeating. Try --crop X,Y,W,H, sharper photo, or a vision model.",
            Style::default().fg(WARN).add_modifier(Modifier::BOLD),
        )));
        out_lines.push(Line::from(""));
    }
    if let Some(ref err) = state.o_error {
        for l in wrap_text(&format!("Error: {err}"), wrap_w) {
            out_lines.push(Line::from(Span::styled(l, Style::default().fg(ERR))));
        }
    }
    if !state.o_output.is_empty() {
        for l in wrap_text(&state.o_output, wrap_w) {
            out_lines.push(Line::from(l));
        }
    } else if state.o_error.is_none() && !state.o_running {
        out_lines.push(Line::from(Span::styled(
            "Enter an image path and press Run. Supports auto column splitting and .tex output wrapper.",
            Style::default().fg(MUTED),
        )));
    }
    if let Some(ref p) = state.o_saved_path {
        out_lines.push(Line::from(""));
        out_lines.push(Line::from(Span::styled(
            format!("Saved: {p}"),
            Style::default().fg(OK),
        )));
    }

    f.render_widget(Paragraph::new(out_lines).scroll((state.o_scroll, 0)), inner);
}
