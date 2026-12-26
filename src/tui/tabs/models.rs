use crate::config::{InstalledModelRow, CATALOG};
use crate::hf_advisor::clean_recommendation_text;
use crate::install::{HfRepo, HfRepoFiles};
use crate::orphans::{fmt_gb, CleanupReport};
use crate::tui::app::DownloadProgress;
use crate::tui::text::{truncate_display, TextInput};
use crate::tui::ui::{ACCENT, ERR, FG, MUTED, OK, WARN};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Gauge, Paragraph, Row, Table, TableState, Wrap};
use ratatui::Frame;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelsSubView {
    Installed,
    Catalog,
    HuggingFace,
    Cleanup,
}

impl ModelsSubView {
    pub fn next(self) -> Self {
        match self {
            Self::Installed => Self::Catalog,
            Self::Catalog => Self::HuggingFace,
            Self::HuggingFace => Self::Cleanup,
            Self::Cleanup => Self::Installed,
        }
    }
    pub fn prev(self) -> Self {
        match self {
            Self::Installed => Self::Cleanup,
            Self::Catalog => Self::Installed,
            Self::HuggingFace => Self::Catalog,
            Self::Cleanup => Self::HuggingFace,
        }
    }
}

pub struct ModelsState {
    pub sub_view: ModelsSubView,
    pub installed: Vec<InstalledModelRow>,
    pub installed_sel: usize,
    pub catalog_filter: TextInput,
    pub filtering: bool,
    pub catalog_sel: usize,
    pub catalog_vision: bool,
    pub avail_ram_gb: u64,
    pub cleanup: Option<CleanupReport>,
    pub cleanup_scroll: u16,
    pub job_running: bool,
    pub job_status: String,
    pub job_progress: Option<DownloadProgress>,
    pub hf_query: TextInput,
    pub hf_searching: bool,
    pub hf_repos: Vec<HfRepo>,
    pub hf_repo_sel: usize,
    pub hf_files: Option<HfRepoFiles>,
    pub hf_file_sel: usize,
    pub hf_focus_files: bool,
    pub hf_error: Option<String>,
    pub hf_ai_enabled: bool,
    pub hf_ai_model: Option<String>,
    pub hf_ai_running: bool,
    pub hf_ai_status: String,
    pub hf_ai_answer: String,
    pub hf_ai_error: Option<String>,
    pub hf_ai_picked_repo: Option<String>,
    pub hf_ai_picked_file: Option<String>,
    pub hf_ai_scroll: u16,
}

impl Default for ModelsState {
    fn default() -> Self {
        Self {
            sub_view: ModelsSubView::Installed,
            installed: Vec::new(),
            installed_sel: 0,
            catalog_filter: TextInput::default(),
            filtering: false,
            catalog_sel: 0,
            catalog_vision: false,
            avail_ram_gb: 0,
            cleanup: None,
            cleanup_scroll: 0,
            job_running: false,
            job_status: String::new(),
            job_progress: None,
            hf_query: TextInput::default(),
            hf_searching: false,
            hf_repos: Vec::new(),
            hf_repo_sel: 0,
            hf_files: None,
            hf_file_sel: 0,
            hf_focus_files: false,
            hf_error: None,
            hf_ai_enabled: true,
            hf_ai_model: None,
            hf_ai_running: false,
            hf_ai_status: String::new(),
            hf_ai_answer: String::new(),
            hf_ai_error: None,
            hf_ai_picked_repo: None,
            hf_ai_picked_file: None,
            hf_ai_scroll: 0,
        }
    }
}

impl ModelsState {
    pub fn filtered_catalog_indices(&self) -> Vec<usize> {
        let q = self.catalog_filter.value().trim().to_lowercase();
        CATALOG
            .iter()
            .enumerate()
            .filter(|(_, c)| {
                if q.is_empty() {
                    return true;
                }
                c.name.to_lowercase().contains(&q)
                    || c.file.to_lowercase().contains(&q)
                    || c.what.to_lowercase().contains(&q)
                    || c.repo.to_lowercase().contains(&q)
            })
            .map(|(i, _)| i)
            .collect()
    }
}

