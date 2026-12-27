use crate::api::fmt_num;
use crate::eval::{BenchRunResult, DEFAULT_PAIRS, EvalItemRow, EvalSummaryRow};
use crate::tui::text::wrap_text;
use crate::tui::ui::{ACCENT, ERR, FG, MUTED, OK, WARN};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Gauge, Paragraph, Row, Table, Wrap};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BenchEvalSubView {
    Bench,
    Eval,
}

pub const EVAL_SUITES: &[&str] = &["all", "coding", "chat", "translation"];

pub struct StepPauseState {
    pub index: usize,
    pub total: usize,
    pub name: String,
    pub output_preview: String,
    pub test_log: String,
}

pub struct BenchEvalState {
    pub sub_view: BenchEvalSubView,

    // Bench
    pub bench_model: String,
    pub bench_running: bool,
    pub bench_status: String,
    pub bench_results: Vec<BenchRunResult>,
    pub bench_error: Option<String>,

    // Eval config
    pub eval_suite_idx: usize,
    pub eval_selected_models: Vec<String>,
    pub eval_model_cursor: usize,
    pub eval_judge: Option<String>,
    pub eval_pairs: Vec<bool>, // indexed into DEFAULT_PAIRS
    pub eval_pair_cursor: usize,
    pub eval_fast: bool,
    pub eval_no_run: bool,
    pub eval_step: bool,
    pub eval_config_section: usize, // 0=suite/flags, 1=models, 2=pairs

    // Eval runtime
    pub eval_running: bool,
    pub eval_status: String,
    pub eval_done: usize,
    pub eval_total: usize,
    pub eval_items: Vec<EvalItemRow>,
    pub eval_summary: Vec<EvalSummaryRow>,
    pub eval_report_path: Option<String>,
    pub eval_error: Option<String>,
    pub eval_scroll: u16,
    pub eval_step_pause: Option<StepPauseState>,
}

impl BenchEvalState {
    pub fn new(default_model: String) -> Self {
        Self {
            sub_view: BenchEvalSubView::Bench,
            bench_model: default_model.clone(),
            bench_running: false,
            bench_status: String::new(),
            bench_results: Vec::new(),
            bench_error: None,
            eval_suite_idx: 0,
            eval_selected_models: vec![default_model],
            eval_model_cursor: 0,
            eval_judge: None,
            eval_pairs: vec![true; DEFAULT_PAIRS.len()],
            eval_pair_cursor: 0,
            eval_fast: false,
            eval_no_run: false,
            eval_step: false,
            eval_config_section: 0,
            eval_running: false,
            eval_status: String::new(),
            eval_done: 0,
            eval_total: 0,
            eval_items: Vec::new(),
            eval_summary: Vec::new(),
            eval_report_path: None,
            eval_error: None,
            eval_scroll: 0,
            eval_step_pause: None,
        }
    }

    pub fn selected_pairs(&self) -> Vec<String> {
        DEFAULT_PAIRS
            .iter()
            .enumerate()
            .filter_map(|(i, p)| {
                if *self.eval_pairs.get(i).unwrap_or(&false) {
                    Some((*p).to_string())
                } else {
                    None
                }
            })
            .collect()
    }
}

pub fn render(
    f: &mut Frame,
    area: Rect,
    state: &BenchEvalState,
    installed_models: &[String],
    spinner: char,
) {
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
            item("b Bench", state.sub_view == BenchEvalSubView::Bench),
            item("e Eval", state.sub_view == BenchEvalSubView::Eval),
        ])),
        chunks[0],
    );

    match state.sub_view {
        BenchEvalSubView::Bench => render_bench(f, chunks[1], state, spinner),
        BenchEvalSubView::Eval => render_eval(f, chunks[1], state, installed_models, spinner),
    }
}

