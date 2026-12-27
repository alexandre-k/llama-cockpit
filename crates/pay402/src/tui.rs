//! Interactive Ratatui + Crossterm TUI for the multi-protocol HTTP 402 client.
//!
//! Async networking runs on a dedicated Tokio task communicating with the UI loop
//! over `mpsc` channels. Raw secrets (Bearer tokens, preimages, macaroon signatures,
//! Cashu secrets, and private keys) are never logged or rendered in the UI.

use std::io::{self, Stdout};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crossterm::event::{self as ct_event, Event as CtEvent, KeyCode, KeyEvent, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use mcp_open_access::client::{CashuWallet, LightningWallet, RailPreference, SpendingPolicy};
use mcp_open_access::core::{Redacted, RequestSnapshot, Unit};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap};
use ratatui::{Frame, Terminal};
use tokio::sync::mpsc;

use crate::Pay402Args;
use crate::client::{
    InitialOutcome, InspectedChallenge, ParsedReceipt, Pay402Config, Pay402Session, PolicyVerdict,
    RetryOutcome, SessionLedger, SharedInvoiceSummary,
};
use crate::wallets::{
    CommandLightningWallet, ConfigurableCashuWallet, MockLightningWallet, PhoenixdLightningWallet,
};

const BG_ACCENT: Color = Color::Cyan;
const OK: Color = Color::Green;
const WARN: Color = Color::Yellow;
const ERR: Color = Color::Red;
const MUTED: Color = Color::DarkGray;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditField {
    Url,
    Body,
    Bearer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HttpMethod {
    Get,
    Post,
}

impl HttpMethod {
    fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
        }
    }

    fn to_reqwest(self) -> reqwest::Method {
        match self {
            Self::Get => reqwest::Method::GET,
            Self::Post => reqwest::Method::POST,
        }
    }

    fn toggle(self) -> Self {
        match self {
            Self::Get => Self::Post,
            Self::Post => Self::Get,
        }
    }
}

enum WorkerCmd {
    SendInitial {
        method: reqwest::Method,
        url: String,
        body: Vec<u8>,
        bearer: Option<Redacted<String>>,
    },
    PayAndRetry {
        challenge: Box<InspectedChallenge>,
        snapshot: RequestSnapshot,
        bearer: Option<Redacted<String>>,
    },
    ToggleInsecureHttp(bool),
    MoveRailUp(usize),
}

enum WorkerEvent {
    Initial(Result<InitialOutcome, String>),
    Retry(Result<RetryOutcome, String>),
    StateSync {
        accept_payment: Option<String>,
        allow_insecure_http: bool,
        rails: Vec<RailPreference>,
        policy: SpendingPolicy,
        ledger: SessionLedger,
    },
}

struct TerminalGuard {
    terminal: Terminal<CrosstermBackend<Stdout>>,
}

impl TerminalGuard {
    fn enter() -> anyhow::Result<Self> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        if let Err(e) = execute!(stdout, EnterAlternateScreen) {
            let _ = disable_raw_mode();
            return Err(e.into());
        }
        let backend = CrosstermBackend::new(stdout);
        let terminal = Terminal::new(backend)?;
        Ok(Self { terminal })
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(
            self.terminal.backend_mut(),
            LeaveAlternateScreen,
            crossterm::cursor::Show
        );
    }
}

struct UiState {
    url: String,
    method: HttpMethod,
    body: String,
    bearer: Redacted<String>,
    editing: Option<EditField>,
    edit_buf: String,
    auto_pay: bool,
    allow_insecure_http: bool,
    accept_payment: Option<String>,
    rails: Vec<RailPreference>,
    policy: SpendingPolicy,
    ledger: SessionLedger,
    busy: bool,
    status_line: String,
    // Challenge inspector state
    snapshot: Option<RequestSnapshot>,
    challenges: Vec<InspectedChallenge>,
    selected_challenge: usize,
    shared_invoice: SharedInvoiceSummary,
    awaiting_confirm: bool,
    // Receipt / response pane
    response_status: Option<u16>,
    response_body: String,
    receipt: ParsedReceipt,
    last_credential_header: Option<String>,
    last_idempotency_key: Option<String>,
    // Redacted activity log
    logs: Vec<String>,
}

