use crate::agent::guardrails::{AuditEntry, SpendTracker};
use crate::agent::metrics::AgentMetrics;
use crate::agent::{
    self, Ask, AutoDecision, Client, NewsItem, Order, Proof, Reply, Settings, Tool,
};
use crate::identity::{self, IdentityStatus, Signing};
use crate::tui::text::{TextInput, truncate_display, wrap_text};
use crate::tui::ui::{ACCENT, ERR, FG, MUTED, OK, WARN};
use mcp_open_access::x402_lightning::Network;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap};
use std::path::Path;
use std::sync::Arc;

/// Active sub-view in Tab 8 (`Agent`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentView {
    Tools,
    News,
    Payments,
}

/// The text being edited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentField {
    Site,
    Args,
    Preimage,
    Address,
    DiscoverSite,
}

pub struct AgentState {
    pub site: TextInput,
    pub args: TextInput,
    pub preimage: TextInput,
    /// Where the agent's public key is published, while it is edited.
    pub address: TextInput,
    pub signing: Signing,
    pub field: AgentField,
    pub network: Network,
    /// The command that pays, from the environment.
    pub wallet: Option<String>,
    pub client: Option<Client>,
    pub tools: Vec<Tool>,
    pub selected: usize,
    pub running: bool,
    /// The wallet may be paying: this can't be taken back, so it isn't cancelled.
    pub paying: bool,
    pub status: String,
    pub error: Option<String>,
    pub reply: Option<Reply>,
    /// Paid for, and not taken by the site yet.
    pub paid: Option<(Order, Proof)>,
    pub show_qr: bool,
    pub scroll: usize,
    pub settings: Settings,
    pub tracker: SpendTracker,
    pub balance_sats: Option<u64>,
    pub last_decision: Option<AutoDecision>,
    pub metrics: Option<Arc<AgentMetrics>>,
    pub identity_status: IdentityStatus,
    pub view: AgentView,
    pub news_items: Vec<NewsItem>,
    pub news_selected: usize,
    pub news_article: Option<String>,
    pub news_scroll: usize,
    pub discover_site: TextInput,
    pub discover_max: usize,
    pub payment_log: Vec<AuditEntry>,
    pub payment_scroll: usize,
}

impl Default for AgentState {
    fn default() -> Self {
        let (set, error) = match Settings::load() {
            Ok(s) => (s, None),
            // A misspelt network never means real money.
            Err(e) => (
                Settings {
                    site: agent::DEFAULT_SITE.into(),
                    network: Network::Testnet3,
                    wallet: None,
                    cashu_command: None,
                    cashu_balance_command: None,
                    guardrails: agent::guardrails::Guardrails::default(),
                    metrics_addr: None,
                    discover_site: agent::discover::DEFAULT_DISCOVER_SITE.into(),
                    discover_max: agent::discover::DEFAULT_DISCOVER_MAX,
                    llm_home: dirs::home_dir().unwrap_or_default().join("llm"),
                },
                Some(e.to_string()),
            ),
        };
        let home = dirs::home_dir().unwrap_or_default().join("llm");
        let tracker = SpendTracker::load(&home);
        let payment_log = tracker.recent_audit(100);
        Self {
            site: TextInput::new(set.site.clone()),
            args: TextInput::new("{}"),
            preimage: TextInput::default(),
            address: TextInput::default(),
            discover_site: TextInput::new(set.discover_site.clone()),
            discover_max: set.discover_max,
            payment_log,
            payment_scroll: 0,
            signing: Signing::from_env(),
            field: AgentField::Args,
            network: set.network,
            wallet: set.wallet.clone(),
            client: None,
            tools: Vec::new(),
            selected: 0,
            running: false,
            paying: false,
            status: String::new(),
            error,
            reply: None,
            paid: None,
            show_qr: false,
            scroll: 0,
            settings: set,
            tracker,
            balance_sats: None,
            last_decision: None,
            metrics: None,
            identity_status: IdentityStatus::Disabled,
            view: AgentView::Tools,
            news_items: Vec::new(),
            news_selected: 0,
            news_article: None,
            news_scroll: 0,
        }
    }
}

