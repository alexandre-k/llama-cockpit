use crate::config::AppConfig;
use crate::hf;
use crate::tui::ui::{ACCENT, FG, MUTED, OK, WARN};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Row, Table};

#[derive(Default)]
pub struct SettingsState {
    pub reveal_key: bool,
    pub last_message: Option<String>,
    pub hf_connecting: bool,
    pub hf_code: Option<(String, String)>,
}

pub fn render(f: &mut Frame, area: Rect, cfg: &AppConfig, state: &SettingsState) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(7),
            Constraint::Length(5),
            Constraint::Min(6),
        ])
        .split(area);

    // API Key section
    let key_off = cfg.key_off();
    let api_key = cfg.api_key();
    let (status_s, status_col) = if key_off {
        ("off (open to network)", WARN)
    } else if api_key.is_some() {
        ("on", OK)
    } else {
        ("missing (not created yet)", WARN)
    };
    let val_s = match &api_key {
        Some(k) if state.reveal_key => k.clone(),
        Some(k) => {
            let prefix: String = k.chars().take(6).collect();
            format!("{prefix}•••••••• (hidden — press 'v' to reveal)")
        }
        None => "(none)".into(),
    };

    let mut klines = vec![
        Line::from(vec![
            Span::styled(" Status: ", Style::default().fg(MUTED)),
            Span::styled(
                status_s,
                Style::default().fg(status_col).add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(vec![
            Span::styled(" Key:    ", Style::default().fg(MUTED)),
            Span::raw(val_s),
        ]),
        Line::from(vec![
            Span::styled(" Actions:", Style::default().fg(MUTED)),
            Span::raw("  "),
            Span::styled(
                "v",
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
            ),
            Span::raw(" reveal  "),
            Span::styled("o", Style::default().fg(OK).add_modifier(Modifier::BOLD)),
            Span::raw(" on  "),
            Span::styled("f", Style::default().fg(WARN).add_modifier(Modifier::BOLD)),
            Span::raw(" off (confirm)  "),
            Span::styled("n", Style::default().fg(WARN).add_modifier(Modifier::BOLD)),
            Span::raw(" new/rotate (confirm)  "),
            Span::styled(
                "r",
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
            ),
            Span::raw(" regen config"),
        ]),
    ];
    if let Some(ref msg) = state.last_message {
        klines.push(Line::from(Span::styled(
            format!(" {msg}"),
            Style::default().fg(ACCENT),
        )));
    }
    f.render_widget(
        Paragraph::new(klines).block(
            Block::default()
                .title(" API Key ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(MUTED)),
        ),
        chunks[0],
    );

    // Hugging Face OAuth section
    let hf_st = hf::connection_status(cfg);
    let hf_col = if hf_st.starts_with("Connected") {
        OK
    } else {
        MUTED
    };
    let mut hf_lines = vec![
        Line::from(vec![
            Span::styled(" Status: ", Style::default().fg(MUTED)),
            Span::styled(
                hf_st,
                Style::default().fg(hf_col).add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(vec![
            Span::styled(" Actions:", Style::default().fg(MUTED)),
            Span::raw("  "),
            Span::styled(
                "H",
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
            ),
            Span::raw(" connect (zero-setup OAuth)  "),
            Span::styled("D", Style::default().fg(WARN).add_modifier(Modifier::BOLD)),
            Span::raw(" disconnect"),
        ]),
    ];
    if let Some((code, uri)) = &state.hf_code {
        hf_lines.push(Line::from(Span::styled(
            format!(" Open {uri}  ·  Code: {code}"),
            Style::default().fg(WARN).add_modifier(Modifier::BOLD),
        )));
    } else if state.hf_connecting {
        hf_lines.push(Line::from(Span::styled(
            " Connecting to Hugging Face...",
            Style::default().fg(WARN),
        )));
    }
    f.render_widget(
        Paragraph::new(hf_lines).block(
            Block::default()
                .title(" Hugging Face (gated/private models) ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(MUTED)),
        ),
        chunks[1],
    );

    // Environment & Paths
    let llm_no_key = std::env::var("LLM_NO_KEY").unwrap_or_default();
    let llm_hf_cid = std::env::var("LLM_HF_CLIENT_ID").unwrap_or_default();
    let llm_agent_sign = std::env::var("LLM_AGENT_SIGN").unwrap_or_default();
    let active_cfg = cfg.active_config_path();
    let active_label = if cfg.llm_home.join("config.custom.yaml").exists() {
        format!("{} (custom override)", active_cfg.display())
    } else {
        active_cfg.display().to_string()
    };
    let llm_home_s = cfg.llm_home.display().to_string();
    let models_dir_s = cfg.models_dir.display().to_string();
    let port_s = cfg.port.to_string();
    let def_model_s = cfg.default_model();
    let browser_s = format!(
        "{} (press 'b' to edit · {})",
        cfg.browser_cmd(),
        cfg.settings_path().display()
    );
    let rows = vec![
        Row::new(["Browser", browser_s.as_str()]).style(Style::default().fg(ACCENT)),
        Row::new(["LLM_HOME", llm_home_s.as_str()]).style(Style::default().fg(FG)),
        Row::new(["LLM_MODELS", models_dir_s.as_str()]),
        Row::new(["LLM_HOST", cfg.listen_host.as_str()]),
        Row::new(["LLM_PORT", port_s.as_str()]),
        Row::new([
            "LLM_NO_KEY",
            if llm_no_key.is_empty() {
                "(unset)"
            } else {
                &llm_no_key
            },
        ]),
        Row::new([
            "LLM_HF_CLIENT_ID",
            if llm_hf_cid.is_empty() {
                "(unset)"
            } else {
                &llm_hf_cid
            },
        ]),
        Row::new([
            "LLM_AGENT_SIGN",
            if llm_agent_sign.is_empty() {
                "false (opt-in)"
            } else {
                &llm_agent_sign
            },
        ]),
        Row::new(["LLM_TTL", cfg.ttl.as_str()]),
        Row::new(["LLM_CAPTURE_MB", cfg.capture_mb.as_str()]),
        Row::new(["LLM_LOGLEVEL", cfg.log_level.as_str()]),
        Row::new([
            "LLM_UNLOAD_NVIDIA_DRM",
            if cfg.unload_nvidia_drm {
                "1 (enabled)"
            } else {
                "0 (opt-in off)"
            },
        ]),
        Row::new(["Active config", active_label.as_str()]),
        Row::new(["Default model", def_model_s.as_str()]),
    ];
    let header = Row::new(["SETTING", "EFFECTIVE VALUE"])
        .style(Style::default().fg(MUTED).add_modifier(Modifier::BOLD));
    f.render_widget(
        Table::new(rows, [Constraint::Length(24), Constraint::Min(20)])
            .header(header)
            .block(
                Block::default()
                    .title(" Environment & Paths (read-only) ")
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(MUTED)),
            ),
        chunks[2],
    );
}
