use crate::config::{CATALOG, InstalledModelRow};
use crate::hf_advisor::clean_recommendation_text;
use crate::install::{HfRepo, HfRepoFiles};
use crate::orphans::{CleanupReport, fmt_gb, fmt_gib};
use crate::tui::app::DownloadProgress;
use crate::tui::text::{TextInput, truncate_display, wrap_text};
use crate::tui::ui::{ACCENT, ERR, FG, MUTED, OK, WARN};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Gauge, Paragraph, Row, Table, TableState, Wrap};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HfSortMode {
    #[default]
    Relevance,
    Downloads,
}

impl HfSortMode {
    pub fn toggle(self) -> Self {
        match self {
            Self::Relevance => Self::Downloads,
            Self::Downloads => Self::Relevance,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Relevance => "Relevance",
            Self::Downloads => "Downloads",
        }
    }
}

pub fn extract_search_tokens(query: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    for w in query.split_whitespace() {
        let low = w.trim().to_ascii_lowercase();
        if !low.is_empty() && !tokens.contains(&low) {
            tokens.push(low);
        }
    }
    tokens
}

pub fn repo_keyword_match_count(repo_id: &str, tokens: &[String]) -> usize {
    let id_l = repo_id.to_ascii_lowercase();
    tokens.iter().filter(|t| id_l.contains(t.as_str())).count()
}

pub fn sort_hf_repos_by(repos: &mut [HfRepo], query: &str, mode: HfSortMode) {
    match mode {
        HfSortMode::Downloads => {
            repos.sort_by(|a, b| b.downloads.cmp(&a.downloads).then(a.id.cmp(&b.id)));
        }
        HfSortMode::Relevance => {
            let tokens = extract_search_tokens(query);
            let q_norm = query.trim().to_ascii_lowercase();
            let q_hyphen = q_norm.replace(' ', "-");
            let q_under = q_norm.replace(' ', "_");
            repos.sort_by(|a, b| {
                let a_id = a.id.to_ascii_lowercase();
                let b_id = b.id.to_ascii_lowercase();
                let a_exact = !q_norm.is_empty()
                    && (a_id.contains(&q_norm)
                        || a_id.contains(&q_hyphen)
                        || a_id.contains(&q_under));
                let b_exact = !q_norm.is_empty()
                    && (b_id.contains(&q_norm)
                        || b_id.contains(&q_hyphen)
                        || b_id.contains(&q_under));
                let a_cnt = repo_keyword_match_count(&a.id, &tokens);
                let b_cnt = repo_keyword_match_count(&b.id, &tokens);
                b_exact
                    .cmp(&a_exact)
                    .then(b_cnt.cmp(&a_cnt))
                    .then(b.downloads.cmp(&a.downloads))
                    .then(a.id.cmp(&b.id))
            });
        }
    }
}

/// Returns `(summary_line, all_keywords_matched_in_some_repo)` for the given query and repos.
pub fn hf_keyword_match_summary(query: &str, repos: &[HfRepo]) -> Option<(String, bool)> {
    let tokens = extract_search_tokens(query);
    if tokens.is_empty() || repos.is_empty() {
        return None;
    }
    let per_kw: Vec<String> = tokens
        .iter()
        .map(|t| {
            let c = repos
                .iter()
                .filter(|r| r.id.to_ascii_lowercase().contains(t.as_str()))
                .count();
            format!("\"{t}\" ({c})")
        })
        .collect();
    let both_count = repos
        .iter()
        .filter(|r| repo_keyword_match_count(&r.id, &tokens) == tokens.len())
        .count();
    let status = if tokens.len() >= 2 {
        if both_count > 0 {
            format!(
                "all {} keywords matched in {both_count} repo(s)",
                tokens.len()
            )
        } else {
            "no single repo matched all keywords".to_string()
        }
    } else if both_count > 0 {
        format!("matched in {both_count} repo(s)")
    } else {
        "no direct repo-name match".to_string()
    };
    Some((
        format!("Keywords: {} — {status}", per_kw.join(" · ")),
        both_count > 0,
    ))
}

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
    pub hf_sort: HfSortMode,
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
    pub hf_ai_queries: Vec<String>,
    pub hf_ai_scroll: u16,
    pub compare_list: Vec<CompareCandidate>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompareCandidate {
    pub key: String,
    pub repo_id: String,
    pub file_name: Option<String>,
    pub size_bytes: Option<u64>,
    pub mmproj_bytes: Option<u64>,
    pub url: String,
}