impl AgentState {
    pub fn apply_settings(&mut self, set: Settings, llm_home: &Path) {
        self.site.set_value(set.site.clone());
        self.discover_site.set_value(set.discover_site.clone());
        self.discover_max = set.discover_max;
        self.network = set.network;
        self.wallet = set.wallet.clone();
        self.settings = set;
        self.tracker = SpendTracker::load(llm_home);
        self.payment_log = self.tracker.recent_audit(100);
        let cfg = crate::config::AppConfig::load().ok();
        if let Some(c) = cfg {
            self.identity_status = identity::status(&c);
        }
    }

    pub fn tool(&self) -> Option<&Tool> {
        self.tools.get(self.selected)
    }

    pub fn select(&mut self, i: usize) {
        if i < self.tools.len() {
            self.selected = i;
            self.args.set_value(self.tools[i].args.clone());
        }
    }

    pub fn input_mut(&mut self) -> &mut TextInput {
        match self.field {
            AgentField::Site => &mut self.site,
            AgentField::Args => &mut self.args,
            AgentField::Preimage => &mut self.preimage,
            AgentField::Address => &mut self.address,
            AgentField::DiscoverSite => &mut self.discover_site,
        }
    }

    /// The x402 terms that wait to be paid.
    pub fn order(&self) -> Option<&Order> {
        match &self.reply.as_ref()?.ask {
            Some(Ask::X402(o)) => Some(o),
            _ => None,
        }
    }

    pub fn invoice(&self) -> Option<&str> {
        match self.reply.as_ref()?.ask.as_ref()? {
            Ask::X402(o) => Some(&o.quote.invoice),
            Ask::Bill(b) => Some(&b.invoice),
            Ask::Http402(_) | Ask::Refused(_) => None,
        }
    }
}

fn money_color(n: Network) -> Color {
    match n {
        Network::Testnet3 => OK,
        Network::Mainnet => ERR,
    }
}

pub fn render(f: &mut Frame, area: Rect, state: &AgentState, editing: bool, spinner: char) {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(3),
            Constraint::Length(9),
            Constraint::Min(5),
        ])
        .split(area);
    render_view_bar(f, rows[0], state);
    render_header(f, rows[1], state, editing, spinner);
    if state.view == AgentView::News {
        render_news(
            f,
            Rect::new(
                rows[2].x,
                rows[2].y,
                rows[2].width,
                rows[2].height + rows[3].height,
            ),
            state,
        );
        return;
    }
    if state.view == AgentView::Payments {
        render_payments(
            f,
            Rect::new(
                rows[2].x,
                rows[2].y,
                rows[2].width,
                rows[2].height + rows[3].height,
            ),
            state,
        );
        return;
    }
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(45), Constraint::Percentage(55)])
        .split(rows[2]);
    render_tools(f, cols[0], state);
    render_request(f, cols[1], state, editing);
    render_answer(f, rows[3], state, editing);
}

fn render_view_bar(f: &mut Frame, area: Rect, state: &AgentState) {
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
        item("Tools", state.view == AgentView::Tools),
        item("News Reader (auto-tip)", state.view == AgentView::News),
        item("Payment Log", state.view == AgentView::Payments),
        Span::styled("  w: view · L: log  ·  ", Style::default().fg(MUTED)),
        Span::styled(
            format!(
                "d: discover {} (max {})  ·  D: site  ·  [/]: max",
                truncate_display(state.discover_site.value(), 20),
                state.discover_max
            ),
            Style::default().fg(MUTED),
        ),
    ]);
    f.render_widget(Paragraph::new(line), area);
}