pub fn render(f: &mut Frame, area: Rect, state: &ModelsState, spinner: char) {
    let show_job = state.job_running || state.job_progress.is_some() || !state.job_status.is_empty();
    let mut constraints = vec![Constraint::Length(1), Constraint::Min(6)];
    if show_job {
        constraints.push(Constraint::Length(3));
    }
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .split(area);

    render_subview_bar(f, chunks[0], state);
    match state.sub_view {
        ModelsSubView::Installed => render_installed(f, chunks[1], state),
        ModelsSubView::Catalog => render_catalog(f, chunks[1], state),
        ModelsSubView::HuggingFace => render_huggingface(f, chunks[1], state, spinner),
        ModelsSubView::Cleanup => render_cleanup(f, chunks[1], state),
    }
    if show_job {
        render_job_strip(f, chunks[2], state, spinner);
    }
}

fn render_subview_bar(f: &mut Frame, area: Rect, state: &ModelsState) {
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
        item(&format!("Installed ({})", state.installed.len()), state.sub_view == ModelsSubView::Installed),
        item(&format!("Catalog ({})", CATALOG.len()), state.sub_view == ModelsSubView::Catalog),
        item("HuggingFace", state.sub_view == ModelsSubView::HuggingFace),
        item("Cleanup (read-only)", state.sub_view == ModelsSubView::Cleanup),
        Span::styled("  h/l or ←/→ switch", Style::default().fg(MUTED)),
    ]);
    f.render_widget(Paragraph::new(line), area);
}