impl UiState {
    fn new(args: &Pay402Args, policy: SpendingPolicy, rails: Vec<RailPreference>) -> Self {
        Self {
            url: args.url.clone(),
            method: HttpMethod::Get,
            body: String::new(),
            bearer: Redacted::new(
                args.bearer_token
                    .clone()
                    .or_else(|| std::env::var("PAY402_BEARER_TOKEN").ok())
                    .unwrap_or_default(),
            ),
            editing: None,
            edit_buf: String::new(),
            auto_pay: false,
            allow_insecure_http: args.allow_insecure_http,
            accept_payment: None,
            rails,
            policy,
            ledger: SessionLedger::default(),
            busy: false,
            status_line: "Ready. Press Enter/s to send request.".into(),
            snapshot: None,
            challenges: Vec::new(),
            selected_challenge: 0,
            shared_invoice: SharedInvoiceSummary::default(),
            awaiting_confirm: false,
            response_status: None,
            response_body: String::new(),
            receipt: ParsedReceipt::None,
            last_credential_header: None,
            last_idempotency_key: None,
            logs: vec!["Session started (secrets redacted).".into()],
        }
    }

    fn push_log(&mut self, msg: impl Into<String>) {
        self.logs.push(msg.into());
        if self.logs.len() > 50 {
            self.logs.remove(0);
        }
    }

    fn selected(&self) -> Option<&InspectedChallenge> {
        self.challenges.get(self.selected_challenge)
    }

    fn bearer_opt(&self) -> Option<Redacted<String>> {
        if self.bearer.expose().trim().is_empty() {
            None
        } else {
            Some(self.bearer.clone())
        }
    }
}