impl CompareCandidate {
    pub fn format_line(&self) -> String {
        match (&self.file_name, self.size_bytes) {
            (Some(file), Some(sz)) => {
                if let Some(mm) = self.mmproj_bytes {
                    format!(
                        "{} / {} — {} (+ {} vision = {} total) | {}",
                        self.repo_id,
                        file,
                        fmt_gib(sz),
                        fmt_gib(mm),
                        fmt_gib(sz.saturating_add(mm)),
                        self.url
                    )
                } else {
                    format!(
                        "{} / {} — {} | {}",
                        self.repo_id,
                        file,
                        fmt_gib(sz),
                        self.url
                    )
                }
            }
            (Some(file), None) => format!("{} / {} | {}", self.repo_id, file, self.url),
            (None, Some(sz)) => format!("{} — {} | {}", self.repo_id, fmt_gib(sz), self.url),
            (None, None) => format!("{} | {}", self.repo_id, self.url),
        }
    }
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
            hf_sort: HfSortMode::Relevance,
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
            hf_ai_queries: Vec::new(),
            hf_ai_scroll: 0,
            compare_list: Vec::new(),
        }
    }
}

impl ModelsState {
    pub fn sort_hf_repos(&mut self) {
        sort_hf_repos_by(&mut self.hf_repos, self.hf_query.value(), self.hf_sort);
    }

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
    let show_job =
        state.job_running || state.job_progress.is_some() || !state.job_status.is_empty();
    let mut constraints = vec![Constraint::Length(1), Constraint::Min(6)];
    if show_job {
        let job_h = if state.job_progress.is_some() {
            3
        } else {
            let wrap_w = area.width.saturating_sub(2).max(10) as usize;
            let lines = wrap_text(&format!(" {}", state.job_status), wrap_w).len() as u16;
            (2 + lines).clamp(3, (area.height / 3).max(3))
        };
        constraints.push(Constraint::Length(job_h));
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
        item(
            &format!("Installed ({})", state.installed.len()),
            state.sub_view == ModelsSubView::Installed,
        ),
        item(
            &format!("Catalog ({})", CATALOG.len()),
            state.sub_view == ModelsSubView::Catalog,
        ),
        item("HuggingFace", state.sub_view == ModelsSubView::HuggingFace),
        item(
            "Cleanup (read-only)",
            state.sub_view == ModelsSubView::Cleanup,
        ),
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
            Paragraph::new(
                " No models found. Switch to Catalog (→) to download one, or press 'r' to rescan.",
            )
            .block(block)
            .style(Style::default().fg(MUTED)),
            area,
        );
        return;
    }

    let header = Row::new(["ID", "FILE", "GiB", "VISION", "CTX", "FLAGS"])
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
            let size_s = if m.size_bytes > 0 {
                fmt_gib(m.size_bytes)
            } else {
                "-".to_string()
            };
            Row::new([
                m.id.clone(),
                m.file.clone(),
                size_s,
                vis.to_string(),
                ctx,
                flags.to_string(),
            ])
        })
        .collect();

    let widths = if area.width >= 100 {
        vec![
            Constraint::Percentage(28),
            Constraint::Percentage(31),
            Constraint::Length(10),
            Constraint::Length(8),
            Constraint::Length(8),
            Constraint::Length(11),
        ]
    } else {
        vec![
            Constraint::Percentage(34),
            Constraint::Percentage(24),
            Constraint::Length(10),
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
    ts.select(Some(
        state
            .installed_sel
            .min(state.installed.len().saturating_sub(1)),
    ));
    f.render_stateful_widget(table, area, &mut ts);
}

fn render_catalog(f: &mut Frame, area: Rect, state: &ModelsState) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(4)])
        .split(area);

    let filter_border = if state.filtering { ACCENT } else { MUTED };
    let vis_badge = if state.catalog_vision {
        Span::styled(
            "  --vision: ON ",
            Style::default().fg(OK).add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled("  --vision: off ", Style::default().fg(MUTED))
    };
    let ram_badge = Span::styled(
        format!("  RAM free: {} GB", state.avail_ram_gb),
        Style::default().fg(MUTED),
    );
    let mut filter_spans = vec![Span::styled(
        " / ",
        Style::default().fg(if state.filtering { ACCENT } else { MUTED }),
    )];
    if state.filtering {
        let (before, after) = state.catalog_filter.split_at_cursor();
        filter_spans.push(Span::raw(before));
        filter_spans.push(Span::styled("▏", Style::default().fg(ACCENT)));
        filter_spans.push(Span::raw(after));
    } else {
        filter_spans.push(Span::raw(state.catalog_filter.value()));
    }
    filter_spans.push(vis_badge);
    filter_spans.push(ram_badge);
    let filter_line = Line::from(filter_spans);
    f.render_widget(
        Paragraph::new(filter_line).block(
            Block::default()
                .title(" Filter & Options (v toggle --vision · 4 add qwen3.5-4b) ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(filter_border)),
        ),
        chunks[0],
    );
    if state.filtering {
        let (before, _) = state.catalog_filter.split_at_cursor();
        let before_w = before
            .chars()
            .map(crate::tui::text::char_width)
            .sum::<usize>() as u16;
        let cx =
            (chunks[0].x + 1 + 3 + before_w).min(chunks[0].x + chunks[0].width.saturating_sub(2));
        let cy = chunks[0].y + 1;
        f.set_cursor_position((cx, cy));
    }

    let indices = state.filtered_catalog_indices();
    let header = Row::new(["NAME", "GiB", "RAM", "VIS", "DESCRIPTION"])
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
            format!(
                " Safe to remove (total {}):",
                fmt_gb(report.total_removable_bytes)
            ),
            Style::default().fg(OK).add_modifier(Modifier::BOLD),
        )));
        for item in &report.removable {
            lines.push(Line::from(vec![
                Span::styled(
                    format!("   {:>8}  ", fmt_gb(item.size)),
                    Style::default().fg(WARN),
                ),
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
        lines.push(Line::from(Span::styled(
            "   (no vision projectors)",
            Style::default().fg(MUTED),
        )));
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
    let wrap_w = area.width.saturating_sub(3).max(10) as usize;
    let hf_err_lines: Vec<String> = state
        .hf_error
        .as_ref()
        .map(|err| wrap_text(err, wrap_w))
        .unwrap_or_default();
    let search_h = if hf_err_lines.is_empty() {
        3
    } else {
        (3 + hf_err_lines.len() as u16).min((area.height / 3).max(3))
    };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(search_h), Constraint::Min(8)])
        .split(area);

    let search_border = if state.filtering {
        ACCENT
    } else if state.hf_error.is_some() {
        ERR
    } else {
        MUTED
    };
    let ai_badge = if state.hf_ai_enabled {
        Span::styled(
            "  [AI: ON]",
            Style::default().fg(OK).add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled("  [AI: off]", Style::default().fg(MUTED))
    };
    let search_status = if state.hf_searching {
        format!("  {spinner} searching...")
    } else if state.hf_error.is_some() {
        String::new()
    } else {
        "  Enter: search · s: sort · r: advise · t: AI · m: model · Space: focus".to_string()
    };
    let mut search_spans = vec![Span::styled(
        " / ",
        Style::default().fg(if state.filtering { ACCENT } else { MUTED }),
    )];
    if state.filtering {
        let (before, after) = state.hf_query.split_at_cursor();
        search_spans.push(Span::raw(before));
        search_spans.push(Span::styled("▏", Style::default().fg(ACCENT)));
        search_spans.push(Span::raw(after));
    } else {
        search_spans.push(Span::raw(state.hf_query.value()));
    }
    search_spans.push(ai_badge);
    if !search_status.is_empty() {
        search_spans.push(Span::styled(search_status, Style::default().fg(MUTED)));
    }
    let mut search_lines = vec![Line::from(search_spans)];
    for l in hf_err_lines {
        search_lines.push(Line::from(Span::styled(
            format!(" {l}"),
            Style::default().fg(ERR),
        )));
    }
    f.render_widget(
        Paragraph::new(search_lines).block(
            Block::default()
                .title(" Hugging Face GGUF Search (/ to search) ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(search_border)),
        ),
        chunks[0],
    );
    if state.filtering {
        let (before, _) = state.hf_query.split_at_cursor();
        let before_w = before
            .chars()
            .map(crate::tui::text::char_width)
            .sum::<usize>() as u16;
        let cx =
            (chunks[0].x + 1 + 3 + before_w).min(chunks[0].x + chunks[0].width.saturating_sub(2));
        let cy = chunks[0].y + 1;
        f.set_cursor_position((cx, cy));
    }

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
        let header = Row::new(["REPO", "KW", "DL", "VIS"])
            .style(Style::default().fg(MUTED).add_modifier(Modifier::BOLD));
        let tokens = extract_search_tokens(state.hf_query.value());
        let repo_w = cols[0].width.saturating_sub(24) as usize;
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
                let kw_s = if tokens.is_empty() {
                    "-".to_string()
                } else {
                    let cnt = repo_keyword_match_count(&r.id, &tokens);
                    format!("{cnt}/{}", tokens.len())
                };
                let is_pick = state.hf_ai_picked_repo.as_deref() == Some(r.id.as_str());
                let is_cmp = state.compare_list.iter().any(|c| c.key == r.id);
                let label = match (is_cmp, is_pick) {
                    (true, true) => format!("✓★ {}", r.id),
                    (true, false) => format!("✓ {}", r.id),
                    (false, true) => format!("★ {}", r.id),
                    (false, false) => r.id.clone(),
                };
                let row = Row::new([
                    truncate_display(&label, repo_w.max(12)),
                    kw_s,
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
            [
                Constraint::Min(12),
                Constraint::Length(5),
                Constraint::Length(7),
                Constraint::Length(4),
            ],
        )
        .header(header)
        .block(
            Block::default()
                .title(format!(
                    " Repositories (Sort: {} · s: toggle · Enter: files) ",
                    state.hf_sort.label()
                ))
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
                Paragraph::new(
                    " Select a repository and press Enter to list GGUF & vision (mmproj) files.",
                )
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
                Some(m) => format!(
                    " · Auto-vision: {} (+{})",
                    m.path.rsplit('/').next().unwrap_or(&m.path),
                    fmt_gib(m.size_bytes)
                ),
                None => String::new(),
            };
            let file_title = format!(" GGUF Files{} ", truncate_display(&vis_note, 48));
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
                let header = Row::new(["FILE", "GiB"])
                    .style(Style::default().fg(MUTED).add_modifier(Modifier::BOLD));
                let file_w = cols[1].width.saturating_sub(16) as usize;
                let rows: Vec<Row> = files
                    .ggufs
                    .iter()
                    .map(|f_item| {
                        let base = f_item.path.rsplit('/').next().unwrap_or(&f_item.path);
                        let is_pick =
                            state.hf_ai_picked_file.as_deref() == Some(f_item.path.as_str());
                        let cmp_key = format!("{}/{}", files.repo_id, f_item.path);
                        let is_cmp = state.compare_list.iter().any(|c| c.key == cmp_key);
                        let label = match (is_cmp, is_pick) {
                            (true, true) => format!("✓★ {base}"),
                            (true, false) => format!("✓ {base}"),
                            (false, true) => format!("★ {base}"),
                            (false, false) => base.to_string(),
                        };
                        let row = Row::new([
                            truncate_display(&label, file_w.max(12)),
                            fmt_gib(f_item.size_bytes),
                        ]);
                        if is_pick {
                            row.style(Style::default().fg(OK))
                        } else {
                            row
                        }
                    })
                    .collect();
                let table = Table::new(rows, [Constraint::Min(12), Constraint::Length(11)])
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
    let model_label = state.hf_ai_model.as_deref().unwrap_or("default");
    let cmp_note = if state.compare_list.is_empty() {
        String::new()
    } else {
        format!(" · {} selected", state.compare_list.len())
    };
    let title = if state.hf_ai_running {
        format!(" {spinner} AI Advisor (llama-swap · {model_label}) — X/Esc cancel ")
    } else {
        format!(
            " AI Advisor ({model_label}{cmp_note} · x:select c:copy C:compare r:advise m:model J/K:scroll) "
        )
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
    let mut header_lines = Vec::new();
    if let Some((kw_line, all_matched)) =
        hf_keyword_match_summary(state.hf_query.value(), &state.hf_repos)
    {
        let prefix = if all_matched { "✓" } else { "⚠" };
        header_lines.push(format!("{prefix} {kw_line}"));
    }
    if !state.hf_ai_queries.is_empty() {
        header_lines.push(format!("Searched HF: {}", state.hf_ai_queries.join(" · ")));
    }
    if let Some(ref repo) = state.hf_ai_picked_repo {
        header_lines.push(format!("★ Picked repo: {repo}"));
    }
    if let Some(ref file) = state.hf_ai_picked_file {
        let base = file.rsplit('/').next().unwrap_or(file.as_str());
        header_lines.push(format!("★ Picked file: {base}"));
    }
    let header_prefix = if header_lines.is_empty() {
        String::new()
    } else {
        format!("{}\n\n", header_lines.join("  |  "))
    };

    let (body, style) = if !cleaned.is_empty() {
        (format!("{header_prefix}{cleaned}"), Style::default().fg(FG))
    } else if state.hf_ai_running {
        let st = if state.hf_ai_status.is_empty() {
            "Thinking...".to_string()
        } else {
            state.hf_ai_status.clone()
        };
        (
            format!("{header_prefix} {spinner} {st}"),
            Style::default().fg(ACCENT),
        )
    } else if let Some(ref err) = state.hf_ai_error {
        (format!("{header_prefix} {err}"), Style::default().fg(WARN))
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
        let ratio = p
            .pct
            .map(|v| (v as f64 / 100.0).clamp(0.0, 1.0))
            .unwrap_or(0.0);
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
            Paragraph::new(format!(" {}", state.job_status))
                .wrap(Wrap { trim: false })
                .block(block),
            area,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sort_hf_repos_relevance_and_downloads() {
        let mut repos = vec![
            HfRepo {
                id: "org/Qwen2.5-7B-GGUF".into(),
                downloads: 500_000,
                has_vision_tag: false,
            },
            HfRepo {
                id: "tcm/chinese-medicine-7b-gguf".into(),
                downloads: 250,
                has_vision_tag: false,
            },
            HfRepo {
                id: "user/chinese-chat-gguf".into(),
                downloads: 1_000,
                has_vision_tag: false,
            },
        ];

        sort_hf_repos_by(&mut repos, "chinese medicine", HfSortMode::Relevance);
        assert_eq!(repos[0].id, "tcm/chinese-medicine-7b-gguf");
        assert_eq!(repos[1].id, "user/chinese-chat-gguf");
        assert_eq!(repos[2].id, "org/Qwen2.5-7B-GGUF");

        sort_hf_repos_by(&mut repos, "chinese medicine", HfSortMode::Downloads);
        assert_eq!(repos[0].id, "org/Qwen2.5-7B-GGUF");
        assert_eq!(repos[1].id, "user/chinese-chat-gguf");
        assert_eq!(repos[2].id, "tcm/chinese-medicine-7b-gguf");
    }

    #[test]
    fn test_hf_keyword_match_summary_reports_both_or_partial() {
        let partial = vec![HfRepo {
            id: "user/chinese-chat-gguf".into(),
            downloads: 100,
            has_vision_tag: false,
        }];
        let (s1, ok1) = hf_keyword_match_summary("chinese medicine", &partial).unwrap();
        assert!(!ok1);
        assert!(s1.contains("\"chinese\" (1)"));
        assert!(s1.contains("\"medicine\" (0)"));
        assert!(s1.contains("no single repo matched all keywords"));

        let both = vec![HfRepo {
            id: "tcm/chinese-medicine-7b-gguf".into(),
            downloads: 100,
            has_vision_tag: false,
        }];
        let (s2, ok2) = hf_keyword_match_summary("chinese medicine", &both).unwrap();
        assert!(ok2);
        assert!(s2.contains("all 2 keywords matched in 1 repo(s)"));
    }

    #[test]
    fn test_fmt_gib_and_compare_candidate_format() {
        assert_eq!(fmt_gib(2_147_483_648), "2.00 GiB");
        assert_eq!(fmt_gib(52_428_800), "50 MiB");

        let c = CompareCandidate {
            key: "unsloth/Qwen3.5-4B-GGUF/Qwen3.5-4B-Q4_K_M.gguf".into(),
            repo_id: "unsloth/Qwen3.5-4B-GGUF".into(),
            file_name: Some("Qwen3.5-4B-Q4_K_M.gguf".into()),
            size_bytes: Some(2_684_354_560), // 2.50 GiB
            mmproj_bytes: Some(536_870_912), // 0.50 GiB
            url: "https://huggingface.co/unsloth/Qwen3.5-4B-GGUF/blob/main/Qwen3.5-4B-Q4_K_M.gguf"
                .into(),
        };
        let line = c.format_line();
        assert!(line.contains("2.50 GiB"));
        assert!(line.contains("0.50 GiB vision = 3.00 GiB total"));
    }
}