fn render_installed(f: &mut Frame, area: Rect, state: &ModelsState) {
    let block = Block::default()
        .title(" Installed Models ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(MUTED));

    if state.installed.is_empty() {
        f.render_widget(
            Paragraph::new(" No models found. Switch to Catalog (→) to download one, or press 'r' to rescan.")
                .block(block)
                .style(Style::default().fg(MUTED)),
            area,
        );
        return;
    }

    let header = Row::new(["ID", "FILE", "VISION", "CTX", "FLAGS"])
        .style(Style::default().fg(MUTED).add_modifier(Modifier::BOLD));

    let rows: Vec<Row> = state
        .installed
        .iter()
        .map(|m| {
            let vis = if m.has_vision {
                "vision"
            } else if m.catalog_mmproj.is_some() {
                "+avail"
            } else {
                "-"
            };
            let ctx = if m.is_custom_ctx {
                format!("{}*", m.ctx_size)
            } else {
                m.ctx_size.to_string()
            };
            let flags = if m.is_default { "★ default" } else { "" };
            Row::new([
                m.id.clone(),
                m.file.clone(),
                vis.to_string(),
                ctx,
                flags.to_string(),
            ])
        })
        .collect();

    let widths = if area.width >= 100 {
        vec![
            Constraint::Percentage(32),
            Constraint::Percentage(34),
            Constraint::Length(9),
            Constraint::Length(9),
            Constraint::Length(12),
        ]
    } else {
        vec![
            Constraint::Percentage(40),
            Constraint::Percentage(26),
            Constraint::Length(7),
            Constraint::Length(7),
            Constraint::Length(10),
        ]
    };

    let table = Table::new(rows, widths)
        .header(header)
        .block(block)
        .row_highlight_style(Style::default().fg(ACCENT).add_modifier(Modifier::BOLD))
        .highlight_symbol("▸ ");

    let mut ts = TableState::default();
    ts.select(Some(state.installed_sel.min(state.installed.len().saturating_sub(1))));
    f.render_stateful_widget(table, area, &mut ts);
}

fn render_catalog(f: &mut Frame, area: Rect, state: &ModelsState) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(4)])
        .split(area);

    let filter_border = if state.filtering { ACCENT } else { MUTED };
    let vis_badge = if state.catalog_vision {
        Span::styled("  --vision: ON ", Style::default().fg(OK).add_modifier(Modifier::BOLD))
    } else {
        Span::styled("  --vision: off ", Style::default().fg(MUTED))
    };
    let ram_badge = Span::styled(
        format!("  RAM free: {} GB", state.avail_ram_gb),
        Style::default().fg(MUTED),
    );
    let filter_line = Line::from(vec![
        Span::styled(" / ", Style::default().fg(if state.filtering { ACCENT } else { MUTED })),
        Span::raw(state.catalog_filter.value()),
        if state.filtering {
            Span::styled("▏", Style::default().fg(ACCENT))
        } else {
            Span::raw("")
        },
        vis_badge,
        ram_badge,
    ]);
    f.render_widget(
        Paragraph::new(filter_line).block(
            Block::default()
                .title(" Filter & Options (v toggle --vision · 4 add qwen3.5-4b) ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(filter_border)),
        ),
        chunks[0],
    );

    let indices = state.filtered_catalog_indices();
    let header = Row::new(["NAME", "GB", "RAM", "VIS", "DESCRIPTION"])
        .style(Style::default().fg(MUTED).add_modifier(Modifier::BOLD));

    let desc_w = chunks[1].width.saturating_sub(42) as usize;
    let rows: Vec<Row> = indices
        .iter()
        .map(|&idx| {
            let c = &CATALOG[idx];
            let tight = state.avail_ram_gb > 0 && c.ram > state.avail_ram_gb;
            let ram_s = if tight {
                format!("{}G!", c.ram)
            } else {
                format!("{}G", c.ram)
            };
            let ram_style = if tight {
                Style::default().fg(WARN)
            } else {
                Style::default().fg(FG)
            };
            let vis_s = if c.mmproj.is_empty() { "-" } else { "yes" };
            Row::new(vec![
                ratatui::widgets::Cell::from(c.name),
                ratatui::widgets::Cell::from(c.gb),
                ratatui::widgets::Cell::from(ram_s).style(ram_style),
                ratatui::widgets::Cell::from(vis_s),
                ratatui::widgets::Cell::from(truncate_display(c.what, desc_w.max(12))),
            ])
        })
        .collect();

    let table = Table::new(
        rows,
        [
            Constraint::Length(19),
            Constraint::Length(5),
            Constraint::Length(5),
            Constraint::Length(4),
            Constraint::Min(12),
        ],
    )
    .header(header)
    .block(
        Block::default()
            .title(" Catalog (Enter/a download) ")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(MUTED)),
    )
    .row_highlight_style(Style::default().fg(ACCENT).add_modifier(Modifier::BOLD))
    .highlight_symbol("▸ ");

    let mut ts = TableState::default();
    if !indices.is_empty() {
        ts.select(Some(state.catalog_sel.min(indices.len() - 1)));
    }
    f.render_stateful_widget(table, chunks[1], &mut ts);
}