fn render_news(f: &mut Frame, area: Rect, state: &AgentState) {
    let cols = if area.width >= 96 {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(45), Constraint::Percentage(55)])
            .split(area)
    } else {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(45), Constraint::Percentage(55)])
            .split(area)
    };

    let list_block = panel(" Headlines (r: refresh · Enter: read & auto-tip) ");
    if state.news_items.is_empty() {
        let hint = if let Some(err) = &state.error {
            Line::from(Span::styled(format!(" {err}"), Style::default().fg(ERR)))
        } else {
            Line::from(Span::styled(
                " Press r to load front-page news (auto-tips within guardrails).",
                Style::default().fg(MUTED),
            ))
        };
        f.render_widget(
            Paragraph::new(hint).wrap(Wrap { trim: false }).block(list_block),
            cols[0],
        );
    } else {
        let w = cols[0].width.saturating_sub(5) as usize;
        let items: Vec<ListItem> = state
            .news_items
            .iter()
            .map(|n| ListItem::new(Line::from(truncate_display(&n.title, w.max(10)))))
            .collect();
        let list = List::new(items)
            .block(list_block)
            .highlight_style(Style::default().fg(ACCENT).add_modifier(Modifier::BOLD))
            .highlight_symbol("▸ ");
        let mut ls = ListState::default();
        ls.select(Some(state.news_selected.min(state.news_items.len() - 1)));
        f.render_stateful_widget(list, cols[0], &mut ls);
    }

    let reader_block = panel(" Reader (J/K: scroll) ");
    let inner = reader_block.inner(cols[1]);
    f.render_widget(reader_block, cols[1]);
    let mut lines: Vec<Line<'static>> = Vec::new();
    let width = inner.width.max(10) as usize;
    if let Some(sel) = state.news_items.get(state.news_selected) {
        for l in wrap_text(&sel.title, width) {
            lines.push(Line::from(Span::styled(
                l,
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
            )));
        }
        if !sel.meta.is_empty() {
            lines.push(Line::from(Span::styled(
                sel.meta.clone(),
                Style::default().fg(MUTED),
            )));
        }
        lines.push(Line::from(""));
    }
    let body_text = state
        .news_article
        .as_deref()
        .or_else(|| {
            state
                .news_items
                .get(state.news_selected)
                .and_then(|n| n.body.as_deref())
        })
        .or_else(|| state.reply.as_ref().map(|r| r.text.as_str()))
        .unwrap_or("Select a story and press Enter to read.");
    for l in wrap_text(body_text, width) {
        lines.push(Line::from(Span::styled(l, Style::default().fg(FG))));
    }
    let top = state
        .news_scroll
        .min(lines.len().saturating_sub(inner.height as usize));
    let view: Vec<Line> = lines
        .into_iter()
        .skip(top)
        .take(inner.height as usize)
        .collect();
    f.render_widget(Paragraph::new(view), inner);
}

fn render_payments(f: &mut Frame, area: Rect, state: &AgentState) {
    let block = panel(" Payment & Tip Log (r: reload · J/K: scroll · L: back) ");
    let inner = block.inner(area);
    f.render_widget(block, area);
    if state.payment_log.is_empty() {
        let hint = Line::from(Span::styled(
            " No autonomous payments or tips recorded yet (agent-payments.jsonl).",
            Style::default().fg(MUTED),
        ));
        f.render_widget(Paragraph::new(hint), inner);
        return;
    }
    let width = inner.width.max(10) as usize;
    let mut lines: Vec<Line<'static>> = Vec::new();
    for entry in &state.payment_log {
        let col = if entry.decision == "paid" { OK } else { WARN };
        let ts = entry.ts.get(..19).unwrap_or(&entry.ts).replace('T', " ");
        let reason = entry
            .reason
            .as_deref()
            .map(|r| format!(" — {r}"))
            .unwrap_or_default();
        let text = format!(
            "{ts}  [{}] {} {} · {} sats · {}@{}{} (day: {} sats)",
            entry.decision.to_uppercase(),
            entry.kind,
            entry.protocol,
            entry.amount_sats,
            entry.tool,
            entry.host,
            reason,
            entry.day_spent_sats,
        );
        for l in wrap_text(&text, width) {
            lines.push(Line::from(Span::styled(l, Style::default().fg(col))));
        }
    }
    let top = state
        .payment_scroll
        .min(lines.len().saturating_sub(inner.height as usize));
    let view: Vec<Line> = lines
        .into_iter()
        .skip(top)
        .take(inner.height as usize)
        .collect();
    f.render_widget(Paragraph::new(view), inner);
}

