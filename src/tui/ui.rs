use crate::tui::app::{App, InputMode, Modal, Tab, ToastKind};
use crate::tui::tabs;
use crate::tui::text::{truncate_display, wrap_text};
use mcp_open_access::x402_lightning::Network;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap};
use ratatui_image::{Resize, StatefulImage};

pub const ACCENT: Color = Color::Cyan;
pub const MUTED: Color = Color::DarkGray;
pub const WARN: Color = Color::Yellow;
pub const OK: Color = Color::Green;
pub const ERR: Color = Color::Red;
pub const FG: Color = Color::Reset;

pub fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();
    if app.agent.show_qr {
        tabs::agent::render_qr(f, area, &app.agent);
        return;
    }
    let (mode_label, mode_col) = mode_badge(app.mode);
    let toast_lines = app
        .toast
        .as_ref()
        .map(|t| build_toast_lines(mode_label, mode_col, t, area.width));
    let bottom_h = toast_lines
        .as_ref()
        .map(|l| (l.len() as u16).clamp(1, (area.height / 2).max(1)))
        .unwrap_or(1);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(8),
            Constraint::Length(bottom_h),
        ])
        .split(area);

    render_top_bar(f, chunks[0], app);

    let spinner = app.spinner_char();
    let installed_ids: Vec<String> = app.models.installed.iter().map(|m| m.id.clone()).collect();

    match app.tab {
        Tab::Dashboard => tabs::dashboard::render(f, chunks[1], &app.dashboard, spinner),
        Tab::Models => tabs::models::render(f, chunks[1], &app.models, spinner),
        Tab::Chat => tabs::chat::render(
            f,
            chunks[1],
            &mut app.chat,
            app.mode == InputMode::Editing,
            spinner,
        ),
        Tab::Logs => tabs::logs::render(f, chunks[1], &app.logs),
        Tab::AnalyzeOcr => tabs::analyze_ocr::render(
            f,
            chunks[1],
            &app.analyze_ocr,
            app.mode == InputMode::Editing,
            spinner,
        ),
        Tab::BenchEval => {
            tabs::bench_eval::render(f, chunks[1], &app.bench_eval, &installed_ids, spinner)
        }
        Tab::Settings => tabs::settings::render(f, chunks[1], &app.cfg, &app.settings),
        Tab::Agent => tabs::agent::render(
            f,
            chunks[1],
            &app.agent,
            app.mode == InputMode::Editing,
            spinner,
        ),
    }

    render_bottom_bar(f, chunks[2], app, toast_lines);

    if let Some(ref modal) = app.modal {
        render_modal(f, area, modal, &mut app.chat);
    }
}