fn render_cleanup(f: &mut Frame, area: Rect, state: &ModelsState) {
    let block = Block::default()
        .title(" Cleanup Report (read-only — deletes nothing) ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(MUTED));

    let Some(report) = &state.cleanup else {
        f.render_widget(
            Paragraph::new(" Scanning models directory... (press 'r' to rescan)")
                .block(block)
                .style(Style::default().fg(MUTED)),
            area,
        );
        return;
    };

    let mut lines: Vec<Line<'static>> = Vec::new();
    lines.push(Line::from(Span::styled(
        " Note: This view is strictly read-only. No files are ever deleted automatically.",
        Style::default().fg(WARN),
    )));
    lines.push(Line::from(format!(
        " Checked {} models and {} vision projectors in {}",
        report.model_count,
        report.projector_count,
        report.root.display()
    )));
    lines.push(Line::from(""));

    if !report.removable.is_empty() {
        lines.push(Line::from(Span::styled(
            format!(" Safe to remove (total {}):", fmt_gb(report.total_removable_bytes)),
            Style::default().fg(OK).add_modifier(Modifier::BOLD),
        )));
        for item in &report.removable {
            lines.push(Line::from(vec![
                Span::styled(format!("   {:>8}  ", fmt_gb(item.size)), Style::default().fg(WARN)),
                Span::raw(item.rel.clone()),
            ]));
            lines.push(Line::from(Span::styled(
                format!("             {}", item.reason),
                Style::default().fg(MUTED),
            )));
        }
    } else {
        lines.push(Line::from(Span::styled(
            " Nothing that is clearly unused.",
            Style::default().fg(OK),
        )));
    }

    if !report.notes.is_empty() {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            " Worth a look:",
            Style::default().add_modifier(Modifier::BOLD),
        )));
        for n in &report.notes {
            lines.push(Line::from(format!("   - {n}")));
        }
    }

    if !report.rename_commands.is_empty() {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            format!(
                " Suggested mv commands available ({}): press 'm' to view them.",
                report.rename_commands.len()
            ),
            Style::default().fg(ACCENT),
        )));
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        " Owners found for vision projectors:",
        Style::default().add_modifier(Modifier::BOLD),
    )));
    if report.owners.is_empty() {
        lines.push(Line::from(Span::styled("   (no vision projectors)", Style::default().fg(MUTED))));
    } else {
        for (rel, own) in &report.owners {
            let list = if own.is_empty() {
                "(none)".to_string()
            } else {
                own.join(", ")
            };
            lines.push(Line::from(format!("   {rel}  ->  {list}")));
        }
    }

    f.render_widget(
        Paragraph::new(lines)
            .block(block)
            .wrap(Wrap { trim: false })
            .scroll((state.cleanup_scroll, 0)),
        area,
    );
}