/// A one-line input that keeps the cursor in view.
fn render_input(f: &mut Frame, area: Rect, label: &str, input: &TextInput, editing: bool) {
    let label_w = label.chars().count() as u16;
    let room = area.width.saturating_sub(label_w).max(1) as usize;
    let mut value: String = input.value().replace('\n', " ");
    let mut col = input.cursor_line_col().1;
    if editing && col >= room {
        let cut = col + 1 - room;
        value = value.chars().skip(cut).collect();
        col -= cut;
    }
    let line = Line::from(vec![
        Span::styled(label.to_string(), Style::default().fg(MUTED)),
        Span::styled(
            truncate_display(&value, room),
            Style::default().fg(if editing { ACCENT } else { FG }),
        ),
    ]);
    f.render_widget(Paragraph::new(line), area);
    if editing {
        f.set_cursor_position((area.x + label_w + col as u16, area.y));
    }
}

fn render_header(f: &mut Frame, area: Rect, state: &AgentState, editing: bool, spinner: char) {
    let [site, info, auto_bar] = [0, 1, 2].map(|y| Rect::new(area.x, area.y + y, area.width, 1));
    render_input(
        f,
        site,
        " Site:  ",
        &state.site,
        editing && state.field == AgentField::Site,
    );
    let bold = Modifier::BOLD;
    let mut spans = vec![
        Span::styled(" Money: ", Style::default().fg(MUTED)),
        Span::styled(
            agent::money(state.network),
            Style::default()
                .fg(money_color(state.network))
                .add_modifier(bold),
        ),
        Span::styled("  ·  ", Style::default().fg(MUTED)),
    ];
    if state.running {
        spans.push(Span::styled(
            format!("{spinner} {}", state.status),
            Style::default().fg(WARN),
        ));
    } else {
        let col = match state.signing {
            Signing::Off => MUTED,
            Signing::On => OK,
            Signing::Bad => WARN,
        };
        spans.push(Span::styled(
            format!("calls: {}", state.signing.words()),
            Style::default().fg(col),
        ));
        spans.push(Span::styled("  ·  ", Style::default().fg(MUTED)));
        let wallet = state.wallet.as_ref().map_or("wallet: by hand".into(), |w| {
            format!(
                "wallet: {}",
                w.split_whitespace()
                    .next()
                    .and_then(|p| p.rsplit('/').next())
                    .unwrap_or("")
            )
        });
        spans.push(Span::styled(wallet, Style::default().fg(MUTED)));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), info);

    let g = &state.settings.guardrails;
    let tip_badge = if g.auto_tip {
        "AUTO-TIP ON"
    } else {
        "AUTO-TIP OFF"
    };
    let p402_badge = if g.auto_pay_402 {
        "AUTO-402 ON"
    } else {
        "AUTO-402 OFF"
    };
    let mut auto_spans = vec![
        Span::styled(" ", Style::default()),
        Span::styled(
            tip_badge,
            Style::default().fg(if g.auto_tip { OK } else { MUTED }),
        ),
        Span::styled(" · ", Style::default().fg(MUTED)),
        Span::styled(
            p402_badge,
            Style::default().fg(if g.auto_pay_402 { OK } else { MUTED }),
        ),
        Span::styled(
            format!(
                " · Sess {}/{} · Day {}/{} sats",
                state.tracker.session_spent_sats(),
                g.max_sats_per_session,
                state.tracker.day_spent_sats(),
                g.max_sats_per_day
            ),
            Style::default().fg(FG),
        ),
    ];
    if let Some(bal) = state.balance_sats {
        auto_spans.push(Span::styled(
            format!(" · Bal {bal} sats"),
            Style::default().fg(ACCENT),
        ));
    }
    if let Some(dec) = &state.last_decision {
        let col = if dec.decision == "paid" { OK } else { WARN };
        auto_spans.push(Span::styled(
            format!(" · {}", truncate_display(&dec.summary_line(), 42)),
            Style::default().fg(col),
        ));
    } else {
        auto_spans.push(Span::styled(
            format!(" · ID: {}", state.identity_status.label()),
            Style::default().fg(MUTED),
        ));
    }
    f.render_widget(Paragraph::new(Line::from(auto_spans)), auto_bar);
}