pub async fn run_async(args: Pay402Args) -> anyhow::Result<()> {
    let mut config = Pay402Config {
        allow_insecure_http_for_tests: args.allow_insecure_http,
        ..Pay402Config::default()
    };
    config.max_per_request.insert(Unit::Sat, args.max_sat);
    config.max_global.insert(Unit::Sat, args.session_max_sat);
    config
        .max_per_request
        .insert(Unit::UsdMicros, args.max_usd_micros);

    let env_opt = |k: &str| {
        std::env::var(k)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    let lightning_cmd = args
        .lightning_cmd
        .clone()
        .or_else(|| env_opt("LLM_PAY_COMMAND"));
    let phoenixd_url = args
        .phoenixd_url
        .clone()
        .or_else(|| env_opt("PHOENIXD_URL"));
    let phoenixd_password = args
        .phoenixd_password
        .clone()
        .or_else(|| env_opt("PHOENIXD_PASSWORD"));

    let lightning: Option<Arc<dyn LightningWallet>> = if let Some(cmd) = lightning_cmd {
        Some(Arc::new(CommandLightningWallet::new(cmd)))
    } else if let (Some(url), Some(pw)) = (phoenixd_url, phoenixd_password) {
        Some(Arc::new(PhoenixdLightningWallet::new(
            url,
            Redacted::new(pw),
        )))
    } else if args.mock_wallets {
        Some(Arc::new(MockLightningWallet::new(true)))
    } else {
        None
    };

    let cashu: Option<Arc<dyn CashuWallet>> =
        Some(Arc::new(ConfigurableCashuWallet::new(args.mock_wallets)));

    let session = Pay402Session::new(config.clone(), lightning, cashu, None);
    let initial_accept = session.accept_payment_header();
    let initial_policy = session.policy();
    let initial_rails = session.config().rail_preference.clone();

    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<WorkerCmd>();
    let (evt_tx, mut evt_rx) = mpsc::unbounded_channel::<WorkerEvent>();

    tokio::spawn(async move {
        let mut session = session;
        while let Some(cmd) = cmd_rx.recv().await {
            match cmd {
                WorkerCmd::SendInitial {
                    method,
                    url,
                    body,
                    bearer,
                } => {
                    let res = session
                        .send_initial(method, &url, body, bearer.as_ref())
                        .await;
                    let _ = evt_tx.send(WorkerEvent::Initial(res));
                }
                WorkerCmd::PayAndRetry {
                    challenge,
                    snapshot,
                    bearer,
                } => {
                    let res = session
                        .execute_and_retry(&challenge, &snapshot, bearer.as_ref())
                        .await;
                    let _ = evt_tx.send(WorkerEvent::Retry(res));
                }
                WorkerCmd::ToggleInsecureHttp(allow) => {
                    session.set_allow_insecure_http(allow);
                }
                WorkerCmd::MoveRailUp(idx) => {
                    session.move_rail_up(idx);
                }
            }
            let _ = evt_tx.send(WorkerEvent::StateSync {
                accept_payment: session.accept_payment_header(),
                allow_insecure_http: session.config().allow_insecure_http_for_tests,
                rails: session.config().rail_preference.clone(),
                policy: session.policy(),
                ledger: session.ledger.clone(),
            });
        }
    });

    let mut guard = TerminalGuard::enter()?;
    let mut state = UiState::new(&args, initial_policy, initial_rails);
    state.accept_payment = initial_accept;

    loop {
        while let Ok(evt) = evt_rx.try_recv() {
            handle_worker_event(&mut state, evt, &cmd_tx);
        }

        guard.terminal.draw(|f| render_ui(f, &state))?;

        if ct_event::poll(Duration::from_millis(50))? {
            if let CtEvent::Key(key) = ct_event::read()? {
                if key.kind == KeyEventKind::Press && handle_key(&mut state, key, &cmd_tx) {
                    break;
                }
            }
        }
    }

    Ok(())
}

fn handle_worker_event(
    state: &mut UiState,
    evt: WorkerEvent,
    cmd_tx: &mpsc::UnboundedSender<WorkerCmd>,
) {
    match evt {
        WorkerEvent::StateSync {
            accept_payment,
            allow_insecure_http,
            rails,
            policy,
            ledger,
        } => {
            state.accept_payment = accept_payment;
            state.allow_insecure_http = allow_insecure_http;
            state.rails = rails;
            state.policy = policy;
            state.ledger = ledger;
        }
        WorkerEvent::Initial(Err(e)) => {
            state.busy = false;
            state.status_line = format!("Request error: {e}");
            state.push_log(format!("ERROR: {e}"));
        }
        WorkerEvent::Initial(Ok(outcome)) => {
            state.busy = false;
            match outcome {
                InitialOutcome::Success {
                    status,
                    body,
                    receipt,
                } => {
                    state.challenges.clear();
                    state.awaiting_confirm = false;
                    state.response_status = Some(status);
                    state.response_body = body;
                    state.receipt = receipt;
                    state.status_line = format!("HTTP {status} (no payment required)");
                    state.push_log(format!("HTTP {status} OK"));
                }
                InitialOutcome::AuthFailed {
                    status,
                    body,
                    www_authenticate,
                } => {
                    state.challenges.clear();
                    state.awaiting_confirm = false;
                    state.response_status = Some(status);
                    state.response_body = body;
                    state.receipt = ParsedReceipt::None;
                    state.status_line = format!(
                        "Authz failed ({status}) — no payment attempted{}",
                        www_authenticate
                            .as_deref()
                            .map(|w| format!(" [{w}]"))
                            .unwrap_or_default()
                    );
                    state.push_log(format!(
                        "HTTP {status} Authz failure (no payment attempted)"
                    ));
                }
                InitialOutcome::PaymentRequired {
                    status,
                    snapshot,
                    challenges,
                    shared_invoice,
                    raw_body,
                } => {
                    state.response_status = Some(status);
                    state.response_body = raw_body;
                    state.receipt = ParsedReceipt::None;
                    state.snapshot = Some(snapshot.clone());
                    state.shared_invoice = shared_invoice;
                    state.challenges = challenges;
                    state.selected_challenge = 0;

                    let count = state.challenges.len();
                    state.push_log(format!("HTTP 402: parsed {count} challenge(s)"));

                    // Auto-select first allowed challenge with a wallet if available.
                    if let Some(idx) = state.challenges.iter().position(|c| {
                        c.has_wallet && matches!(c.verdict, PolicyVerdict::Allowed { .. })
                    }) {
                        state.selected_challenge = idx;
                    }

                    if state.auto_pay {
                        if let Some(sel) = state.selected().cloned() {
                            if sel.has_wallet
                                && matches!(sel.verdict, PolicyVerdict::Allowed { .. })
                            {
                                state.busy = true;
                                state.awaiting_confirm = false;
                                state.status_line = format!(
                                    "Auto-paying {} ({})...",
                                    sel.challenge.protocol, sel.challenge.rail
                                );
                                let _ = cmd_tx.send(WorkerCmd::PayAndRetry {
                                    challenge: Box::new(sel),
                                    snapshot,
                                    bearer: state.bearer_opt(),
                                });
                                return;
                            }
                        }
                    }

                    state.awaiting_confirm = !state.challenges.is_empty();
                    state.status_line = format!(
                        "HTTP 402: {count} challenge(s). Press y/p to pay selected, n/Esc to cancel."
                    );
                }
                InitialOutcome::OtherError {
                    status,
                    body,
                    receipt,
                } => {
                    state.challenges.clear();
                    state.awaiting_confirm = false;
                    state.response_status = Some(status);
                    state.response_body = body;
                    state.receipt = receipt;
                    state.status_line = format!("HTTP {status}");
                    state.push_log(format!("HTTP {status}"));
                }
            }
        }
        WorkerEvent::Retry(Err(e)) => {
            state.busy = false;
            state.awaiting_confirm = false;
            state.status_line = format!("Payment/retry failed: {e}");
            state.push_log(format!("PAY ERROR: {e}"));
        }
        WorkerEvent::Retry(Ok(out)) => {
            state.busy = false;
            state.awaiting_confirm = false;
            state.response_status = Some(out.status);
            state.response_body = out.body;
            state.receipt = out.receipt;
            state.last_credential_header = Some(out.credential_header.clone());
            state.last_idempotency_key = Some(out.idempotency_key.clone());
            state.status_line = format!(
                "Paid {} {} ({}:{}) -> HTTP {}",
                out.amount, out.unit, out.protocol, out.rail, out.status
            );
            state.push_log(format!(
                "Paid {} {} via {}:{} -> HTTP {} (Idempotency-Key: {})",
                out.amount, out.unit, out.protocol, out.rail, out.status, out.idempotency_key
            ));
        }
    }
}

fn handle_key(
    state: &mut UiState,
    key: KeyEvent,
    cmd_tx: &mpsc::UnboundedSender<WorkerCmd>,
) -> bool {
    if let Some(field) = state.editing {
        match key.code {
            KeyCode::Esc => {
                state.editing = None;
                state.edit_buf.clear();
            }
            KeyCode::Enter => {
                let val = std::mem::take(&mut state.edit_buf);
                match field {
                    EditField::Url => state.url = val.trim().to_string(),
                    EditField::Body => state.body = val,
                    EditField::Bearer => state.bearer = Redacted::new(val.trim().to_string()),
                }
                state.editing = None;
            }
            KeyCode::Backspace => {
                state.edit_buf.pop();
            }
            KeyCode::Char(c) => {
                state.edit_buf.push(c);
            }
            _ => {}
        }
        return false;
    }

    match key.code {
        KeyCode::Char('q') => return true,
        KeyCode::Char('e') => {
            state.editing = Some(EditField::Url);
            state.edit_buf = state.url.clone();
        }
        KeyCode::Char('b') => {
            state.editing = Some(EditField::Body);
            state.edit_buf = state.body.clone();
        }
        KeyCode::Char('t') => {
            state.editing = Some(EditField::Bearer);
            state.edit_buf.clear();
        }
        KeyCode::Char('m') => {
            state.method = state.method.toggle();
        }
        KeyCode::Char('a') => {
            state.auto_pay = !state.auto_pay;
            state.push_log(format!(
                "Auto-pay {}",
                if state.auto_pay {
                    "ENABLED"
                } else {
                    "DISABLED"
                }
            ));
        }
        KeyCode::Char('h') => {
            let next = !state.allow_insecure_http;
            let _ = cmd_tx.send(WorkerCmd::ToggleInsecureHttp(next));
            state.push_log(format!("allow_insecure_http_for_tests = {next}"));
        }
        KeyCode::Up | KeyCode::Char('k') => {
            if state.selected_challenge > 0 {
                state.selected_challenge -= 1;
            }
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if state.selected_challenge + 1 < state.challenges.len() {
                state.selected_challenge += 1;
            }
        }
        KeyCode::Char('[') => {
            if state.selected_challenge > 0 {
                let _ = cmd_tx.send(WorkerCmd::MoveRailUp(state.selected_challenge));
            }
        }
        KeyCode::Char('s') | KeyCode::Enter if !state.awaiting_confirm && !state.busy => {
            state.busy = true;
            state.status_line = format!("Sending {} {}...", state.method.as_str(), state.url);
            let _ = cmd_tx.send(WorkerCmd::SendInitial {
                method: state.method.to_reqwest(),
                url: state.url.clone(),
                body: state.body.as_bytes().to_vec(),
                bearer: state.bearer_opt(),
            });
        }
        KeyCode::Char('y') | KeyCode::Char('p') if state.awaiting_confirm && !state.busy => {
            if let (Some(ch), Some(snap)) = (state.selected().cloned(), state.snapshot.clone()) {
                state.busy = true;
                state.status_line = format!(
                    "Executing payment via {}:{}...",
                    ch.challenge.protocol, ch.challenge.rail
                );
                let _ = cmd_tx.send(WorkerCmd::PayAndRetry {
                    challenge: Box::new(ch),
                    snapshot: snap,
                    bearer: state.bearer_opt(),
                });
            }
        }
        KeyCode::Char('n') | KeyCode::Esc if state.awaiting_confirm => {
            state.awaiting_confirm = false;
            state.status_line = "Payment cancelled by user.".into();
            state.push_log("Payment cancelled by user.");
        }
        _ => {}
    }

    false
}

fn render_ui(f: &mut Frame, state: &UiState) {
    let root = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(5), // 1. Request & Auth Bar
            Constraint::Min(10),   // 2+3+4. Inspector | Policy+Confirm & Receipt
            Constraint::Length(7), // 5. Spend Ledger & Budget
            Constraint::Length(1), // Footer keybindings
        ])
        .split(f.area());

    render_request_bar(f, root[0], state);

    let mid = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(46), Constraint::Percentage(54)])
        .split(root[1]);

    render_challenge_inspector(f, mid[0], state);

    let right = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(8), Constraint::Min(6)])
        .split(mid[1]);

    render_policy_confirm(f, right[0], state);
    render_receipt_pane(f, right[1], state);
    render_ledger(f, root[2], state);

    let footer = Paragraph::new(Line::from(vec![Span::styled(
        " e:URL  m:Method  b:Body  t:Bearer  s/Enter:Send  y/p:Pay  n:Cancel  a:AutoPay  h:HTTP  j/k:Select  q:Quit",
        Style::default().fg(MUTED),
    )]));
    f.render_widget(footer, root[3]);

    if let Some(field) = state.editing {
        render_edit_modal(f, field, &state.edit_buf);
    }
}