fn render_top_bar(f: &mut Frame, area: Rect, app: &App) {
    let compact = area.width < 108;
    let mut spans = vec![Span::styled(
        " llm ",
        Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
    )];

    for (idx, t) in Tab::ALL.iter().enumerate() {
        let num = idx + 1;
        let label = if compact { t.short_label() } else { t.label() };
        let active = *t == app.tab;
        if active {
            spans.push(Span::styled(
                format!("{num}:{label}"),
                Style::default()
                    .fg(Color::Black)
                    .bg(ACCENT)
                    .add_modifier(Modifier::BOLD),
            ));
        } else {
            spans.push(Span::styled(
                format!("{num}:{label}"),
                Style::default().fg(MUTED),
            ));
        }
        spans.push(Span::raw(" "));
    }

    let running = app
        .dashboard
        .status
        .as_ref()
        .map(|s| s.server_running)
        .unwrap_or(false);
    let owned = app.has_owned_server();
    let pill = if running {
        let tag = if owned { "● up (TUI)" } else { "● up" };
        Span::styled(
            format!(" {tag} "),
            Style::default().fg(OK).add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled(" ○ down ", Style::default().fg(MUTED))
    };

    let jobs_count = usize::from(app.dashboard.install_running)
        + usize::from(app.models.job_running)
        + usize::from(app.chat.streaming)
        + usize::from(app.analyze_ocr.a_running)
        + usize::from(app.analyze_ocr.o_running)
        + usize::from(app.bench_eval.bench_running)
        + usize::from(app.bench_eval.eval_running)
        + usize::from(app.agent.running);

    if jobs_count > 0 {
        spans.push(Span::styled(
            format!("{} {jobs_count} job ", app.spinner_char()),
            Style::default().fg(WARN),
        ));
    }
    spans.push(pill);

    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn mode_badge(mode: InputMode) -> (&'static str, Color) {
    match mode {
        InputMode::Normal => ("NORMAL", ACCENT),
        InputMode::Editing => ("EDIT", WARN),
        InputMode::Modal => ("MODAL", OK),
    }
}

fn build_toast_lines(
    mode_label: &str,
    mode_col: Color,
    toast: &crate::tui::app::Toast,
    width: u16,
) -> Vec<Line<'static>> {
    let badge = format!(" {mode_label} ");
    let prefix_w = badge.len() + 1;
    let msg_w = (width as usize).saturating_sub(prefix_w).max(10);
    let col = match toast.kind {
        ToastKind::Info => ACCENT,
        ToastKind::Ok => OK,
        ToastKind::Warn => WARN,
        ToastKind::Error => ERR,
    };
    let indent = " ".repeat(prefix_w);
    wrap_text(&toast.message, msg_w)
        .into_iter()
        .enumerate()
        .map(|(i, part)| {
            if i == 0 {
                Line::from(vec![
                    Span::styled(
                        badge.clone(),
                        Style::default()
                            .fg(Color::Black)
                            .bg(mode_col)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(" "),
                    Span::styled(part, Style::default().fg(col)),
                ])
            } else {
                Line::from(vec![
                    Span::raw(indent.clone()),
                    Span::styled(part, Style::default().fg(col)),
                ])
            }
        })
        .collect()
}

fn render_bottom_bar(
    f: &mut Frame,
    area: Rect,
    app: &App,
    toast_lines: Option<Vec<Line<'static>>>,
) {
    let (mode_label, mode_col) = mode_badge(app.mode);

    if let Some(lines) = toast_lines {
        f.render_widget(Paragraph::new(lines), area);
        return;
    }

    let hint = match app.mode {
        InputMode::Editing => "Esc: normal mode · Enter: confirm/send",
        InputMode::Modal => "Esc: close · Enter: confirm · j/k: move/scroll",
        InputMode::Normal => match app.tab {
            Tab::Dashboard => {
                "s:start S:start+upd x:stop I:install u:upd d:diag l:logs r:refresh ?:help q:quit"
            }
            Tab::Models => {
                "h/l:view j/k:sel x:select c:copy C:compare d:default /:filter Enter:get ?:help q:quit"
            }
            Tab::Chat => {
                "i/Enter:type r:retry n:new [/]:switch H:hist E:export R:details ↑/↓:scroll z:zoom o:open ?:help q:quit"
            }
            Tab::Logs => {
                "w:watch e:errors h:show p:pause W:err-watch +/-:limit F:follow H:hist R:think ?:help q:quit"
            }
            Tab::AnalyzeOcr => {
                "a:analyze o:ocr j/k:field Enter/i:edit Space:cycle m:model R:run Esc:cancel ?:help q:quit"
            }
            Tab::BenchEval => {
                "b:bench e:eval m:model r:run s:suite J:judge f:fast N:no-run S:step Esc:stop ?:help q:quit"
            }
            Tab::Settings => "b:browser v:reveal o:on f:off n:new r:regen-config ?:help q:quit",
            Tab::Agent => {
                "w:news/tools r:load e:args Enter:call p:pay Q:QR n:net s:sign ?:help q:quit"
            }
        },
    };

    let line = Line::from(vec![
        Span::styled(
            format!(" {mode_label} "),
            Style::default()
                .fg(Color::Black)
                .bg(mode_col)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(
                " {}",
                truncate_display(hint, area.width.saturating_sub(10) as usize)
            ),
            Style::default().fg(MUTED),
        ),
    ]);
    f.render_widget(Paragraph::new(line), area);
}

fn centered_rect(area: Rect, pct_x: u16, pct_y: u16) -> Rect {
    let w = ((area.width as u32 * pct_x as u32) / 100)
        .max(40)
        .min(area.width as u32) as u16;
    let h = ((area.height as u32 * pct_y as u32) / 100)
        .max(8)
        .min(area.height as u32) as u16;
    let x = area.x + (area.width.saturating_sub(w)) / 2;
    let y = area.y + (area.height.saturating_sub(h)) / 2;
    Rect::new(x, y, w, h)
}

fn render_modal(f: &mut Frame, area: Rect, modal: &Modal, chat: &mut tabs::chat::ChatState) {
    match modal {
        Modal::Help => {
            let rect = centered_rect(area, 94, 98);
            f.render_widget(Clear, rect);
            let lines = vec![
                Line::from(Span::styled(
                    "Global Navigation",
                    Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
                )),
                Line::from("  1-8          Jump directly to tab"),
                Line::from("  Tab/S-Tab    Next / previous tab"),
                Line::from("  ?            Toggle this help modal"),
                Line::from("  q / Ctrl+C   Quit (confirms if server/job running)"),
                Line::from("  Esc          Exit Editing mode / close modal / cancel task"),
                Line::from(""),
                Line::from(Span::styled(
                    "Tabs",
                    Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
                )),
                Line::from(
                    "  1 Dashboard  s/S start (+update), x stop, I install, u update, d diag, l logs, r refresh",
                ),
                Line::from(
                    "  2 Models     h/l Installed/Catalog/Cleanup, d default, c ctx, v vision, / filter, 4 add-4b, m mv",
                ),
                Line::from(
                    "  3 Chat       i/Enter edit, m model, t :fast, R reasoning, Ctrl+L reset, /fast /think /reset /stats",
                ),
                Line::from(
                    "  4 Logs       w watch (p pause, Enter inspect), e errors (W watch, +/- limit), h show (F/H/R/g/G)",
                ),
                Line::from(
                    "  5 Analyze    a analyze, o ocr, j/k field, Enter edit, Space toggle/cycle, m model, R run",
                ),
                Line::from(
                    "  6 Bench/Eval b bench, e eval, s suite, J judge, f fast, N no-run, S step, v section, r run",
                ),
                Line::from(
                    "  7 Settings   v reveal key, o key on, f key off, n rotate key, r regen config",
                ),
                Line::from(
                    "  8 Agent      r load tools, u site, e arguments, Enter call, p pay, Q QR, i preimage, n network, J/K scroll",
                ),
                Line::from(
                    "               s sign (off / on / wrong on purpose), g make a key, P publish it to a GitHub gist, a its address",
                ),
            ];
            f.render_widget(
                Paragraph::new(lines).wrap(Wrap { trim: false }).block(
                    Block::default()
                        .title(" Help (Esc / ? to close) ")
                        .borders(Borders::ALL)
                        .border_style(Style::default().fg(ACCENT)),
                ),
                rect,
            );
        }
        Modal::Publish(plan) => {
            let rect = centered_rect(area, 90, 70);
            f.render_widget(Clear, rect);
            let mut lines: Vec<Line> = plan.lines().map(|l| Line::from(l.to_string())).collect();
            lines.push(Line::from(""));
            lines.push(Line::from(vec![
                Span::styled(
                    "[y]",
                    Style::default().fg(WARN).add_modifier(Modifier::BOLD),
                ),
                Span::raw(" Publish   "),
                Span::styled(
                    "[n / Esc]",
                    Style::default().fg(OK).add_modifier(Modifier::BOLD),
                ),
                Span::raw(" Not now"),
            ]));
            f.render_widget(
                Paragraph::new(lines).wrap(Wrap { trim: false }).block(
                    Block::default()
                        .title(" Publish your agent's public key? ")
                        .borders(Borders::ALL)
                        .border_style(Style::default().fg(WARN)),
                ),
                rect,
            );
        }
        Modal::Pay(order) => {
            let rect = centered_rect(area, 90, 60);
            f.render_widget(Clear, rect);
            let real = order.quote.network == Network::Mainnet;
            let col = if real { ERR } else { WARN };
            let mut lines: Vec<Line> = order
                .terms()
                .into_iter()
                .map(|(k, v)| {
                    Line::from(vec![
                        Span::styled(format!("{k:<10}"), Style::default().fg(MUTED)),
                        Span::raw(v),
                    ])
                })
                .collect();
            lines.push(Line::from(""));
            lines.push(Line::from(vec![
                Span::styled("[y]", Style::default().fg(col).add_modifier(Modifier::BOLD)),
                Span::raw(if real {
                    " Pay real bitcoin   "
                } else {
                    " Pay   "
                }),
                Span::styled(
                    "[n / Esc]",
                    Style::default().fg(OK).add_modifier(Modifier::BOLD),
                ),
                Span::raw(" Don't pay"),
            ]));
            f.render_widget(
                Paragraph::new(lines).wrap(Wrap { trim: false }).block(
                    Block::default()
                        .title(" Pay this from your wallet? ")
                        .borders(Borders::ALL)
                        .border_style(Style::default().fg(col)),
                ),
                rect,
            );
        }
        Modal::Confirm {
            title,
            message,
            alt_label,
            ..
        } => {
            let rect = centered_rect(area, 64, 34);
            f.render_widget(Clear, rect);
            let mut prompt_spans = vec![
                Span::styled(
                    "[y / Enter]",
                    Style::default().fg(OK).add_modifier(Modifier::BOLD),
                ),
                Span::raw(" Yes   "),
            ];
            if let Some(alt) = alt_label {
                prompt_spans.push(Span::styled(
                    "[a]",
                    Style::default().fg(WARN).add_modifier(Modifier::BOLD),
                ));
                prompt_spans.push(Span::raw(format!(" {alt}   ")));
            }
            prompt_spans.push(Span::styled(
                "[n / Esc]",
                Style::default().fg(ERR).add_modifier(Modifier::BOLD),
            ));
            prompt_spans.push(Span::raw(" Cancel"));
            let lines = vec![
                Line::from(message.clone()),
                Line::from(""),
                Line::from(prompt_spans),
            ];
            f.render_widget(
                Paragraph::new(lines).wrap(Wrap { trim: false }).block(
                    Block::default()
                        .title(format!(" {title} "))
                        .borders(Borders::ALL)
                        .border_style(Style::default().fg(WARN)),
                ),
                rect,
            );
        }
        Modal::CtxEdit {
            model_id,
            input,
            error,
        } => {
            let rect = centered_rect(area, 58, 30);
            f.render_widget(Clear, rect);
            let mut lines = vec![
                Line::from(format!("Model: {model_id}")),
                Line::from(Span::styled(
                    "Enter token count (>= 2048) or 'default' (16384):",
                    Style::default().fg(MUTED),
                )),
                Line::from(""),
                Line::from(vec![
                    Span::styled("> ", Style::default().fg(ACCENT)),
                    Span::raw(input.value()),
                    Span::styled("▏", Style::default().fg(ACCENT)),
                ]),
            ];
            if let Some(e) = error {
                lines.push(Line::from(""));
                lines.push(Line::from(Span::styled(
                    e.clone(),
                    Style::default().fg(ERR),
                )));
            }
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "Enter apply · Esc cancel",
                Style::default().fg(MUTED),
            )));
            f.render_widget(
                Paragraph::new(lines).wrap(Wrap { trim: false }).block(
                    Block::default()
                        .title(" Edit Context Window ")
                        .borders(Borders::ALL)
                        .border_style(Style::default().fg(ACCENT)),
                ),
                rect,
            );
        }
        Modal::DiagView {
            loading,
            releases,
            error,
            scroll,
        } => {
            let rect = centered_rect(area, 82, 82);
            f.render_widget(Clear, rect);
            let mut lines = Vec::new();
            if *loading {
                lines.push(Line::from(Span::styled(
                    "Fetching recent ggml-org/llama.cpp releases from GitHub...",
                    Style::default().fg(MUTED),
                )));
            } else if let Some(e) = error {
                lines.push(Line::from(Span::styled(
                    format!("Error: {e}"),
                    Style::default().fg(ERR),
                )));
            } else {
                for r in releases {
                    let pre = if r.prerelease { " prerelease" } else { "" };
                    lines.push(Line::from(vec![
                        Span::styled(
                            format!("{}{pre}", r.tag),
                            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            format!("  ({} assets)", r.total_assets),
                            Style::default().fg(MUTED),
                        ),
                    ]));
                    for a in &r.linux_assets {
                        lines.push(Line::from(format!("    {a}")));
                    }
                    lines.push(Line::from(""));
                }
            }
            f.render_widget(
                Paragraph::new(lines)
                    .wrap(Wrap { trim: false })
                    .scroll((*scroll, 0))
                    .block(
                        Block::default()
                            .title(" llama.cpp Linux Release Assets (j/k scroll · Esc close) ")
                            .borders(Borders::ALL)
                            .border_style(Style::default().fg(ACCENT)),
                    ),
                rect,
            );
        }
        Modal::ModelPicker {
            options, selected, ..
        } => {
            let rect = centered_rect(area, 64, 60);
            f.render_widget(Clear, rect);
            let items: Vec<ListItem> = options.iter().map(|o| ListItem::new(o.clone())).collect();
            let list = List::new(items)
                .block(
                    Block::default()
                        .title(" Select Model (j/k · Enter · Esc) ")
                        .borders(Borders::ALL)
                        .border_style(Style::default().fg(ACCENT)),
                )
                .highlight_style(Style::default().fg(ACCENT).add_modifier(Modifier::BOLD))
                .highlight_symbol("▸ ");
            let mut ls = ListState::default();
            if !options.is_empty() {
                ls.select(Some((*selected).min(options.len() - 1)));
            }
            f.render_stateful_widget(list, rect, &mut ls);
        }
        Modal::RenameCommands { commands, scroll } => {
            let rect = centered_rect(area, 86, 60);
            f.render_widget(Clear, rect);
            let lines: Vec<Line<'static>> = if commands.is_empty() {
                vec![Line::from(Span::styled(
                    "No projector rename commands suggested.",
                    Style::default().fg(MUTED),
                ))]
            } else {
                commands
                    .iter()
                    .flat_map(|c| vec![Line::from(c.clone()), Line::from("")])
                    .collect()
            };
            f.render_widget(
                Paragraph::new(lines)
                    .wrap(Wrap { trim: false })
                    .scroll((*scroll, 0))
                    .block(
                        Block::default()
                            .title(" Suggested mv Commands (read-only · Esc close) ")
                            .borders(Borders::ALL)
                            .border_style(Style::default().fg(ACCENT)),
                    ),
                rect,
            );
        }
        Modal::MercariZoom {
            cards,
            selected,
            pic_idx,
        } => {
            let rect = centered_rect(area, 94, 92);
            f.render_widget(Clear, rect);
            let n = cards.len();
            let idx = (*selected).min(n.saturating_sub(1));
            let Some(card) = cards.get(idx) else {
                return;
            };
            let total_pics = card.photo_count();
            let cur_pic = if total_pics == 0 {
                0
            } else {
                (*pic_idx).min(total_pics - 1)
            };
            let outer = Block::default()
                .title(format!(
                    " Mercari Product ({}/{n} · ←/→ item · ↑/↓ pic · p: 720px pic · c: copy · o/Enter: open · Esc: close) ",
                    idx + 1
                ))
                .borders(Borders::ALL)
                .border_style(Style::default().fg(ACCENT));
            let inner = outer.inner(rect);
            f.render_widget(outer, rect);

            let cols = ratatui::layout::Layout::default()
                .direction(ratatui::layout::Direction::Horizontal)
                .constraints([
                    ratatui::layout::Constraint::Percentage(62),
                    ratatui::layout::Constraint::Percentage(38),
                ])
                .split(inner);

            let pic_title = if total_pics > 0 {
                format!(" Picture ({}/{}) ", cur_pic + 1, total_pics)
            } else {
                " Picture ".to_string()
            };
            let img_block = Block::default()
                .title(pic_title)
                .borders(Borders::ALL)
                .border_style(Style::default().fg(MUTED));
            let img_inner = img_block.inner(cols[0]);
            f.render_widget(img_block, cols[0]);
            if let Some(bytes) = card.photo_bytes_at(cur_pic) {
                let needs_rebuild = match chat.mercari_zoom_image {
                    Some((ref cached_id, cached_pic, _)) => {
                        cached_id != &card.id || cached_pic != cur_pic
                    }
                    None => true,
                };
                if needs_rebuild {
                    chat.mercari_zoom_image = image::load_from_memory(bytes).ok().map(|img| {
                        (
                            card.id.clone(),
                            cur_pic,
                            chat.image_picker.new_resize_protocol(img),
                        )
                    });
                }
                if let Some((_, _, ref mut img_state)) = chat.mercari_zoom_image {
                    f.render_stateful_widget(
                        StatefulImage::default().resize(Resize::Fit(None)),
                        img_inner,
                        img_state,
                    );
                } else {
                    f.render_widget(
                        Paragraph::new(" (could not decode image)")
                            .style(Style::default().fg(MUTED)),
                        img_inner,
                    );
                }
            } else {
                f.render_widget(
                    Paragraph::new(" (no image available)").style(Style::default().fg(MUTED)),
                    img_inner,
                );
            }

            let detail_block = Block::default()
                .title(" Details ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(MUTED));
            let mut detail_lines = vec![
                Line::from(Span::styled(
                    card.name.clone(),
                    Style::default().fg(FG).add_modifier(Modifier::BOLD),
                )),
                Line::from(""),
                Line::from(Span::styled(
                    format!("Price: ¥{}", card.price),
                    Style::default().fg(OK).add_modifier(Modifier::BOLD),
                )),
                Line::from(Span::styled(
                    format!("Condition: {}", card.condition),
                    Style::default().fg(FG),
                )),
                Line::from(""),
                Line::from(Span::styled(
                    "Link (press o to open):",
                    Style::default().fg(MUTED),
                )),
                Line::from(Span::styled(
                    card.url.clone(),
                    Style::default()
                        .fg(ACCENT)
                        .add_modifier(Modifier::UNDERLINED),
                )),
            ];
            if !card.relevance_note.is_empty() {
                detail_lines.push(Line::from(""));
                detail_lines.push(Line::from(Span::styled(
                    "Why LLM picked it:",
                    Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
                )));
                detail_lines.push(Line::from(card.relevance_note.clone()));
            }
            detail_lines.push(Line::from(""));
            detail_lines.push(Line::from(Span::styled(
                "Description:",
                Style::default().fg(MUTED),
            )));
            detail_lines.push(Line::from(card.description.clone()));
            f.render_widget(
                Paragraph::new(detail_lines)
                    .block(detail_block)
                    .wrap(Wrap { trim: false }),
                cols[1],
            );
        }
        Modal::ChatHistory { sessions, selected } => {
            let rect = centered_rect(area, 86, 70);
            f.render_widget(Clear, rect);
            let items: Vec<ListItem> = sessions
                .iter()
                .map(|s| ListItem::new(s.preview()))
                .collect();
            let list = List::new(items)
                .block(
                    Block::default()
                        .title(" Recover Conversation History (j/k · Enter restore · Esc close) ")
                        .borders(Borders::ALL)
                        .border_style(Style::default().fg(ACCENT)),
                )
                .highlight_style(Style::default().fg(ACCENT).add_modifier(Modifier::BOLD))
                .highlight_symbol("▸ ");
            let mut ls = ListState::default();
            if !sessions.is_empty() {
                ls.select(Some((*selected).min(sessions.len() - 1)));
            }
            f.render_stateful_widget(list, rect, &mut ls);
        }
        Modal::MemorySearch {
            input,
            items,
            selected,
            loading,
        } => {
            let rect = centered_rect(area, 86, 74);
            f.render_widget(Clear, rect);
            let title = if *loading {
                " Activity Memories (searching with qwen3-embed + FTS5...) "
            } else {
                " Activity Memories (Type to filter · Enter hybrid search · Del forget · Esc close) "
            };
            let block = Block::default()
                .title(title)
                .borders(Borders::ALL)
                .border_style(Style::default().fg(ACCENT));
            let inner = block.inner(rect);
            f.render_widget(block, rect);

            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(2), Constraint::Min(3)])
                .split(inner);

            let query_line = Line::from(vec![
                Span::styled(
                    "Query: ",
                    Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
                ),
                Span::raw(input.value()),
                Span::styled("▏", Style::default().fg(ACCENT)),
            ]);
            f.render_widget(Paragraph::new(query_line), chunks[0]);

            if items.is_empty() {
                let empty_msg = if input.value().trim().is_empty() {
                    "No memories stored yet. Chat normally or use /remember <text>."
                } else {
                    "No matching memories found."
                };
                f.render_widget(
                    Paragraph::new(Span::styled(empty_msg, Style::default().fg(MUTED))),
                    chunks[1],
                );
            } else {
                let list_items: Vec<ListItem> = items
                    .iter()
                    .map(|m| {
                        let tag_s = if m.tags.is_empty() {
                            String::new()
                        } else {
                            format!(" [{}]", m.tags)
                        };
                        let line = Line::from(vec![
                            Span::styled(format!("#{} ", m.id), Style::default().fg(ACCENT)),
                            Span::styled(
                                format!("({}){} ", m.meta, tag_s),
                                Style::default().fg(MUTED),
                            ),
                            Span::raw(&m.content),
                        ]);
                        ListItem::new(line)
                    })
                    .collect();
                let list = List::new(list_items)
                    .highlight_style(Style::default().fg(ACCENT).add_modifier(Modifier::BOLD))
                    .highlight_symbol("▸ ");
                let mut ls = ListState::default();
                ls.select(Some((*selected).min(items.len() - 1)));
                f.render_stateful_widget(list, chunks[1], &mut ls);
            }
        }
        Modal::BrowserEdit { input, error } => {
            let rect = centered_rect(area, 72, 26);
            f.render_widget(Clear, rect);
            let mut lines = vec![
                Line::from(Span::styled(
                    "Browser command (stored in ~/llm/settings.json):",
                    Style::default().fg(MUTED),
                )),
                Line::from(Span::styled(
                    "Examples: xdg-open · firefox · flatpak run org.mozilla.firefox · flatpak run com.brave.Browser",
                    Style::default().fg(MUTED),
                )),
                Line::from(""),
                Line::from(vec![
                    Span::styled("> ", Style::default().fg(ACCENT)),
                    Span::raw(input.value()),
                    Span::styled("▏", Style::default().fg(ACCENT)),
                ]),
            ];
            if let Some(err) = error {
                lines.push(Line::from(""));
                lines.push(Line::from(Span::styled(
                    err.clone(),
                    Style::default().fg(ERR),
                )));
            }
            f.render_widget(
                Paragraph::new(lines).wrap(Wrap { trim: false }).block(
                    Block::default()
                        .title(" Configure Browser (Enter save · Esc cancel) ")
                        .borders(Borders::ALL)
                        .border_style(Style::default().fg(ACCENT)),
                ),
                rect,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::app::Toast;
    use std::time::{Duration, Instant};

    #[test]
    fn test_build_toast_lines_wraps_to_width() {
        let toast = Toast {
            message: "Error: connection refused while talking to http://127.0.0.1:8080/v1/chat/completions".into(),
            kind: ToastKind::Error,
            expires_at: Instant::now() + Duration::from_secs(5),
        };
        let lines = build_toast_lines("NORMAL", ACCENT, &toast, 40);
        assert!(lines.len() >= 3, "expected wrapped lines, got {}", lines.len());
        for line in &lines {
            let w = line.width();
            assert!(w <= 40, "line exceeded window width 40: {w}");
        }
    }
}