fn render_bench(f: &mut Frame, area: Rect, state: &BenchEvalState, spinner: char) {
    let wrap_w = area.width.saturating_sub(2).max(10) as usize;
    let mut header_lines = vec![Line::from(vec![
        Span::styled(" Model: ", Style::default().fg(MUTED)),
        Span::styled(
            state.bench_model.clone(),
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            "   (m pick model · r run · Esc cancel)",
            Style::default().fg(MUTED),
        ),
    ])];
    if state.bench_running {
        header_lines.push(Line::from(Span::styled(
            format!(" {spinner} {}", state.bench_status),
            Style::default().fg(ACCENT),
        )));
    } else if let Some(ref e) = state.bench_error {
        for l in wrap_text(&format!(" Error: {e}"), wrap_w) {
            header_lines.push(Line::from(Span::styled(l, Style::default().fg(ERR))));
        }
    } else {
        header_lines.push(Line::from(Span::styled(
            " Press 'r' or Enter to run (2 passes, prompt reading + writing speed).",
            Style::default().fg(MUTED),
        )));
    }
    let header_h = (2 + header_lines.len() as u16)
        .min((area.height / 2).max(4))
        .max(4);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(header_h), Constraint::Min(6)])
        .split(area);

    f.render_widget(
        Paragraph::new(header_lines).wrap(Wrap { trim: false }).block(
            Block::default()
                .title(" Speed Benchmark ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(MUTED)),
        ),
        chunks[0],
    );

    let dir = if chunks[1].width < 80 {
        Direction::Vertical
    } else {
        Direction::Horizontal
    };
    let cols = Layout::default()
        .direction(dir)
        .constraints([Constraint::Ratio(1, 2), Constraint::Ratio(1, 2)])
        .split(chunks[1]);

    for idx in 0..2 {
        let run_num = idx + 1;
        let title = if run_num == 1 {
            " Run 1 (includes load) "
        } else {
            " Run 2 (warm) "
        };
        let block = Block::default()
            .title(title)
            .borders(Borders::ALL)
            .border_style(Style::default().fg(MUTED));

        if let Some(res) = state.bench_results.iter().find(|r| r.run == run_num) {
            let mut lines = vec![
                Line::from(vec![
                    Span::styled(" Reading speed: ", Style::default().fg(MUTED)),
                    Span::styled(
                        format!("{} tok/s", fmt_num(res.reading_tps.round() as u64)),
                        Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
                    ),
                ]),
                Line::from(vec![
                    Span::styled(" Writing speed: ", Style::default().fg(MUTED)),
                    Span::styled(
                        format!("{:.1} tok/s", res.writing_tps),
                        Style::default().fg(OK).add_modifier(Modifier::BOLD),
                    ),
                ]),
            ];
            if run_num == 1 {
                lines.push(Line::from(vec![
                    Span::styled(" First output:  ", Style::default().fg(MUTED)),
                    Span::raw(format!("{:.1}s", res.t_load)),
                ]));
            }
            f.render_widget(Paragraph::new(lines).block(block), cols[idx]);
        } else {
            f.render_widget(
                Paragraph::new(" —")
                    .block(block)
                    .style(Style::default().fg(MUTED)),
                cols[idx],
            );
        }
    }
}