fn render_request_bar(f: &mut Frame, area: Rect, state: &UiState) {
    let bearer_disp = if state.bearer.expose().trim().is_empty() {
        "none".to_string()
    } else {
        "[REDACTED]".to_string()
    };
    let ap_disp = state
        .accept_payment
        .as_deref()
        .unwrap_or("(no wallets registered)");
    let body_disp = if state.body.trim().is_empty() {
        "(empty)".to_string()
    } else {
        format!("{} bytes", state.body.len())
    };
    let lines = vec![
        Line::from(vec![
            Span::styled(
                format!(" {} ", state.method.as_str()),
                Style::default()
                    .fg(Color::Black)
                    .bg(BG_ACCENT)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(" "),
            Span::raw(&state.url),
            Span::raw("  "),
            Span::styled(
                if state.allow_insecure_http {
                    "[HTTP OK]"
                } else {
                    "[HTTPS ONLY]"
                },
                Style::default().fg(if state.allow_insecure_http { WARN } else { OK }),
            ),
        ]),
        Line::from(vec![
            Span::styled(" Auth: ", Style::default().fg(MUTED)),
            Span::raw(format!("Bearer={bearer_disp}  ")),
            Span::styled("Body: ", Style::default().fg(MUTED)),
            Span::raw(format!("{body_disp}  ")),
            Span::styled("Accept-Payment: ", Style::default().fg(MUTED)),
            Span::raw(ap_disp),
        ]),
        Line::from(vec![
            Span::styled(" Status: ", Style::default().fg(MUTED)),
            Span::styled(&state.status_line, Style::default().fg(WARN)),
        ]),
    ];
    let block = Block::default()
        .title(" 1. Request & Auth Bar ")
        .borders(Borders::ALL);
    f.render_widget(Paragraph::new(lines).block(block), area);
}

fn render_challenge_inspector(f: &mut Frame, area: Rect, state: &UiState) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));

    let mut items: Vec<ListItem> = Vec::new();
    if state.shared_invoice.is_shared {
        let protos = state.shared_invoice.protocols_sharing.join(", ");
        let hash_short = state
            .shared_invoice
            .payment_hash_hex
            .as_deref()
            .map(|h| &h[..h.len().min(12)])
            .unwrap_or("?");
        items.push(ListItem::new(Line::from(Span::styled(
            format!("SHARED BOLT11 ({hash_short}...) across: {protos}"),
            Style::default().fg(BG_ACCENT).add_modifier(Modifier::BOLD),
        ))));
    }

    for (i, c) in state.challenges.iter().enumerate() {
        let net = c
            .challenge
            .network
            .as_ref()
            .map_or_else(|| "-".into(), ToString::to_string);
        let exp = c
            .challenge
            .expires_at
            .map_or_else(|| "none".into(), |e| format!("{}s", e.saturating_sub(now)));
        let policy_tag = match &c.verdict {
            PolicyVerdict::Allowed { .. } => "PASS",
            PolicyVerdict::Rejected { .. } => "FAIL",
        };
        let wallet_tag = if c.has_wallet { "wallet" } else { "no-wallet" };
        let line = format!(
            "[{}] {}:{} {} {} | net={} | ttl={} | {} | {}",
            i + 1,
            c.challenge.protocol,
            c.challenge.rail,
            c.challenge.amount.value(),
            c.challenge.unit,
            net,
            exp,
            wallet_tag,
            policy_tag
        );
        let style = match &c.verdict {
            PolicyVerdict::Allowed { .. } => Style::default().fg(OK),
            PolicyVerdict::Rejected { .. } => Style::default().fg(ERR),
        };
        items.push(ListItem::new(Line::from(Span::styled(line, style))));
    }

    if items.is_empty() {
        items.push(ListItem::new(Line::from(Span::styled(
            "No 402 challenges parsed yet.",
            Style::default().fg(MUTED),
        ))));
    }

    let mut list_state = ListState::default();
    if !state.challenges.is_empty() {
        let offset = usize::from(state.shared_invoice.is_shared);
        list_state.select(Some(state.selected_challenge + offset));
    }

    let list = List::new(items)
        .block(
            Block::default()
                .title(" 2. Multi-Protocol 402 Challenge Inspector ")
                .borders(Borders::ALL),
        )
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED));
    f.render_stateful_widget(list, area, &mut list_state);
}

