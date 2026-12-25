use crate::agent::{self, Ask, Client, Order, Proof, Reply, Settings, Tool};
use crate::identity::Signing;
use crate::tui::text::{truncate_display, wrap_text, TextInput};
use crate::tui::ui::{ACCENT, ERR, FG, MUTED, OK, WARN};
use mcp_open_access::x402_lightning::Network;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph};
use ratatui::Frame;

/// The text being edited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentField {
    Site,
    Args,
    Preimage,
    Address,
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
}

impl Default for AgentState {
    fn default() -> Self {
        let (set, error) = match Settings::load() {
            Ok(s) => (s, None),
            // A misspelt network never means real money.
            Err(e) => (Settings { site: agent::DEFAULT_SITE.into(), network: Network::Testnet3, wallet: None }, Some(e.to_string())),
        };
        Self {
            site: TextInput::new(set.site),
            args: TextInput::new("{}"),
            preimage: TextInput::default(),
            address: TextInput::default(),
            signing: Signing::Off,
            field: AgentField::Args,
            network: set.network,
            wallet: set.wallet,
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
        }
    }
}

impl AgentState {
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
            Ask::Refused(_) => None,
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
        .constraints([Constraint::Length(2), Constraint::Length(9), Constraint::Min(5)])
        .split(area);
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(45), Constraint::Percentage(55)])
        .split(rows[1]);
    render_header(f, rows[0], state, editing, spinner);
    render_tools(f, cols[0], state);
    render_request(f, cols[1], state, editing);
    render_answer(f, rows[2], state, editing);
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
        Span::styled(truncate_display(&value, room), Style::default().fg(if editing { ACCENT } else { FG })),
    ]);
    f.render_widget(Paragraph::new(line), area);
    if editing {
        f.set_cursor_position((area.x + label_w + col as u16, area.y));
    }
}

fn render_header(f: &mut Frame, area: Rect, state: &AgentState, editing: bool, spinner: char) {
    let [site, info] = [0, 1].map(|y| Rect::new(area.x, area.y + y, area.width, 1));
    render_input(f, site, " Site:  ", &state.site, editing && state.field == AgentField::Site);
    let bold = Modifier::BOLD;
    let mut spans = vec![
        Span::styled(" Money: ", Style::default().fg(MUTED)),
        Span::styled(agent::money(state.network), Style::default().fg(money_color(state.network)).add_modifier(bold)),
        Span::styled("  ·  ", Style::default().fg(MUTED)),
    ];
    if state.running {
        spans.push(Span::styled(format!("{spinner} {}", state.status), Style::default().fg(WARN)));
    } else {
        let col = match state.signing {
            Signing::Off => MUTED,
            Signing::On => OK,
            Signing::Bad => WARN,
        };
        spans.push(Span::styled(format!("calls: {}", state.signing.words()), Style::default().fg(col)));
        spans.push(Span::styled("  ·  ", Style::default().fg(MUTED)));
        let wallet = state.wallet.as_ref().map_or("wallet: by hand".into(), |w| {
            format!("wallet: {}", w.split_whitespace().next().and_then(|p| p.rsplit('/').next()).unwrap_or(""))
        });
        spans.push(Span::styled(wallet, Style::default().fg(MUTED)));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), info);
}

fn panel(title: &str) -> Block<'_> {
    Block::default().title(title).borders(Borders::ALL).border_style(Style::default().fg(MUTED))
}

fn render_tools(f: &mut Frame, area: Rect, state: &AgentState) {
    let block = panel(" Tools (r: load) ");
    if state.tools.is_empty() {
        let hint = Line::from(Span::styled(" Press r to ask the site for its tools.", Style::default().fg(MUTED)));
        f.render_widget(Paragraph::new(hint).block(block), area);
        return;
    }
    let width = area.width.saturating_sub(4) as usize;
    let items: Vec<ListItem> = state
        .tools
        .iter()
        .map(|t| {
            let name = truncate_display(&t.name, 20);
            let price = truncate_display(t.price.as_deref().unwrap_or("free"), width.saturating_sub(21));
            let col = if t.price.is_some() { WARN } else { MUTED };
            ListItem::new(Line::from(vec![Span::raw(format!("{name:<21}")), Span::styled(price, Style::default().fg(col))]))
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
    render_input(f, row, "Arguments: ", &state.args, editing && state.field == AgentField::Args);
    let about = state.tool().map(|t| t.about.as_str()).unwrap_or("");
    let lines: Vec<Line> = wrap_text(about, inner.width.max(10) as usize)
        .into_iter()
        .map(|l| Line::from(Span::styled(l, Style::default().fg(MUTED))))
        .collect();
    f.render_widget(Paragraph::new(lines), Rect { y: inner.y + 1, height: inner.height - 1, ..inner });
}

fn answer_lines(state: &AgentState, width: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut put = |text: &str, col: Color| {
        lines.extend(wrap_text(text, width).into_iter().map(|l| Line::from(Span::styled(l, Style::default().fg(col)))));
    };
    if let Some(e) = &state.error {
        put(e, ERR);
        put("", FG);
    }
    if let Some((o, _)) = &state.paid {
        put(&format!("Paid {}, and the site has not taken the proof yet. Press p to send it again.", agent::sats(o.quote.msat)), WARN);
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
        Some(Ask::Refused(why)) => put(&format!("The site asks for a payment, and it can't be made: {why}."), ERR),
        Some(Ask::Bill(b)) => {
            put(&format!("A Lightning invoice for {}, {}. Q: QR code to pay it from any wallet.", b.amount, b.money), WARN);
            if b.opens {
                put("Once it is paid, press Enter to make the call again.", ACCENT);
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
        AgentField::Site | AgentField::Args => None,
    };
    if let Some((label, input)) = asked.filter(|_| editing && inner.height > 1) {
        render_input(f, Rect { height: 1, ..inner }, label, input, true);
        inner = Rect { y: inner.y + 1, height: inner.height - 1, ..inner };
    }
    let lines = answer_lines(state, inner.width.max(10) as usize);
    let top = state.scroll.min(lines.len().saturating_sub(inner.height as usize));
    let view: Vec<Line> = lines.into_iter().skip(top).take(inner.height as usize).collect();
    f.render_widget(Paragraph::new(view), inner);
}

/// The invoice over the whole screen, so that a phone can read it.
pub fn render_qr(f: &mut Frame, area: Rect, state: &AgentState) {
    let Some(invoice) = state.invoice() else { return };
    f.render_widget(Clear, area);
    let code = agent::qr(invoice).unwrap_or_default();
    let (w, h) = (code.first().map_or(0, |l| l.chars().count()) as u16, code.len() as u16);
    if w == 0 || w > area.width || h + 1 > area.height {
        let words = format!("The window is too small for the QR code: it takes {w} columns and {} rows. Any key: back\n\n{invoice}", h + 1);
        let lines: Vec<Line> = wrap_text(&words, area.width.max(1) as usize).into_iter().map(Line::from).collect();
        f.render_widget(Paragraph::new(lines), area);
        return;
    }
    let style = Style::default().fg(Color::Rgb(0, 0, 0)).bg(Color::Rgb(255, 255, 255));
    let lines: Vec<Line> = code.into_iter().map(|l| Line::from(Span::styled(l, style))).collect();
    f.render_widget(Paragraph::new(lines), Rect::new(area.x + (area.width - w) / 2, area.y, w, h));
    let foot = Line::from(Span::styled(" Pay with a Lightning wallet · any key: back", Style::default().fg(MUTED)));
    f.render_widget(Paragraph::new(foot), Rect::new(area.x, area.y + h, area.width, 1));
}