fn panel(title: &str) -> Block<'_> {
    Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(MUTED))
}

fn render_tools(f: &mut Frame, area: Rect, state: &AgentState) {
    let block = panel(" Tools (r: load) ");
    if state.tools.is_empty() {
        let hint = Line::from(Span::styled(
            " Press r to ask the site for its tools.",
            Style::default().fg(MUTED),
        ));
        f.render_widget(Paragraph::new(hint).block(block), area);
        return;
    }
    let width = area.width.saturating_sub(4) as usize;
    let items: Vec<ListItem> = state
        .tools
        .iter()
        .map(|t| {
            let name = truncate_display(&t.name, 20);
            let price = truncate_display(
                t.price.as_deref().unwrap_or("free"),
                width.saturating_sub(21),
            );
            let col = if t.price.is_some() { WARN } else { MUTED };
            ListItem::new(Line::from(vec![
                Span::raw(format!("{name:<21}")),
                Span::styled(price, Style::default().fg(col)),
            ]))
        })
        .collect();
    let list = List::new(items)
        .block(block)
        .highlight_style(Style::default().fg(ACCENT).add_modifier(Modifier::BOLD))
        .highlight_symbol("▸ ");
    let mut ls = ListState::default();
    ls.select(Some(state.selected));
    f.render_stateful_widget(list, area, &mut ls);
}

fn render_request(f: &mut Frame, area: Rect, state: &AgentState, editing: bool) {
    let block = panel(" Call (e: arguments · Enter: call) ");
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.height == 0 {
        return;
    }
    let row = Rect { height: 1, ..inner };
    render_input(
        f,
        row,
        "Arguments: ",
        &state.args,
        editing && state.field == AgentField::Args,
    );
    let about = state.tool().map(|t| t.about.as_str()).unwrap_or("");
    let lines: Vec<Line> = wrap_text(about, inner.width.max(10) as usize)
        .into_iter()
        .map(|l| Line::from(Span::styled(l, Style::default().fg(MUTED))))
        .collect();
    f.render_widget(
        Paragraph::new(lines),
        Rect {
            y: inner.y + 1,
            height: inner.height - 1,
            ..inner
        },
    );
}