fn render_policy_confirm(f: &mut Frame, area: Rect, state: &UiState) {
    let mut lines = vec![Line::from(vec![
        Span::styled("Auto-Pay: ", Style::default().fg(MUTED)),
        Span::styled(
            if state.auto_pay {
                "ON (within policy)"
            } else {
                "OFF (explicit confirm)"
            },
            Style::default().fg(if state.auto_pay { WARN } else { OK }),
        ),
    ])];

    if let Some(sel) = state.selected() {
        match &sel.verdict {
            PolicyVerdict::Allowed { domain } => {
                lines.push(Line::from(Span::styled(
                    format!("Policy: PASS (domain={domain})"),
                    Style::default().fg(OK),
                )));
            }
            PolicyVerdict::Rejected { reason } => {
                lines.push(Line::from(Span::styled(
                    format!("Policy: REJECTED ({reason})"),
                    Style::default().fg(ERR),
                )));
            }
        }
        if state.awaiting_confirm {
            lines.push(Line::from(Span::styled(
                format!(
                    "Confirm paying {} {} via {}:{}? [y/p = Pay, n/Esc = Cancel]",
                    sel.challenge.amount.value(),
                    sel.challenge.unit,
                    sel.challenge.protocol,
                    sel.challenge.rail
                ),
                Style::default().fg(WARN).add_modifier(Modifier::BOLD),
            )));
        }
    } else {
        lines.push(Line::from(Span::styled(
            "No challenge selected.",
            Style::default().fg(MUTED),
        )));
    }

    let block = Block::default()
        .title(" 3. Policy Check & Confirmation ")
        .borders(Borders::ALL);
    f.render_widget(
        Paragraph::new(lines).wrap(Wrap { trim: true }).block(block),
        area,
    );
}