fn render_huggingface(f: &mut Frame, area: Rect, state: &ModelsState, spinner: char) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(8)])
        .split(area);

    let search_border = if state.filtering { ACCENT } else { MUTED };
    let ai_badge = if state.hf_ai_enabled {
        Span::styled("  [AI: ON]", Style::default().fg(OK).add_modifier(Modifier::BOLD))
    } else {
        Span::styled("  [AI: off]", Style::default().fg(MUTED))
    };
    let search_status = if state.hf_searching {
        format!("  {spinner} searching...")
    } else if let Some(err) = &state.hf_error {
        format!("  {err}")
    } else {
        "  Enter: search · r: AI advise · t: AI on/off · m: model · Space: focus · Enter/a: get".to_string()
    };
    let search_line = Line::from(vec![
        Span::styled(" / ", Style::default().fg(if state.filtering { ACCENT } else { MUTED })),
        Span::raw(state.hf_query.value()),
        if state.filtering {
            Span::styled("▏", Style::default().fg(ACCENT))
        } else {
            Span::raw("")
        },
        ai_badge,
        Span::styled(
            search_status,
            Style::default().fg(if state.hf_error.is_some() { ERR } else { MUTED }),
        ),
    ]);
    f.render_widget(
        Paragraph::new(search_line).block(
            Block::default()
                .title(" Hugging Face GGUF Search (/ to search) ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(search_border)),
        ),
        chunks[0],
    );

    let vsplit = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(60), Constraint::Percentage(40)])
        .split(chunks[1]);

    let cols = if vsplit[0].width >= 96 {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(48), Constraint::Percentage(52)])
            .split(vsplit[0])
    } else {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(vsplit[0])
    };

    let repo_border = if !state.hf_focus_files { ACCENT } else { MUTED };
    if state.hf_repos.is_empty() {
        f.render_widget(
            Paragraph::new(" Press / and describe what you want (e.g. 'best 7b coding model' or 'qwen3.5') then Enter.")
                .block(
                    Block::default()
                        .title(" Repositories ")
                        .borders(Borders::ALL)
                        .border_style(Style::default().fg(repo_border)),
                )
                .style(Style::default().fg(MUTED)),
            cols[0],
        );
    } else {
        let header = Row::new(["REPO", "DL", "VIS"])
            .style(Style::default().fg(MUTED).add_modifier(Modifier::BOLD));
        let repo_w = cols[0].width.saturating_sub(18) as usize;
        let rows: Vec<Row> = state
            .hf_repos
            .iter()
            .map(|r| {
                let dl = if r.downloads >= 1_000_000 {
                    format!("{:.1}M", r.downloads as f64 / 1e6)
                } else if r.downloads >= 1_000 {
                    format!("{}K", r.downloads / 1_000)
                } else {
                    r.downloads.to_string()
                };
                let is_pick = state.hf_ai_picked_repo.as_deref() == Some(r.id.as_str());
                let label = if is_pick {
                    format!("★ {}", r.id)
                } else {
                    r.id.clone()
                };
                let row = Row::new([
                    truncate_display(&label, repo_w.max(12)),
                    dl,
                    if r.has_vision_tag { "vis" } else { "-" }.to_string(),
                ]);
                if is_pick {
                    row.style(Style::default().fg(OK))
                } else {
                    row
                }
            })
            .collect();
        let table = Table::new(
            rows,
            [Constraint::Min(12), Constraint::Length(7), Constraint::Length(4)],
        )
        .header(header)
        .block(
            Block::default()
                .title(" Repositories (Enter: load files) ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(repo_border)),
        )
        .row_highlight_style(Style::default().fg(ACCENT).add_modifier(Modifier::BOLD))
        .highlight_symbol("▸ ");
        let mut ts = TableState::default();
        ts.select(Some(state.hf_repo_sel.min(state.hf_repos.len() - 1)));
        f.render_stateful_widget(table, cols[0], &mut ts);
    }

    let file_border = if state.hf_focus_files { ACCENT } else { MUTED };
    match &state.hf_files {
        None => {
            f.render_widget(
                Paragraph::new(" Select a repository and press Enter to list GGUF & vision (mmproj) files.")
                    .block(
                        Block::default()
                            .title(" GGUF Files ")
                            .borders(Borders::ALL)
                            .border_style(Style::default().fg(file_border)),
                    )
                    .style(Style::default().fg(MUTED)),
                cols[1],
            );
        }
        Some(files) => {
            let vis_note = match &files.best_mmproj {
                Some(m) => format!(" · Auto-vision: {}", m.path.rsplit('/').next().unwrap_or(&m.path)),
                None => String::new(),
            };
            let file_title = format!(" GGUF Files{} ", truncate_display(&vis_note, 38));
            if files.ggufs.is_empty() {
                f.render_widget(
                    Paragraph::new(" No .gguf files found in this repo.")
                        .block(
                            Block::default()
                                .title(file_title)
                                .borders(Borders::ALL)
                                .border_style(Style::default().fg(file_border)),
                        )
                        .style(Style::default().fg(MUTED)),
                    cols[1],
                );
            } else {
                let header = Row::new(["FILE", "SIZE"])
                    .style(Style::default().fg(MUTED).add_modifier(Modifier::BOLD));
                let file_w = cols[1].width.saturating_sub(14) as usize;
                let rows: Vec<Row> = files
                    .ggufs
                    .iter()
                    .map(|f_item| {
                        let base = f_item.path.rsplit('/').next().unwrap_or(&f_item.path);
                        let is_pick =
                            state.hf_ai_picked_file.as_deref() == Some(f_item.path.as_str());
                        let label = if is_pick {
                            format!("★ {base}")
                        } else {
                            base.to_string()
                        };
                        let row = Row::new([
                            truncate_display(&label, file_w.max(12)),
                            fmt_gb(f_item.size_bytes),
                        ]);
                        if is_pick {
                            row.style(Style::default().fg(OK))
                        } else {
                            row
                        }
                    })
                    .collect();
                let table = Table::new(rows, [Constraint::Min(12), Constraint::Length(8)])
                    .header(header)
                    .block(
                        Block::default()
                            .title(file_title)
                            .borders(Borders::ALL)
                            .border_style(Style::default().fg(file_border)),
                    )
                    .row_highlight_style(Style::default().fg(ACCENT).add_modifier(Modifier::BOLD))
                    .highlight_symbol("▸ ");
                let mut ts = TableState::default();
                ts.select(Some(state.hf_file_sel.min(files.ggufs.len() - 1)));
                f.render_stateful_widget(table, cols[1], &mut ts);
            }
        }
    }

    render_hf_advisor(f, vsplit[1], state, spinner);
}

