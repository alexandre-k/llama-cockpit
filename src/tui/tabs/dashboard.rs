use crate::api::fmt_num;
use crate::install::StatusSnapshot;
use crate::monitor::{MonitorSnapshot, mib_str};
use crate::tui::app::DownloadProgress;
use crate::tui::text::truncate_display;
use crate::tui::ui::{ACCENT, ERR, FG, MUTED, OK, WARN};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Gauge, Paragraph, Wrap};
use std::collections::VecDeque;

pub struct DashboardState {
    pub status: Option<StatusSnapshot>,
    pub monitor: Option<MonitorSnapshot>,
    pub scroll: u16,
    pub show_logs: bool,
    pub logs: VecDeque<String>,
    pub log_scroll: u16,
    pub install_running: bool,
    pub install_progress: Option<DownloadProgress>,
    pub server_owned: bool,
}

impl Default for DashboardState {
    fn default() -> Self {
        Self {
            status: None,
            monitor: None,
            scroll: 0,
            show_logs: false,
            logs: VecDeque::new(),
            log_scroll: 0,
            install_running: false,
            install_progress: None,
            server_owned: false,
        }
    }
}

impl DashboardState {
    pub fn push_log(&mut self, line: String) {
        if self.logs.len() >= 300 {
            self.logs.pop_front();
        }
        self.logs.push_back(line);
    }
}

pub fn render(f: &mut Frame, area: Rect, state: &DashboardState, spinner: char) {
    let show_drawer = state.show_logs || state.install_running || state.install_progress.is_some();
    let mut constraints = vec![
        Constraint::Length(status_height(area.width, state.status.as_ref())),
        Constraint::Length(gauges_height(area.width)),
        Constraint::Min(5),
    ];
    if show_drawer {
        constraints.push(Constraint::Length(7));
    }
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .split(area);

    render_status_card(f, chunks[0], state);
    render_gauges(f, chunks[1], state.monitor.as_ref());
    render_models_panel(f, chunks[2], state);
    if show_drawer {
        render_log_drawer(f, chunks[3], state, spinner);
    }
}

fn status_height(width: u16, status: Option<&StatusSnapshot>) -> u16 {
    let mut h = if width < 100 { 6u16 } else { 5u16 };
    if let Some(s) = status {
        let warns = usize::from(s.comfyui_detected)
            + usize::from(s.firewall_hint.is_some())
            + usize::from(!s.api_key_on)
            + usize::from(!s.nvidia_uvm_loaded);
        if warns > 0 {
            h += 1;
        }
    }
    h
}

fn gauges_height(width: u16) -> u16 {
    if width < 100 { 9 } else { 5 }
}