fn render_receipt_pane(f: &mut Frame, area: Rect, state: &UiState) {
    let mut lines = Vec::new();
    if let Some(status) = state.response_status {
        lines.push(Line::from(format!(
            "HTTP {status} | CredHeader: {} | Idempotency-Key: {}",
            state.last_credential_header.as_deref().unwrap_or("-"),
            state.last_idempotency_key.as_deref().unwrap_or("-")
        )));
    }
    match &state.receipt {
        ParsedReceipt::X402(r) => lines.push(Line::from(Span::styled(
            format!(
                "PAYMENT-RESPONSE: success={} tx={} net={}",
                r.success, r.transaction, r.network
            ),
            Style::default().fg(if r.success { OK } else { ERR }),
        ))),
        ParsedReceipt::MppReceipt(v) => lines.push(Line::from(Span::styled(
            format!("Payment-Receipt: {v}"),
            Style::default().fg(OK),
        ))),
        ParsedReceipt::MppReceiptRaw(s) => lines.push(Line::from(Span::styled(
            format!("Payment-Receipt: {s}"),
            Style::default().fg(OK),
        ))),
        ParsedReceipt::Problem(p) => lines.push(Line::from(Span::styled(
            format!(
                "RFC 9457 Problem ({}): {} — {}",
                p.status,
                p.title,
                p.detail.as_deref().unwrap_or("")
            ),
            Style::default().fg(ERR),
        ))),
        ParsedReceipt::CashuError { status, detail } => lines.push(Line::from(Span::styled(
            format!("Cashu Error ({status}): {detail}"),
            Style::default().fg(ERR),
        ))),
        ParsedReceipt::None => {}
    }
    if !state.response_body.is_empty() {
        lines.push(Line::from(state.response_body.clone()));
    }
    let block = Block::default()
        .title(" 4. Payment Execution & Receipt ")
        .borders(Borders::ALL);
    f.render_widget(
        Paragraph::new(lines).wrap(Wrap { trim: true }).block(block),
        area,
    );
}