fn render_eval(
    f: &mut Frame,
    area: Rect,
    state: &BenchEvalState,
    installed_models: &[String],
    spinner: char,
) {
    let show_step = state.eval_step_pause.is_some();
    let wrap_w = area.width.saturating_sub(2).max(10) as usize;
    let err_extra = state
        .eval_error
        .as_ref()
        .map(|e| wrap_text(&format!(" Error: {e}"), wrap_w).len() as u16)
        .unwrap_or(0);
    let base_cfg_h: u16 = if area.width < 100 { 9 } else { 7 };
    let cfg_h = (base_cfg_h + err_extra).min((area.height / 2).max(base_cfg_h));
    let mut constraints = vec![Constraint::Length(cfg_h)];
    if state.eval_running || state.eval_total > 0 {
        constraints.push(Constraint::Length(3));
    }
    constraints.push(Constraint::Min(5));
    if show_step {
        constraints.push(Constraint::Length(6));
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .split(area);

    let suite = EVAL_SUITES[state.eval_suite_idx % EVAL_SUITES.len()];
    let judge_s = state.eval_judge.as_deref().unwrap_or("(self)");
    let flags_line = Line::from(vec![
        Span::styled(" Suite (s): ", Style::default().fg(MUTED)),
        Span::styled(
            suite,
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" · Judge (J): ", Style::default().fg(MUTED)),
        Span::raw(judge_s),
        Span::styled(" · ", Style::default().fg(MUTED)),
        Span::styled(
            if state.eval_fast {
                "[x] fast (f)"
            } else {
                "[ ] fast (f)"
            },
            Style::default().fg(if state.eval_fast { ACCENT } else { FG }),
        ),
        Span::raw(" "),
        Span::styled(
            if state.eval_no_run {
                "[x] no-run (N)"
            } else {
                "[ ] no-run (N)"
            },
            Style::default().fg(if state.eval_no_run { OK } else { WARN }),
        ),
        Span::raw(" "),
        Span::styled(
            if state.eval_step {
                "[x] step (S)"
            } else {
                "[ ] step (S)"
            },
            Style::default().fg(if state.eval_step { ACCENT } else { FG }),
        ),
    ]);

    let sec_marker = |s: usize| {
        if state.eval_config_section == s {
            ACCENT
        } else {
            MUTED
        }
    };
    let models_str: Vec<String> = installed_models
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let checked = state.eval_selected_models.contains(m);
            let cur = state.eval_config_section == 1 && state.eval_model_cursor == i;
            let mark = if checked { "x" } else { " " };
            if cur {
                format!(">[{}]{m}", mark)
            } else {
                format!("[{}]{m}", mark)
            }
        })
        .collect();
    let pairs_str: Vec<String> = DEFAULT_PAIRS
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let checked = *state.eval_pairs.get(i).unwrap_or(&false);
            let cur = state.eval_config_section == 2 && state.eval_pair_cursor == i;
            let mark = if checked { "x" } else { " " };
            if cur {
                format!(">[{}]{p}", mark)
            } else {
                format!("[{}]{p}", mark)
            }
        })
        .collect();

    let mut cfg_lines = vec![
        flags_line,
        Line::from(vec![
            Span::styled(" Models: ", Style::default().fg(sec_marker(1))),
            Span::raw(if models_str.is_empty() {
                state.eval_selected_models.join(", ")
            } else {
                models_str.join("  ")
            }),
        ]),
        Line::from(vec![
            Span::styled(" Pairs:  ", Style::default().fg(sec_marker(2))),
            Span::raw(pairs_str.join("  ")),
        ]),
    ];
    if !state.eval_no_run && (suite == "all" || suite == "coding") {
        cfg_lines.push(Line::from(Span::styled(
            " Note: coding tests run generated Python locally via python3 -I with rlimits (not a full sandbox). Press N for --no-run.",
            Style::default().fg(WARN),
        )));
    }
    if let Some(ref p) = state.eval_report_path {
        cfg_lines.push(Line::from(Span::styled(
            format!(" Report: {p}"),
            Style::default().fg(OK),
        )));
    }
    if let Some(ref e) = state.eval_error {
        cfg_lines.push(Line::from(Span::styled(
            format!(" Error: {e}"),
            Style::default().fg(ERR),
        )));
    }

    let cfg_title = if state.eval_running {
        format!(" {spinner} Eval Running (Esc stop & write report) ")
    } else {
        " Eval Config (r run · v switch section · Space toggle · h/l move) ".into()
    };
    f.render_widget(
        Paragraph::new(cfg_lines).wrap(Wrap { trim: false }).block(
            Block::default()
                .title(cfg_title)
                .borders(Borders::ALL)
                .border_style(Style::default().fg(MUTED)),
        ),
        chunks[0],
    );

    let mut ci = 1;
    if state.eval_running || state.eval_total > 0 {
        let ratio = if state.eval_total > 0 {
            (state.eval_done as f64 / state.eval_total as f64).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let label = format!(
            "[{}/{}] {}",
            state.eval_done, state.eval_total, state.eval_status
        );
        f.render_widget(
            Gauge::default()
                .block(
                    Block::default()
                        .title(" Progress ")
                        .borders(Borders::ALL)
                        .border_style(Style::default().fg(if state.eval_running {
                            ACCENT
                        } else {
                            MUTED
                        })),
                )
                .gauge_style(Style::default().fg(ACCENT))
                .ratio(ratio)
                .label(label),
            chunks[ci],
        );
        ci += 1;
    }

    let results_area = chunks[ci];
    ci += 1;
    let res_split = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length((state.eval_summary.len() as u16 + 3).min(8)),
            Constraint::Min(4),
        ])
        .split(results_area);

    // Summary comparison table
    let s_header = Row::new(["MODEL", "CODING", "CHAT", "TRANSLATION", "TOK/S", "ERR"])
        .style(Style::default().fg(MUTED).add_modifier(Modifier::BOLD));
    let s_rows: Vec<Row> = state
        .eval_summary
        .iter()
        .map(|s| {
            Row::new([
                s.model.clone(),
                s.coding.clone(),
                s.chat.clone(),
                s.translation.clone(),
                s.tps.clone(),
                s.errors.to_string(),
            ])
        })
        .collect();
    f.render_widget(
        Table::new(
            s_rows,
            [
                Constraint::Percentage(34),
                Constraint::Length(12),
                Constraint::Length(12),
                Constraint::Length(12),
                Constraint::Length(7),
                Constraint::Length(5),
            ],
        )
        .header(s_header)
        .block(
            Block::default()
                .title(" Summary ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(MUTED)),
        ),
        res_split[0],
    );

    // Per-item results
    let i_header = Row::new(["KIND", "NAME", "MODEL", "TOK/S", "SECS", "VERDICT"])
        .style(Style::default().fg(MUTED).add_modifier(Modifier::BOLD));
    let skip = state.eval_scroll as usize;
    let i_rows: Vec<Row> = state
        .eval_items
        .iter()
        .skip(skip)
        .map(|it| {
            let v_col = match it.is_ok {
                Some(true) => OK,
                Some(false) => ERR,
                None => FG,
            };
            Row::new(vec![
                ratatui::widgets::Cell::from(it.kind.clone()),
                ratatui::widgets::Cell::from(it.name.clone()),
                ratatui::widgets::Cell::from(it.model.clone()),
                ratatui::widgets::Cell::from(format!("{:.1}", it.tps)),
                ratatui::widgets::Cell::from(format!("{:.1}", it.secs)),
                ratatui::widgets::Cell::from(it.verdict.clone()).style(Style::default().fg(v_col)),
            ])
        })
        .collect();
    f.render_widget(
        Table::new(
            i_rows,
            [
                Constraint::Length(11),
                Constraint::Length(16),
                Constraint::Percentage(28),
                Constraint::Length(6),
                Constraint::Length(6),
                Constraint::Min(12),
            ],
        )
        .header(i_header)
        .block(
            Block::default()
                .title(format!(" Items ({}) ", state.eval_items.len()))
                .borders(Borders::ALL)
                .border_style(Style::default().fg(MUTED)),
        ),
        res_split[1],
    );

    if let Some(ref sp) = state.eval_step_pause {
        let step_area = chunks[ci];
        let mut slines = vec![Line::from(Span::styled(
            format!(
                " Step [{}/{}] {} — Enter: next test · Esc: stop and write report",
                sp.index, sp.total, sp.name
            ),
            Style::default().fg(WARN).add_modifier(Modifier::BOLD),
        ))];
        for l in sp.output_preview.lines().take(2) {
            slines.push(Line::from(format!(" {l}")));
        }
        if !sp.test_log.is_empty() {
            for l in sp.test_log.lines().take(2) {
                slines.push(Line::from(Span::styled(
                    format!(" {l}"),
                    Style::default().fg(MUTED),
                )));
            }
        }
        f.render_widget(
            Paragraph::new(slines).wrap(Wrap { trim: false }).block(
                Block::default()
                    .title(" Step Pause ")
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(WARN)),
            ),
            step_area,
        );
    }
}