fn answer_lines(state: &AgentState, width: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut put = |text: &str, col: Color| {
        lines.extend(
            wrap_text(text, width)
                .into_iter()
                .map(|l| Line::from(Span::styled(l, Style::default().fg(col)))),
        );
    };
    if let Some(e) = &state.error {
        put(e, ERR);
        put("", FG);
    }
    if let Some((o, _)) = &state.paid {
        put(
            &format!(
                "Paid {}, and the site has not taken the proof yet. Press p to send it again.",
                agent::sats(o.quote.msat)
            ),
            WARN,
        );
        put("", FG);
    }
    let Some(r) = &state.reply else {
        if let Some((ok, words)) = state.client.as_ref().and_then(|c| c.identity.as_ref()) {
            put(words, if *ok { OK } else { ERR });
        }
        return lines;
    };
    for (ok, words) in [&r.identity, &r.payment].into_iter().flatten() {
        put(words, if *ok { OK } else { ERR });
        put("", FG);
    }
    match &r.ask {
        Some(Ask::X402(o)) => {
            put(&r.text, WARN);
            for (k, v) in o.terms() {
                put(&format!("{k:<10}{v}"), FG);
            }
            put("", FG);
            put(
                if state.wallet.is_some() {
                    "p: pay with your wallet command · Q: QR code · i: paste a preimage"
                } else {
                    "Q: QR code to pay from any wallet, then i: paste the preimage it shows"
                },
                ACCENT,
            );
            put(&o.quote.invoice, MUTED);
        }
        Some(Ask::Http402(ch)) => {
            put(
                &format!(
                    "HTTP 402 Payment Required ({} challenge(s)). Enable --auto-pay-402 / LLM_AUTO_PAY_402=true to pay automatically.",
                    ch.len()
                ),
                WARN,
            );
        }
        Some(Ask::Refused(why)) => put(
            &format!("The site asks for a payment, and it can't be made: {why}."),
            ERR,
        ),
        Some(Ask::Bill(b)) => {
            put(
                &format!(
                    "A Lightning invoice for {}, {}. Q: QR code to pay it from any wallet.",
                    b.amount, b.money
                ),
                WARN,
            );
            if b.opens {
                put(
                    "Once it is paid, press Enter to make the call again.",
                    ACCENT,
                );
            }
            put("", FG);
            put(&r.text, FG);
        }
        None => put(&r.text, if r.failed { ERR } else { FG }),
    }
    lines
}

fn render_answer(f: &mut Frame, area: Rect, state: &AgentState, editing: bool) {
    let block = panel(" Answer (J/K: scroll) ");
    let mut inner = block.inner(area);
    f.render_widget(block, area);
    let asked = match state.field {
        AgentField::Preimage => Some(("Preimage: ", &state.preimage)),
        AgentField::Address => Some(("Public key published at: ", &state.address)),
        AgentField::DiscoverSite => Some(("Discover site: ", &state.discover_site)),
        AgentField::Site | AgentField::Args => None,
    };
    if let Some((label, input)) = asked.filter(|_| editing && inner.height > 1) {
        render_input(f, Rect { height: 1, ..inner }, label, input, true);
        inner = Rect {
            y: inner.y + 1,
            height: inner.height - 1,
            ..inner
        };
    }
    let lines = answer_lines(state, inner.width.max(10) as usize);
    let top = state
        .scroll
        .min(lines.len().saturating_sub(inner.height as usize));
    let view: Vec<Line> = lines
        .into_iter()
        .skip(top)
        .take(inner.height as usize)
        .collect();
    f.render_widget(Paragraph::new(view), inner);
}

/// The invoice over the whole screen, so that a phone can read it.
pub fn render_qr(f: &mut Frame, area: Rect, state: &AgentState) {
    let Some(invoice) = state.invoice() else {
        return;
    };
    f.render_widget(Clear, area);
    let code = agent::qr(invoice).unwrap_or_default();
    let (w, h) = (
        code.first().map_or(0, |l| l.chars().count()) as u16,
        code.len() as u16,
    );
    if w == 0 || w > area.width || h + 1 > area.height {
        let words = format!(
            "The window is too small for the QR code: it takes {w} columns and {} rows. Any key: back\n\n{invoice}",
            h + 1
        );
        let lines: Vec<Line> = wrap_text(&words, area.width.max(1) as usize)
            .into_iter()
            .map(Line::from)
            .collect();
        f.render_widget(Paragraph::new(lines), area);
        return;
    }
    let style = Style::default()
        .fg(Color::Rgb(0, 0, 0))
        .bg(Color::Rgb(255, 255, 255));
    let lines: Vec<Line> = code
        .into_iter()
        .map(|l| Line::from(Span::styled(l, style)))
        .collect();
    f.render_widget(
        Paragraph::new(lines),
        Rect::new(area.x + (area.width - w) / 2, area.y, w, h),
    );
    let foot = Line::from(Span::styled(
        " Pay with a Lightning wallet · any key: back",
        Style::default().fg(MUTED),
    ));
    f.render_widget(
        Paragraph::new(foot),
        Rect::new(area.x, area.y + h, area.width, 1),
    );
}