fn render_status_card(f: &mut Frame, area: Rect, state: &DashboardState) {
    let block = Block::default()
        .title(" Status ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(MUTED));

    let Some(s) = &state.status else {
        f.render_widget(
            Paragraph::new(" Loading status...")
                .block(block)
                .style(Style::default().fg(MUTED)),
            area,
        );
        return;
    };

    let srv_span = if s.server_running {
        let owned = if state.server_owned { " (TUI)" } else { "" };
        Span::styled(
            format!("● running{owned}"),
            Style::default().fg(OK).add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled("○ stopped", Style::default().fg(MUTED))
    };

    let key_span = if s.api_key_on {
        Span::styled("key: on", Style::default().fg(OK))
    } else if s.api_key_missing {
        Span::styled("key: missing", Style::default().fg(WARN))
    } else {
        Span::styled("key: off", Style::default().fg(WARN))
    };

    let custom_span = if s.using_custom_config {
        Span::styled(" · custom.yaml", Style::default().fg(ACCENT))
    } else {
        Span::raw("")
    };

    let mut lines = Vec::new();
    if area.width >= 100 {
        lines.push(Line::from(vec![
            Span::styled(" Server: ", Style::default().fg(MUTED)),
            srv_span,
            Span::raw("  "),
            Span::styled("llama.cpp: ", Style::default().fg(MUTED)),
            Span::styled(
                &s.lcpp_tag,
                Style::default().fg(if s.lcpp_installed { FG } else { WARN }),
            ),
            Span::styled("  llama-swap: ", Style::default().fg(MUTED)),
            Span::styled(
                &s.swap_tag,
                Style::default().fg(if s.swap_installed { FG } else { WARN }),
            ),
            Span::raw("  "),
            key_span,
            custom_span,
        ]));
        lines.push(Line::from(vec![
            Span::styled(" LAN: ", Style::default().fg(MUTED)),
            Span::raw(&s.lan_url),
            Span::styled("  UI: ", Style::default().fg(MUTED)),
            Span::raw(&s.ui_url),
        ]));
        lines.push(Line::from(vec![
            Span::styled(" Models: ", Style::default().fg(MUTED)),
            Span::raw(format!("{}", s.model_count)),
            Span::styled("  Default: ", Style::default().fg(MUTED)),
            Span::styled(&s.default_model, Style::default().fg(ACCENT)),
            Span::styled("  LLM_HOME: ", Style::default().fg(MUTED)),
            Span::raw(&s.disk_used),
        ]));
    } else {
        lines.push(Line::from(vec![
            Span::styled(" Server: ", Style::default().fg(MUTED)),
            srv_span,
            Span::raw(" · "),
            key_span,
            custom_span,
        ]));
        lines.push(Line::from(vec![
            Span::styled(" lcpp: ", Style::default().fg(MUTED)),
            Span::raw(truncate_display(&s.lcpp_tag, 18)),
            Span::styled("  swap: ", Style::default().fg(MUTED)),
            Span::raw(truncate_display(&s.swap_tag, 18)),
        ]));
        lines.push(Line::from(vec![
            Span::styled(" URL: ", Style::default().fg(MUTED)),
            Span::raw(format!("{} (/ui)", s.lan_url)),
        ]));
        lines.push(Line::from(vec![
            Span::styled(" Models: ", Style::default().fg(MUTED)),
            Span::raw(format!(
                "{} · {} · {}",
                s.model_count, s.default_model, s.disk_used
            )),
        ]));
    }

    let mut warns = Vec::new();
    if s.comfyui_detected {
        warns.push("ComfyUI on :8188");
    }
    if s.firewall_hint.is_some() {
        warns.push("firewall blocks LAN port");
    }
    if !s.api_key_on {
        warns.push("API key disabled/missing");
    }
    if !s.nvidia_uvm_loaded {
        warns.push("nvidia_uvm unloaded");
    }
    if !warns.is_empty() {
        lines.push(Line::from(vec![
            Span::styled(
                " Warn: ",
                Style::default().fg(WARN).add_modifier(Modifier::BOLD),
            ),
            Span::styled(warns.join(" · "), Style::default().fg(WARN)),
        ]));
    }

    f.render_widget(Paragraph::new(lines).block(block), area);
}

fn render_gauges(f: &mut Frame, area: Rect, mon: Option<&MonitorSnapshot>) {
    let dir = if area.width < 100 {
        Direction::Vertical
    } else {
        Direction::Horizontal
    };
    let cols = Layout::default()
        .direction(dir)
        .constraints([
            Constraint::Ratio(1, 3),
            Constraint::Ratio(1, 3),
            Constraint::Ratio(1, 3),
        ])
        .split(area);

    // GPU
    let gpu_block = Block::default()
        .title(" GPU ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(MUTED));
    if let Some(Some(g)) = mon.map(|m| &m.gpu) {
        let ratio = if g.total > 0.0 {
            (g.used / g.total).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let color = if ratio > 0.85 { WARN } else { ACCENT };
        let label = format!("{} / {} · {}%", mib_str(g.used), mib_str(g.total), g.util);
        let inner = gpu_block.inner(cols[0]);
        f.render_widget(gpu_block, cols[0]);
        if inner.height >= 2 {
            let sub = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(1), Constraint::Length(1)])
                .split(inner);
            f.render_widget(
                Gauge::default()
                    .gauge_style(Style::default().fg(color))
                    .ratio(ratio)
                    .label(label),
                sub[0],
            );
            let meta = format!("{}°C · {} W · {}", g.temp, g.power, g.name);
            f.render_widget(
                Paragraph::new(truncate_display(&meta, sub[1].width as usize))
                    .style(Style::default().fg(MUTED)),
                sub[1],
            );
        } else {
            f.render_widget(
                Gauge::default()
                    .gauge_style(Style::default().fg(color))
                    .ratio(ratio)
                    .label(label),
                inner,
            );
        }
    } else {
        f.render_widget(
            Paragraph::new(" nvidia-smi unavailable")
                .block(gpu_block)
                .style(Style::default().fg(MUTED)),
            cols[0],
        );
    }

    // RAM
    let ram_block = Block::default()
        .title(" RAM ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(MUTED));
    if let Some(m) = mon {
        let ratio = if m.ram.total_mib > 0.0 {
            (m.ram.used_mib / m.ram.total_mib).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let color = if ratio > 0.85 { WARN } else { OK };
        let label = format!("{} / {}", mib_str(m.ram.used_mib), mib_str(m.ram.total_mib));
        let inner = ram_block.inner(cols[1]);
        f.render_widget(ram_block, cols[1]);
        if inner.height >= 2 {
            let sub = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(1), Constraint::Length(1)])
                .split(inner);
            f.render_widget(
                Gauge::default()
                    .gauge_style(Style::default().fg(color))
                    .ratio(ratio)
                    .label(label),
                sub[0],
            );
            f.render_widget(
                Paragraph::new(format!(
                    "llama-server RSS: {}",
                    mib_str(m.ram.server_rss_mib)
                ))
                .style(Style::default().fg(MUTED)),
                sub[1],
            );
        } else {
            f.render_widget(
                Gauge::default()
                    .gauge_style(Style::default().fg(color))
                    .ratio(ratio)
                    .label(label),
                inner,
            );
        }
    } else {
        f.render_widget(
            Paragraph::new(" Loading...")
                .block(ram_block)
                .style(Style::default().fg(MUTED)),
            cols[1],
        );
    }

    // Disk
    let disk_block = Block::default()
        .title(" Disk ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(MUTED));
    if let Some(m) = mon {
        let ratio = if m.disk.total_bytes > 0 {
            (m.disk.used_bytes as f64 / m.disk.total_bytes as f64).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let color = if ratio > 0.90 { WARN } else { ACCENT };
        let label = format!(
            "{:.1} GB free / {:.0} GB",
            m.disk.free_bytes as f64 / 1e9,
            m.disk.total_bytes as f64 / 1e9
        );
        let inner = disk_block.inner(cols[2]);
        f.render_widget(disk_block, cols[2]);
        if inner.height >= 2 {
            let sub = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(1), Constraint::Length(1)])
                .split(inner);
            f.render_widget(
                Gauge::default()
                    .gauge_style(Style::default().fg(color))
                    .ratio(ratio)
                    .label(label),
                sub[0],
            );
            let meta = format!(
                "models {:.1} GB · {}",
                m.disk.models_bytes as f64 / 1e9,
                m.disk.models_dir
            );
            f.render_widget(
                Paragraph::new(truncate_display(&meta, sub[1].width as usize))
                    .style(Style::default().fg(MUTED)),
                sub[1],
            );
        } else {
            f.render_widget(
                Gauge::default()
                    .gauge_style(Style::default().fg(color))
                    .ratio(ratio)
                    .label(label),
                inner,
            );
        }
    } else {
        f.render_widget(
            Paragraph::new(" Loading...")
                .block(disk_block)
                .style(Style::default().fg(MUTED)),
            cols[2],
        );
    }
}

fn bar_str(frac: f64, width: usize) -> String {
    let f = frac.clamp(0.0, 1.0);
    let full = (f * width as f64) as usize;
    format!(
        "{}{}",
        "█".repeat(full),
        "░".repeat(width.saturating_sub(full))
    )
}

fn render_models_panel(f: &mut Frame, area: Rect, state: &DashboardState) {
    let ts = state
        .monitor
        .as_ref()
        .map(|m| m.timestamp.as_str())
        .unwrap_or("--:--:--");
    let block = Block::default()
        .title(format!(" Loaded Models ({ts}) "))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(MUTED));

    let Some(mon) = &state.monitor else {
        f.render_widget(
            Paragraph::new(" Waiting for first monitor snapshot...")
                .block(block)
                .style(Style::default().fg(MUTED)),
            area,
        );
        return;
    };

    let mut lines: Vec<Line<'static>> = Vec::new();
    if !mon.server_online {
        lines.push(Line::from(vec![
            Span::styled(" llama-swap is not running. ", Style::default().fg(WARN)),
            Span::styled(
                "Press 's' to start, 'S' to start with --update, or 'I' to install.",
                Style::default().fg(MUTED),
            ),
        ]));
    } else if mon.models.is_empty() {
        lines.push(Line::from(Span::styled(
            " No model loaded. A model starts when the first request arrives (Chat, Analyze, OCR, Eval, or any app).",
            Style::default().fg(MUTED),
        )));
    } else {
        for m in &mon.models {
            let ttl_s = m
                .ttl
                .map(|t| t.to_string())
                .unwrap_or_else(|| "?".to_string());
            let state_col = if m.state == "ready" { OK } else { WARN };
            lines.push(Line::from(vec![
                Span::styled(
                    format!(" {}", m.id),
                    Style::default().fg(FG).add_modifier(Modifier::BOLD),
                ),
                Span::raw("  "),
                Span::styled(format!("({})", m.state), Style::default().fg(state_col)),
                Span::styled(
                    format!("  unloads after {ttl_s}s idle"),
                    Style::default().fg(MUTED),
                ),
            ]));
            if let (Some(np), Some(sz)) = (m.n_params, m.size) {
                lines.push(Line::from(Span::styled(
                    format!(
                        "   {:.1}B parameters · file {:.1} GB",
                        np as f64 / 1e9,
                        sz as f64 / 1e9
                    ),
                    Style::default().fg(MUTED),
                )));
            }
            for s in &m.slots {
                let frac = if s.ctx > 0 {
                    s.used as f64 / s.ctx as f64
                } else {
                    0.0
                };
                let bar_col = if frac > 0.85 { WARN } else { ACCENT };
                let tail = if s.ctx > 0 {
                    format!(
                        " ({:.0}%, {} left)",
                        frac * 100.0,
                        fmt_num(s.ctx.saturating_sub(s.used))
                    )
                } else {
                    String::new()
                };
                lines.push(Line::from(vec![
                    Span::styled("   Context  ", Style::default().fg(MUTED)),
                    Span::styled(bar_str(frac, 20), Style::default().fg(bar_col)),
                    Span::raw(format!(" {} / {}{tail}", fmt_num(s.used), fmt_num(s.ctx))),
                ]));
                if !s.busy {
                    lines.push(Line::from(Span::styled(
                        "   Now      idle (loaded, GPU nearly idle)",
                        Style::default().fg(MUTED),
                    )));
                    continue;
                }
                let el_s = s
                    .elapsed_s
                    .map(|e| format!(" · {e:.0}s"))
                    .unwrap_or_default();
                let wait_s = if s.waiting_count > 1 {
                    format!(" · {} waiting/running", s.waiting_count)
                } else {
                    String::new()
                };
                lines.push(Line::from(vec![
                    Span::styled("   Request  ", Style::default().fg(MUTED)),
                    Span::styled(
                        format!("from {}", s.sender),
                        Style::default().add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(format!("{el_s}{wait_s}")),
                ]));
                let ph_label = match s.phase.as_str() {
                    "reading" => "READING",
                    "thinking" => "THINKING",
                    "answering" => "WRITING",
                    other => other,
                };
                if s.phase == "reading" {
                    lines.push(Line::from(vec![
                        Span::styled("   Now      ", Style::default().fg(MUTED)),
                        Span::styled(
                            ph_label.to_string(),
                            Style::default().fg(WARN).add_modifier(Modifier::BOLD),
                        ),
                        Span::raw(format!(
                            " · {} prompt, {} cached, {} processed",
                            fmt_num(s.used),
                            fmt_num(s.prompt_cache),
                            fmt_num(s.prompt_processed)
                        )),
                    ]));
                } else {
                    let rate_s = s
                        .live_tps
                        .map(|r| format!(" · {r:.1} tok/s"))
                        .unwrap_or_default();
                    let rem_s = s
                        .n_remain
                        .filter(|&n| n >= 0)
                        .map(|n| format!(" · up to {} more", fmt_num(n as u64)))
                        .unwrap_or_default();
                    lines.push(Line::from(vec![
                        Span::styled("   Now      ", Style::default().fg(MUTED)),
                        Span::styled(
                            ph_label.to_string(),
                            Style::default().fg(WARN).add_modifier(Modifier::BOLD),
                        ),
                        Span::raw(format!(" · {} tokens{rate_s}{rem_s}", fmt_num(s.decoded))),
                    ]));
                }
                lines.push(Line::from(vec![
                    Span::styled("   Thinking ", Style::default().fg(MUTED)),
                    Span::raw(s.thinking_mode.clone()),
                ]));
                if !s.settings.is_empty() {
                    lines.push(Line::from(vec![
                        Span::styled("   Settings ", Style::default().fg(MUTED)),
                        Span::styled(s.settings.clone(), Style::default().fg(MUTED)),
                    ]));
                }
                if !s.question.is_empty() {
                    let img_s = if s.images > 0 {
                        format!(" (+{} img)", s.images)
                    } else {
                        String::new()
                    };
                    let turn_s = if s.turns > 1 {
                        format!(" · turn {}", s.turns)
                    } else {
                        String::new()
                    };
                    lines.push(Line::from(vec![
                        Span::styled("   Question ", Style::default().fg(MUTED)),
                        Span::raw(format!("{}{img_s}{turn_s}", s.question)),
                    ]));
                }
                if !s.latest_snippet.is_empty() {
                    lines.push(Line::from(vec![
                        Span::styled("   Latest   ", Style::default().fg(MUTED)),
                        Span::styled(format!("…{}", s.latest_snippet), Style::default().fg(MUTED)),
                    ]));
                }
            }
            if !m.last_finished.is_empty() {
                lines.push(Line::from(vec![
                    Span::styled("   Last     ", Style::default().fg(MUTED)),
                    Span::styled(m.last_finished.clone(), Style::default().fg(MUTED)),
                ]));
            }
            if let Some(mx) = m.n_ctx_train {
                lines.push(Line::from(Span::styled(
                    format!(
                        "   Limits   configured ctx {} · model max {}",
                        m.n_ctx.map(fmt_num).unwrap_or_else(|| "?".into()),
                        fmt_num(mx)
                    ),
                    Style::default().fg(MUTED),
                )));
            }
            let lr = &m.load_report;
            if let Some((a, b)) = lr.layers {
                let note = if a >= b { "" } else { " (rest on CPU)" };
                lines.push(Line::from(vec![
                    Span::styled("   Layout   ", Style::default().fg(MUTED)),
                    Span::raw(format!("{a}/{b} layers on GPU{note}")),
                ]));
            }
            if let (Some(wg), Some(wc)) = (lr.w_gpu, lr.w_cpu) {
                lines.push(Line::from(vec![
                    Span::styled("   Weights  ", Style::default().fg(MUTED)),
                    Span::raw(format!("{} GPU · {} RAM", mib_str(wg), mib_str(wc))),
                ]));
            }
            if let (Some(kv_mib), Some(kv_cells)) = (lr.kv_mib, lr.kv_cells) {
                let per_tok = if kv_cells > 0 {
                    kv_mib / kv_cells as f64
                } else {
                    0.0
                };
                lines.push(Line::from(vec![
                    Span::styled("   KV cache ", Style::default().fg(MUTED)),
                    Span::raw(format!(
                        "{} for {} tokens ({:.0} KB/tok)",
                        mib_str(kv_mib),
                        fmt_num(kv_cells),
                        per_tok * 1024.0
                    )),
                ]));
                if let Some(ref note) = lr.spare_vram_note {
                    lines.push(Line::from(Span::styled(
                        format!("            {note}"),
                        Style::default().fg(MUTED),
                    )));
                }
            }
            lines.push(Line::from(""));
        }
    }

    f.render_widget(
        Paragraph::new(lines)
            .block(block)
            .wrap(Wrap { trim: false })
            .scroll((state.scroll, 0)),
        area,
    );
}

fn render_log_drawer(f: &mut Frame, area: Rect, state: &DashboardState, spinner: char) {
    let title = if state.install_running {
        format!(" {spinner} Server / Install Output ")
    } else {
        " Server / Install Output (l hide) ".into()
    };
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(if state.install_running { ACCENT } else { MUTED }));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let (gauge_area, log_area) = if let Some(ref p) = state.install_progress {
        if inner.height >= 2 {
            let sp = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(1), Constraint::Min(1)])
                .split(inner);
            (Some((sp[0], p)), sp[1])
        } else {
            (Some((inner, p)), inner)
        }
    } else {
        (None, inner)
    };

    if let Some((ga, p)) = gauge_area {
        let ratio = p
            .pct
            .map(|v| (v as f64 / 100.0).clamp(0.0, 1.0))
            .unwrap_or(0.0);
        let size_s = match p.total_bytes {
            Some(t) => format!("{:.1}/{:.1} MB", p.done_bytes as f64 / 1e6, t as f64 / 1e6),
            None => format!("{:.1} MB", p.done_bytes as f64 / 1e6),
        };
        let retry_s = p
            .retry
            .as_ref()
            .map(|(a, _)| format!(" retry {a}/5"))
            .unwrap_or_default();
        let label = format!("{} {size_s}{retry_s}", p.file);
        f.render_widget(
            Gauge::default()
                .gauge_style(Style::default().fg(if p.retry.is_some() { WARN } else { ACCENT }))
                .ratio(ratio)
                .label(label),
            ga,
        );
    }

    if log_area.height > 0 && (gauge_area.is_none() || inner.height >= 2) {
        let max_lines = log_area.height as usize;
        let skip = state
            .logs
            .len()
            .saturating_sub(max_lines + state.log_scroll as usize);
        let lines: Vec<Line<'static>> = state
            .logs
            .iter()
            .skip(skip)
            .take(max_lines)
            .map(|l| {
                let col = if l.starts_with("WARN") || l.starts_with("!!") {
                    WARN
                } else if l.starts_with("ERR") || l.starts_with("xx") {
                    ERR
                } else {
                    MUTED
                };
                Line::from(Span::styled(l.clone(), Style::default().fg(col)))
            })
            .collect();
        f.render_widget(Paragraph::new(lines), log_area);
    }
}