fn render_hf_advisor(f: &mut Frame, area: Rect, state: &ModelsState, spinner: char) {
    let model_label = state.hf_ai_model.as_deref().unwrap_or("auto");
    let title = if state.hf_ai_running {
        format!(" {spinner} AI Advisor (llama-swap · {model_label}) — X/Esc cancel ")
    } else {
        format!(" AI Advisor (llama-swap · {model_label} · r: advise · m: model · J/K: scroll) ")
    };
    let border_col = if state.hf_ai_running {
        ACCENT
    } else if state.hf_ai_error.is_some() {
        WARN
    } else {
        MUTED
    };
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(border_col));

    let cleaned = clean_recommendation_text(&state.hf_ai_answer);
    let (body, style) = if !cleaned.is_empty() {
        (cleaned, Style::default().fg(FG))
    } else if state.hf_ai_running {
        let st = if state.hf_ai_status.is_empty() {
            "Thinking...".to_string()
        } else {
            state.hf_ai_status.clone()
        };
        (format!(" {spinner} {st}"), Style::default().fg(ACCENT))
    } else if let Some(ref err) = state.hf_ai_error {
        (format!(" {err}"), Style::default().fg(WARN))
    } else {
        (
            " Search for a model or describe what you need (e.g. 'best 7b coding model') — your local LLM on llama-swap will help search and recommend the best repo & GGUF quant."
                .to_string(),
            Style::default().fg(MUTED),
        )
    };

    f.render_widget(
        Paragraph::new(body)
            .block(block)
            .style(style)
            .wrap(Wrap { trim: false })
            .scroll((state.hf_ai_scroll, 0)),
        area,
    );
}

fn render_job_strip(f: &mut Frame, area: Rect, state: &ModelsState, spinner: char) {
    let title = if state.job_running {
        format!(" {spinner} Download Job (X cancel) ")
    } else {
        " Last Job ".into()
    };
    let border_col = if state.job_running {
        ACCENT
    } else if state.job_status.starts_with("Error") {
        ERR
    } else {
        MUTED
    };
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(border_col));

    if let Some(ref p) = state.job_progress {
        let ratio = p.pct.map(|v| (v as f64 / 100.0).clamp(0.0, 1.0)).unwrap_or(0.0);
        let size_s = match p.total_bytes {
            Some(t) => format!(
                "{}% ({:.1}/{:.1} MB)",
                p.pct.unwrap_or(0),
                p.done_bytes as f64 / 1e6,
                t as f64 / 1e6
            ),
            None => format!("{:.1} MB", p.done_bytes as f64 / 1e6),
        };
        let retry_s = p
            .retry
            .as_ref()
            .map(|(a, _)| format!(" · retry {a}/5"))
            .unwrap_or_default();
        let label = format!("{}  {size_s}{retry_s}", p.file);
        f.render_widget(
            Gauge::default()
                .block(block)
                .gauge_style(Style::default().fg(if p.retry.is_some() { WARN } else { ACCENT }))
                .ratio(ratio)
                .label(label),
            area,
        );
    } else {
        f.render_widget(
            Paragraph::new(format!(" {}", state.job_status)).block(block),
            area,
        );
    }
}