fn render_ledger(f: &mut Frame, area: Rect, state: &UiState) {
    let sat_spent = state.ledger.spent_for_unit(&Unit::Sat);
    let sat_rem = state
        .ledger
        .remaining_for_unit(&state.policy, &Unit::Sat)
        .map_or_else(|| "unbounded".into(), |r| r.to_string());
    let usd_spent = state.ledger.spent_for_unit(&Unit::UsdMicros);
    let by_proto: Vec<String> = state
        .ledger
        .by_protocol_unit
        .iter()
        .map(|((p, u), amt)| format!("{p}:{amt}{u}"))
        .collect();
    let mut lines = vec![Line::from(format!(
        "Budget: spent={sat_spent} sat (remaining={sat_rem} sat) | spent={usd_spent} usd_micros | ByProto: [{}]",
        by_proto.join(", ")
    ))];
    for log in state.logs.iter().rev().take(3).rev() {
        lines.push(Line::from(Span::styled(
            format!("  {log}"),
            Style::default().fg(MUTED),
        )));
    }
    let block = Block::default()
        .title(" 5. Spend Ledger & Policy Budget ")
        .borders(Borders::ALL);
    f.render_widget(Paragraph::new(lines).block(block), area);
}

fn render_edit_modal(f: &mut Frame, field: EditField, buf: &str) {
    let area = f.area();
    let popup = Rect {
        x: area.width / 8,
        y: area.height / 3,
        width: (area.width * 3) / 4,
        height: 5,
    };
    let title = match field {
        EditField::Url => " Edit URL (Enter=Save, Esc=Cancel) ",
        EditField::Body => " Edit JSON Body (Enter=Save, Esc=Cancel) ",
        EditField::Bearer => " Edit Bearer Token [masked] (Enter=Save, Esc=Cancel) ",
    };
    let display = if field == EditField::Bearer {
        "*".repeat(buf.len())
    } else {
        buf.to_string()
    };
    f.render_widget(Clear, popup);
    f.render_widget(
        Paragraph::new(display).block(Block::default().title(title).borders(Borders::ALL)),
        popup,
    );
}
