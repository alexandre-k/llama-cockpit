use crate::agent::{self, AgentEvent, Call, Client, Order, Proof, Reply};
use crate::analyze::{self, AnalyzeEvent};
use crate::api::{format_summary_plain, ApiClient, StreamEvent};
use crate::config::{self, AppConfig, CATALOG};
use crate::doctor;
use crate::eval::{self, BenchEvent, EvalConfig, EvalEvent, DEFAULT_PAIRS};
use crate::github::GitHub;
use crate::hf;
use crate::hf_advisor::{self, HardwareContext, HfAdvisorEvent};
use crate::identity::{self, Signer, Signing};
use crate::install::{self, DiagRelease, ProgressMsg};
use crate::mercari;
use crate::ocr::{self, OcrEvent};
use crate::orphans;
use crate::show;
use crate::tui::event::AppEvent;
use crate::tui::tabs::agent::{AgentField, AgentState, AgentView};
use crate::tui::tabs::analyze_ocr::{AnalyzeOcrState, AnalyzeOcrSubView, LANG_PRESETS, OCR_MODES};
use crate::tui::tabs::bench_eval::{BenchEvalState, BenchEvalSubView, StepPauseState, EVAL_SUITES};
use crate::tui::tabs::chat::{
    append_chat_history_markdown, chat_autocomplete_candidates, export_chat_markdown,
    list_saved_chat_sessions, load_latest_chat_session, save_chat_session, ChatMessage, ChatRole,
    ChatState, MercariCardPreview, SavedChatSession,
};
use crate::tui::tabs::dashboard::DashboardState;
use crate::tui::tabs::logs::{LogsState, LogsSubView};
use crate::tui::tabs::models::{ModelsState, ModelsSubView};
use crate::tui::tabs::settings::SettingsState;
use crate::tui::text::TextInput;
use crate::video_maker::{resolve_ws_url, AvatarMode, SentenceChunker, VideoMakerClient};
use crate::watch;
use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use mcp_open_access::x402_lightning::Network;
use serde_json::json;
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Dashboard,
    Models,
    Chat,
    Logs,
    AnalyzeOcr,
    BenchEval,
    Settings,
    Agent,
}

impl Tab {
    pub const ALL: &'static [Tab] = &[
        Tab::Dashboard,
        Tab::Models,
        Tab::Chat,
        Tab::Logs,
        Tab::AnalyzeOcr,
        Tab::BenchEval,
        Tab::Settings,
        Tab::Agent,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Tab::Dashboard => "Dashboard",
            Tab::Models => "Models",
            Tab::Chat => "Chat",
            Tab::Logs => "Logs",
            Tab::AnalyzeOcr => "Analyze/OCR",
            Tab::BenchEval => "Bench/Eval",
            Tab::Settings => "Settings",
            Tab::Agent => "Agent",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Tab::Dashboard => "Dash",
            Tab::Models => "Mod",
            Tab::Chat => "Chat",
            Tab::Logs => "Logs",
            Tab::AnalyzeOcr => "An/O",
            Tab::BenchEval => "Eval",
            Tab::Settings => "Set",
            Tab::Agent => "Agt",
        }
    }

    pub fn next(self) -> Self {
        let i = Tab::ALL.iter().position(|&t| t == self).unwrap_or(0);
        Tab::ALL[(i + 1) % Tab::ALL.len()]
    }

    pub fn prev(self) -> Self {
        let i = Tab::ALL.iter().position(|&t| t == self).unwrap_or(0);
        Tab::ALL[(i + Tab::ALL.len() - 1) % Tab::ALL.len()]
    }

    pub fn from_str_name(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "dashboard" | "dash" | "monitor" | "status" | "1" => Some(Tab::Dashboard),
            "models" | "model" | "add" | "cleanup" | "2" => Some(Tab::Models),
            "chat" | "3" => Some(Tab::Chat),
            "logs" | "log" | "watch" | "errors" | "show" | "4" => Some(Tab::Logs),
            "analyze" | "ocr" | "analyze-ocr" | "analyze_ocr" | "5" => Some(Tab::AnalyzeOcr),
            "bench" | "eval" | "bench-eval" | "bench_eval" | "6" => Some(Tab::BenchEval),
            "settings" | "setting" | "key" | "config" | "7" => Some(Tab::Settings),
            "agent" | "pay" | "x402" | "news" | "8" => Some(Tab::Agent),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputMode {
    Normal,
    Editing,
    Modal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingGpuAction {
    StartServer { update: bool },
    Install { update: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmAction {
    QuitApp,
    SuspendForGpuOn(PendingGpuAction),
    KeyOff,
    KeyNew,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelPickerTarget {
    ChatModel,
    AnalyzeModel,
    OcrModel,
    BenchModel,
    EvalJudge,
    HfAdvisorModel,
}

#[derive(Debug, Clone)]
pub enum Modal {
    Help,
    Confirm {
        title: String,
        message: String,
        action: ConfirmAction,
        alt_label: Option<String>,
        alt_action: Option<PendingGpuAction>,
    },
    CtxEdit {
        model_id: String,
        input: TextInput,
        error: Option<String>,
    },
    DiagView {
        loading: bool,
        releases: Vec<DiagRelease>,
        error: Option<String>,
        scroll: u16,
    },
    ModelPicker {
        target: ModelPickerTarget,
        options: Vec<String>,
        selected: usize,
    },
    RenameCommands {
        commands: Vec<String>,
        scroll: u16,
    },
    /// Money: only `y` says yes.
    Pay(Box<Order>),
    /// The public key goes on the internet: what and where. Only `y` says yes.
    Publish(String),
    /// Zoomed Mercari product card with large picture, description, and clickable link.
    MercariZoom {
        cards: Vec<crate::mercari::MercariProductCard>,
        selected: usize,
    },
    /// Recover a previous chat conversation from `~/llm/chats`.
    ChatHistory {
        sessions: Vec<SavedChatSession>,
        selected: usize,
    },
    /// Configure browser command in `~/llm/settings.json`.
    BrowserEdit {
        input: TextInput,
        error: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Ok,
    Warn,
    Error,
}

#[derive(Debug, Clone)]
pub struct Toast {
    pub message: String,
    pub kind: ToastKind,
    pub expires_at: Instant,
}

#[derive(Debug, Clone)]
pub struct DownloadProgress {
    pub file: String,
    pub done_bytes: u64,
    pub total_bytes: Option<u64>,
    pub pct: Option<u8>,
    pub retry: Option<(u32, String)>,
}

const SPINNER_FRAMES: &[char] = &['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

pub struct App {
    pub cfg: AppConfig,
    pub api: ApiClient,
    pub event_tx: mpsc::UnboundedSender<AppEvent>,

    pub tab: Tab,
    pub mode: InputMode,
    pub modal: Option<Modal>,
    pub toast: Option<Toast>,
    pub should_quit: bool,
    pub tick_count: u64,

    pub dashboard: DashboardState,
    pub models: ModelsState,
    pub chat: ChatState,
    pub logs: LogsState,
    pub analyze_ocr: AnalyzeOcrState,
    pub bench_eval: BenchEvalState,
    pub settings: SettingsState,
    pub agent: AgentState,
    pub video_maker: VideoMakerClient,

    // Suspend request for interactive sudo (gpu_on) outside raw mode
    pub suspend_request: Option<PendingGpuAction>,

    // Async handles / child processes
    pub server_child: Option<tokio::process::Child>,
    install_handle: Option<JoinHandle<()>>,
    model_job_handle: Option<JoinHandle<()>>,
    chat_handle: Option<JoinHandle<()>>,
    analyze_handle: Option<JoinHandle<()>>,
    ocr_handle: Option<JoinHandle<()>>,
    bench_handle: Option<JoinHandle<()>>,
    eval_handle: Option<JoinHandle<()>>,
    eval_cancel_tx: Option<oneshot::Sender<()>>,
    eval_step_tx: Option<mpsc::UnboundedSender<()>>,
    agent_handle: Option<JoinHandle<()>>,
    hf_ai_handle: Option<JoinHandle<()>>,
}

impl App {
    pub fn new(
        cfg: AppConfig,
        api: ApiClient,
        event_tx: mpsc::UnboundedSender<AppEvent>,
        initial_tab: Tab,
    ) -> Self {
        let def_model = cfg.default_model();
        let mut chat = ChatState::new(def_model.clone());
        if let Some(latest) = load_latest_chat_session(&cfg.llm_home) {
            chat.restore_session(latest);
        }
        let ws_url = resolve_ws_url(&cfg);
        let (vm_err_tx, mut vm_err_rx) = mpsc::unbounded_channel::<String>();
        let video_maker = VideoMakerClient::spawn(ws_url, Some(vm_err_tx));
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let tx_vm = event_tx.clone();
            handle.spawn(async move {
                while let Some(err) = vm_err_rx.recv().await {
                    let _ = tx_vm.send(AppEvent::VideoMakerError(err));
                }
            });
        }
        Self {
            cfg,
            api,
            event_tx,
            tab: initial_tab,
            mode: InputMode::Normal,
            modal: None,
            toast: None,
            should_quit: false,
            tick_count: 0,
            dashboard: DashboardState::default(),
            models: ModelsState::default(),
            chat,
            logs: LogsState::default(),
            analyze_ocr: AnalyzeOcrState::default(),
            bench_eval: BenchEvalState::new(def_model),
            settings: SettingsState::default(),
            agent: AgentState::default(),
            video_maker,
            suspend_request: None,
            server_child: None,
            install_handle: None,
            model_job_handle: None,
            chat_handle: None,
            analyze_handle: None,
            ocr_handle: None,
            bench_handle: None,
            eval_handle: None,
            eval_cancel_tx: None,
            eval_step_tx: None,
            agent_handle: None,
            hf_ai_handle: None,
        }
    }

    pub fn spinner_char(&self) -> char {
        SPINNER_FRAMES[(self.tick_count as usize) % SPINNER_FRAMES.len()]
    }

    pub fn has_owned_server(&self) -> bool {
        self.server_child.is_some()
    }

    pub fn active_work_labels(&self) -> Vec<&'static str> {
        let mut labels = Vec::new();
        if self.has_owned_server() {
            labels.push("TUI-managed llama-swap server");
        }
        if self.dashboard.install_running {
            labels.push("Dashboard install/update");
        }
        if self.models.job_running {
            labels.push("Model download");
        }
        if self.models.hf_ai_running {
            labels.push("Hugging Face AI advisor");
        }
        if self.chat.streaming {
            labels.push("Chat stream");
        }
        if self.bench_eval.eval_running {
            labels.push("Eval run");
        }
        if self.bench_eval.bench_running {
            labels.push("Bench run");
        }
        if self.analyze_ocr.a_running {
            labels.push("Analyze");
        }
        if self.analyze_ocr.o_running {
            labels.push("OCR");
        }
        if self.agent.running {
            labels.push("Agent call");
        }
        labels
    }

    pub fn has_active_work(&self) -> bool {
        !self.active_work_labels().is_empty()
    }

    pub fn toast(&mut self, msg: impl Into<String>, kind: ToastKind) {
        self.toast = Some(Toast {
            message: msg.into(),
            kind,
            expires_at: Instant::now() + Duration::from_secs(5),
        });
    }

    pub fn open_modal(&mut self, modal: Modal) {
        self.modal = Some(modal);
        self.mode = InputMode::Modal;
    }

    pub fn trigger_initial_loads(&self) {
        self.spawn_status_refresh();
        self.spawn_models_refresh(false);
        self.spawn_cleanup_scan();
        self.spawn_errors_refresh();
        self.spawn_conversations_refresh();
        self.refetch_missing_mercari_images();
    }

    pub fn refetch_missing_mercari_images(&self) {
        let missing: Vec<mercari::MercariProductCard> = self
            .chat
            .mercari_cards
            .iter()
            .filter(|p| p.card.image_bytes.is_none() && !p.card.photo_url.is_empty())
            .map(|p| p.card.clone())
            .collect();
        if missing.is_empty() {
            return;
        }
        let tx = self.event_tx.clone();
        tokio::spawn(async move {
            let imgs = mercari::refetch_mercari_card_images(&missing).await;
            if !imgs.is_empty() {
                let _ = tx.send(AppEvent::MercariImagesRefetched(imgs));
            }
        });
    }

    fn restore_chat_session(&mut self, s: crate::tui::tabs::chat::SavedChatSession) {
        save_chat_session(&self.cfg.llm_home, &self.chat);
        self.chat.restore_session(s);
        self.refetch_missing_mercari_images();
    }

    pub fn spawn_status_refresh(&self) {
        let cfg = self.cfg.clone();
        let tx = self.event_tx.clone();
        tokio::spawn(async move {
            let snap = tokio::task::spawn_blocking(move || install::gather_status(&cfg))
                .await
                .ok();
            if let Some(s) = snap {
                let _ = tx.send(AppEvent::StatusUpdated(s));
            }
        });
    }

    pub fn spawn_models_refresh(&self, rescan: bool) {
        let cfg = self.cfg.clone();
        let tx = self.event_tx.clone();
        tokio::spawn(async move {
            let res = tokio::task::spawn_blocking(move || {
                let rows = config::list_installed_models_detailed(&cfg, rescan)
                    .map_err(|e| e.to_string());
                let ram = install::avail_ram_gb();
                (rows, ram)
            })
            .await;
            if let Ok((rows, avail_ram_gb)) = res {
                let _ = tx.send(AppEvent::InstalledModelsLoaded { rows, avail_ram_gb });
            }
        });
    }

    pub fn spawn_cleanup_scan(&self) {
        let root = self.cfg.models_dir.clone();
        let tx = self.event_tx.clone();
        tokio::spawn(async move {
            if let Ok(report) = tokio::task::spawn_blocking(move || orphans::analyze_cleanup(&root)).await {
                let _ = tx.send(AppEvent::CleanupLoaded(report));
            }
        });
    }

    pub fn spawn_errors_refresh(&self) {
        let api = self.api.clone();
        let last = self.logs.errors_last;
        let tx = self.event_tx.clone();
        tokio::spawn(async move {
            let res = watch::fetch_errors(&api, last).await;
            let _ = tx.send(AppEvent::ErrorsLoaded(res));
        });
    }

    pub fn spawn_conversations_refresh(&self) {
        let api = self.api.clone();
        let tx = self.event_tx.clone();
        tokio::spawn(async move {
            let res = show::fetch_recent_conversations(&api, 100).await;
            let _ = tx.send(AppEvent::ConversationsLoaded(res));
        });
    }

    pub fn spawn_conversation_detail(&self, row: serde_json::Value) {
        let api = self.api.clone();
        let tx = self.event_tx.clone();
        tokio::spawn(async move {
            let detail = show::fetch_conversation_detail(&api, &row).await;
            let _ = tx.send(AppEvent::ConversationDetailLoaded(detail));
        });
    }

    pub fn spawn_diag(&mut self) {
        self.open_modal(Modal::DiagView {
            loading: true,
            releases: Vec::new(),
            error: None,
            scroll: 0,
        });
        let tx = self.event_tx.clone();
        tokio::spawn(async move {
            let res = install::fetch_diag().await.map_err(|e| e.to_string());
            let _ = tx.send(AppEvent::DiagLoaded(res));
        });
    }

    pub fn request_gpu_action(&mut self, action: PendingGpuAction) {
        let needs_sudo = matches!(action, PendingGpuAction::StartServer { .. })
            && !install::is_nvidia_uvm_loaded();
        if needs_sudo {
            self.open_modal(Modal::Confirm {
                title: "Load NVIDIA Driver Module".into(),
                message: "nvidia_uvm is not loaded. Suspend the TUI briefly to run 'sudo modprobe nvidia_uvm' interactively?".into(),
                action: ConfirmAction::SuspendForGpuOn(action),
                alt_label: Some("Start without sudo".into()),
                alt_action: Some(action),
            });
            return;
        }
        self.execute_gpu_action(action);
    }

    pub fn execute_gpu_action(&mut self, action: PendingGpuAction) {
        match action {
            PendingGpuAction::StartServer { update } => {
                self.start_managed_server(update);
            }
            PendingGpuAction::Install { update } => {
                self.start_install_task(update);
            }
        }
    }

    fn start_install_task(&mut self, update: bool) {
        if self.dashboard.install_running {
            self.toast("Install/update is already running.", ToastKind::Warn);
            return;
        }
        self.dashboard.install_running = true;
        self.dashboard.show_logs = true;
        self.dashboard.install_progress = None;
        self.dashboard.push_log(if update {
            "Starting update...".into()
        } else {
            "Starting install...".into()
        });
        let cfg = self.cfg.clone();
        let tx = self.event_tx.clone();
        self.install_handle = Some(tokio::spawn(async move {
            let (ptx, mut prx) = mpsc::unbounded_channel::<ProgressMsg>();
            let tx_fwd = tx.clone();
            let fwd = tokio::spawn(async move {
                while let Some(msg) = prx.recv().await {
                    let _ = tx_fwd.send(AppEvent::InstallProgress(msg));
                }
            });
            let res = install::run_install_progress(&cfg, update, &ptx)
                .await
                .map_err(|e| e.to_string());
            drop(ptx);
            let _ = fwd.await;
            let _ = tx.send(AppEvent::InstallDone(res));
        }));
    }

    fn start_managed_server(&mut self, update: bool) {
        if self.has_owned_server() {
            self.toast("TUI-managed llama-swap is already running.", ToastKind::Warn);
            return;
        }
        if install::port_open(self.cfg.port) {
            self.toast(
                format!("Port {} is already in use by an external server.", self.cfg.port),
                ToastKind::Warn,
            );
            return;
        }
        let swap_bin = self.cfg.bin_dir.join("llama-swap");
        if !swap_bin.exists() && !update {
            self.toast("Not installed yet. Press 'I' to install first.", ToastKind::Warn);
            return;
        }
        self.dashboard.show_logs = true;
        if update {
            self.dashboard.install_running = true;
            self.dashboard.push_log("Checking for updates before starting server...".into());
            let cfg = self.cfg.clone();
            let tx = self.event_tx.clone();
            self.install_handle = Some(tokio::spawn(async move {
                let (ptx, mut prx) = mpsc::unbounded_channel::<ProgressMsg>();
                let tx_fwd = tx.clone();
                let fwd = tokio::spawn(async move {
                    while let Some(msg) = prx.recv().await {
                        let _ = tx_fwd.send(AppEvent::InstallProgress(msg));
                    }
                });
                let _ = install::install_llamacpp_progress(&cfg, true, &ptx).await;
                let _ = install::install_swap_progress(&cfg, true, &ptx).await;
                drop(ptx);
                let _ = fwd.await;
                let _ = tx.send(AppEvent::InstallDone(Ok("__start_after_update__".into())));
            }));
            return;
        }
        self.spawn_llama_swap_child();
    }

    fn spawn_llama_swap_child(&mut self) {
        if let Err(e) = config::write_config(&self.cfg) {
            self.toast(format!("Failed to write config.yaml: {e}"), ToastKind::Error);
            return;
        }
        let swap_bin = self.cfg.bin_dir.join("llama-swap");
        let active = self.cfg.active_config_path();
        let mut cmd = tokio::process::Command::new(&swap_bin);
        cmd.args([
            "--config",
            &active.to_string_lossy(),
            "--listen",
            &self.cfg.listen_addr,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

        match cmd.spawn() {
            Ok(mut child) => {
                if let Some(stdout) = child.stdout.take() {
                    let tx = self.event_tx.clone();
                    tokio::spawn(async move {
                        let mut lines = BufReader::new(stdout).lines();
                        while let Ok(Some(line)) = lines.next_line().await {
                            let _ = tx.send(AppEvent::ServerOutput(line));
                        }
                    });
                }
                if let Some(stderr) = child.stderr.take() {
                    let tx = self.event_tx.clone();
                    tokio::spawn(async move {
                        let mut lines = BufReader::new(stderr).lines();
                        while let Ok(Some(line)) = lines.next_line().await {
                            let _ = tx.send(AppEvent::ServerOutput(line));
                        }
                    });
                }
                self.dashboard.push_log(format!(
                    "Started llama-swap on {}",
                    self.cfg.listen_addr
                ));
                self.dashboard.server_owned = true;
                self.server_child = Some(child);
                self.toast("Started llama-swap.", ToastKind::Ok);
                self.spawn_status_refresh();
            }
            Err(e) => {
                self.toast(format!("Failed to start llama-swap: {e}"), ToastKind::Error);
            }
        }
    }

    pub async fn stop_managed_server(&mut self) {
        let Some(mut child) = self.server_child.take() else {
            return;
        };
        if let Some(pid) = child.id() {
            unsafe {
                libc::kill(pid as i32, libc::SIGTERM);
            }
        }
        let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
        let _ = child.kill().await;
        self.dashboard.server_owned = false;
        self.dashboard.push_log("Stopped llama-swap.".into());
        self.toast("Stopped llama-swap.", ToastKind::Info);
        self.spawn_status_refresh();
    }

    pub async fn shutdown_tasks(&mut self) {
        if let Some(tx) = self.eval_cancel_tx.take() {
            let _ = tx.send(());
        }
        if let Some(h) = self.eval_handle.take() {
            let _ = tokio::time::timeout(Duration::from_secs(5), h).await;
        }
        for h in [
            self.install_handle.take(),
            self.model_job_handle.take(),
            self.chat_handle.take(),
            self.analyze_handle.take(),
            self.ocr_handle.take(),
            self.bench_handle.take(),
            self.agent_handle.take(),
        ]
        .into_iter()
        .flatten()
        {
            h.abort();
        }
        self.stop_managed_server().await;
    }

    fn start_model_download(&mut self, catalog_name: String, vision: bool) {
        if self.models.job_running {
            self.toast("A model download is already running.", ToastKind::Warn);
            return;
        }
        self.models.job_running = true;
        self.models.job_status = format!("Downloading {catalog_name}...");
        self.models.job_progress = None;
        let cfg = self.cfg.clone();
        let tx = self.event_tx.clone();
        self.model_job_handle = Some(tokio::spawn(async move {
            let (ptx, mut prx) = mpsc::unbounded_channel::<ProgressMsg>();
            let tx_fwd = tx.clone();
            let fwd = tokio::spawn(async move {
                while let Some(msg) = prx.recv().await {
                    let _ = tx_fwd.send(AppEvent::ModelJobProgress(msg));
                }
            });
            let res = install::add_model_progress(&cfg, &catalog_name, vision, &ptx)
                .await
                .map_err(|e| e.to_string());
            drop(ptx);
            let _ = fwd.await;
            let _ = tx.send(AppEvent::ModelJobDone(res));
        }));
    }

    fn start_mmproj_download(&mut self, catalog_name: String) {
        if self.models.job_running {
            self.toast("A model download is already running.", ToastKind::Warn);
            return;
        }
        self.models.job_running = true;
        self.models.job_status = format!("Downloading vision part for {catalog_name}...");
        self.models.job_progress = None;
        let cfg = self.cfg.clone();
        let tx = self.event_tx.clone();
        self.model_job_handle = Some(tokio::spawn(async move {
            let (ptx, mut prx) = mpsc::unbounded_channel::<ProgressMsg>();
            let tx_fwd = tx.clone();
            let fwd = tokio::spawn(async move {
                while let Some(msg) = prx.recv().await {
                    let _ = tx_fwd.send(AppEvent::ModelJobProgress(msg));
                }
            });
            let res = install::download_mmproj_progress(&cfg, &catalog_name, &ptx)
                .await
                .map_err(|e| e.to_string());
            drop(ptx);
            let _ = fwd.await;
            let _ = tx.send(AppEvent::ModelJobDone(res));
        }));
    }

    fn hf_advisor_model(&self) -> String {
        if let Some(ref m) = self.models.hf_ai_model {
            return m.clone();
        }
        if let Some(ref mon) = self.dashboard.monitor {
            if let Some(ready) = mon.models.iter().find(|m| m.state == "ready") {
                return ready.id.clone();
            }
        }
        self.cfg.default_model()
    }

    fn hf_hw_context(&self) -> HardwareContext {
        let avail_ram_gb = if self.models.avail_ram_gb > 0 {
            self.models.avail_ram_gb
        } else {
            install::avail_ram_gb()
        };
        let gpu_summary = self
            .dashboard
            .monitor
            .as_ref()
            .and_then(|m| m.gpu.as_ref())
            .map(|g| {
                format!(
                    "{} ({:.1}/{:.1} GB VRAM used)",
                    g.name,
                    g.used / 1024.0,
                    g.total / 1024.0
                )
            });
        let installed_ids = self.models.installed.iter().map(|m| m.id.clone()).collect();
        HardwareContext {
            avail_ram_gb,
            gpu_summary,
            installed_ids,
        }
    }

    fn cancel_hf_ai(&mut self) {
        if let Some(h) = self.hf_ai_handle.take() {
            h.abort();
        }
        self.models.hf_ai_running = false;
        self.models.hf_ai_status.clear();
    }

    fn start_hf_search(&mut self) {
        let query = self.models.hf_query.value().trim().to_string();
        if query.is_empty() {
            return;
        }
        self.cancel_hf_ai();
        self.models.hf_searching = true;
        self.models.hf_error = None;
        self.models.hf_files = None;
        self.models.hf_focus_files = false;
        self.models.hf_ai_answer.clear();
        self.models.hf_ai_error = None;
        self.models.hf_ai_picked_repo = None;
        self.models.hf_ai_picked_file = None;
        self.models.hf_ai_queries.clear();
        self.models.hf_ai_scroll = 0;

        let tx = self.event_tx.clone();
        if self.models.hf_ai_enabled {
            self.models.hf_ai_running = true;
            self.models.hf_ai_status = "Planning Hugging Face search...".into();
            let api = self.api.clone();
            let model = self.hf_advisor_model();
            let hw = self.hf_hw_context();
            self.hf_ai_handle = Some(tokio::spawn(async move {
                let res = hf_advisor::ai_search_hf_gguf(&api, &model, &query, &hw)
                    .await
                    .map_err(|e| e.to_string());
                let _ = tx.send(AppEvent::HfSearchAiLoaded(res));
            }));
        } else {
            self.models.hf_ai_queries = vec![query.clone()];
            tokio::spawn(async move {
                let res = install::search_hf_gguf(&query)
                    .await
                    .map_err(|e| e.to_string());
                let _ = tx.send(AppEvent::HfSearchLoaded(res));
            });
        }
    }

    fn start_hf_ai_recommend_repos(&mut self) {
        if self.models.hf_repos.is_empty() {
            return;
        }
        self.cancel_hf_ai();
        self.models.hf_ai_running = true;
        self.models.hf_ai_status = "Evaluating repositories...".into();
        self.models.hf_ai_answer.clear();
        self.models.hf_ai_error = None;
        self.models.hf_ai_picked_repo = None;
        self.models.hf_ai_scroll = 0;

        let api = self.api.clone();
        let model = self.hf_advisor_model();
        let query = self.models.hf_query.value().to_string();
        let searched_queries = self.models.hf_ai_queries.clone();
        let repos = self.models.hf_repos.clone();
        let hw = self.hf_hw_context();
        let tx = self.event_tx.clone();
        self.hf_ai_handle = Some(tokio::spawn(async move {
            hf_advisor::stream_recommend_repos(
                &api,
                &model,
                &query,
                &searched_queries,
                &repos,
                &hw,
                |ev| {
                    let _ = tx.send(AppEvent::HfAdvisor(ev));
                },
            )
            .await;
        }));
    }

    fn start_hf_ai_recommend_file(&mut self) {
        let Some(files) = self.models.hf_files.clone() else {
            return;
        };
        if files.ggufs.is_empty() {
            return;
        }
        self.cancel_hf_ai();
        self.models.hf_ai_running = true;
        self.models.hf_ai_status = "Evaluating GGUF quantizations...".into();
        self.models.hf_ai_answer.clear();
        self.models.hf_ai_error = None;
        self.models.hf_ai_picked_file = None;
        self.models.hf_ai_scroll = 0;

        let api = self.api.clone();
        let model = self.hf_advisor_model();
        let query = self.models.hf_query.value().to_string();
        let hw = self.hf_hw_context();
        let tx = self.event_tx.clone();
        self.hf_ai_handle = Some(tokio::spawn(async move {
            hf_advisor::stream_recommend_file(&api, &model, &query, &files, &hw, |ev| {
                let _ = tx.send(AppEvent::HfAdvisor(ev));
            })
            .await;
        }));
    }

    fn current_hf_compare_candidate(&self) -> Option<crate::tui::tabs::models::CompareCandidate> {
        use crate::tui::tabs::models::CompareCandidate;
        if self.models.hf_focus_files {
            let files = self.models.hf_files.as_ref()?;
            let f = files.ggufs.get(self.models.hf_file_sel)?;
            let base = f.path.rsplit('/').next().unwrap_or(&f.path).to_string();
            return Some(CompareCandidate {
                key: format!("{}/{}", files.repo_id, f.path),
                repo_id: files.repo_id.clone(),
                file_name: Some(base),
                size_bytes: Some(f.size_bytes),
                mmproj_bytes: files.best_mmproj.as_ref().map(|m| m.size_bytes),
                url: format!("https://huggingface.co/{}/blob/main/{}", files.repo_id, f.path),
            });
        }
        let repo = self.models.hf_repos.get(self.models.hf_repo_sel)?;
        Some(CompareCandidate {
            key: repo.id.clone(),
            repo_id: repo.id.clone(),
            file_name: None,
            size_bytes: None,
            mmproj_bytes: None,
            url: format!("https://huggingface.co/{}", repo.id),
        })
    }

    fn toggle_hf_compare(&mut self) {
        let Some(cand) = self.current_hf_compare_candidate() else {
            self.toast("Nothing highlighted to select.", ToastKind::Info);
            return;
        };
        if let Some(pos) = self.models.compare_list.iter().position(|c| c.key == cand.key) {
            self.models.compare_list.remove(pos);
            self.toast(
                format!("Removed from compare ({} selected)", self.models.compare_list.len()),
                ToastKind::Info,
            );
        } else {
            self.models.compare_list.push(cand);
            self.toast(
                format!("Selected for compare ({} selected)", self.models.compare_list.len()),
                ToastKind::Ok,
            );
        }
    }

    fn copy_hf_selection(&mut self) {
        if !self.models.compare_list.is_empty() {
            let text = self
                .models
                .compare_list
                .iter()
                .enumerate()
                .map(|(i, c)| format!("{}. {}", i + 1, c.format_line()))
                .collect::<Vec<_>>()
                .join("\n");
            self.copy_to_clipboard(&text);
            return;
        }
        if let Some(cand) = self.current_hf_compare_candidate() {
            self.copy_to_clipboard(&cand.format_line());
        } else {
            self.toast("Nothing selected to copy.", ToastKind::Info);
        }
    }

    fn start_hf_ai_compare(&mut self) {
        let mut candidates: Vec<String> = self
            .models
            .compare_list
            .iter()
            .map(|c| c.format_line())
            .collect();
        if candidates.len() == 1 {
            if let Some(cur) = self.current_hf_compare_candidate() {
                if self.models.compare_list.first().map(|c| &c.key) != Some(&cur.key) {
                    candidates.push(cur.format_line());
                }
            }
        }
        if candidates.is_empty() {
            if self.models.hf_focus_files {
                if let Some(files) = &self.models.hf_files {
                    let mm = files.best_mmproj.as_ref().map(|m| m.size_bytes);
                    for f in files.ggufs.iter().take(5) {
                        let base = f.path.rsplit('/').next().unwrap_or(&f.path);
                        let sz = crate::orphans::fmt_gib(f.size_bytes);
                        let mm_note = mm
                            .map(|m| format!(" (+ {} vision)", crate::orphans::fmt_gib(m)))
                            .unwrap_or_default();
                        candidates.push(format!("{} / {} — {}{}", files.repo_id, base, sz, mm_note));
                    }
                }
            } else {
                for r in self.models.hf_repos.iter().take(5) {
                    candidates.push(format!(
                        "{} (downloads: {}, vision: {})",
                        r.id, r.downloads, r.has_vision_tag
                    ));
                }
            }
        }
        if candidates.is_empty() {
            self.toast("Search or select models first (/ or x).", ToastKind::Info);
            return;
        }

        self.cancel_hf_ai();
        self.models.hf_ai_running = true;
        self.models.hf_ai_status = "Comparing models...".into();
        self.models.hf_ai_answer.clear();
        self.models.hf_ai_error = None;
        self.models.hf_ai_scroll = 0;
        let api = self.api.clone();
        let model = self
            .models
            .hf_ai_model
            .clone()
            .unwrap_or_else(|| self.cfg.default_model());
        let query = self.models.hf_query.value().trim().to_string();
        let hw = self.hf_hw_context();
        let tx = self.event_tx.clone();
        self.hf_ai_handle = Some(tokio::spawn(async move {
            hf_advisor::stream_compare_models(&api, &model, &query, &candidates, &hw, |ev| {
                let _ = tx.send(AppEvent::HfAdvisor(ev));
            })
            .await;
        }));
    }

    fn start_hf_files(&mut self, repo_id: String) {
        self.models.hf_searching = true;
        self.models.hf_error = None;
        let tx = self.event_tx.clone();
        tokio::spawn(async move {
            let res = install::fetch_hf_repo_files(&repo_id)
                .await
                .map_err(|e| e.to_string());
            let _ = tx.send(AppEvent::HfFilesLoaded(res));
        });
    }

    fn start_hf_download(&mut self) {
        if self.models.job_running {
            self.toast("A model download is already running.", ToastKind::Warn);
            return;
        }
        let Some(files) = &self.models.hf_files else {
            return;
        };
        let Some(gguf) = files.ggufs.get(self.models.hf_file_sel) else {
            return;
        };
        let repo_id = files.repo_id.clone();
        let gguf_path = gguf.path.clone();
        let mmproj_path = files.best_mmproj.as_ref().map(|m| m.path.clone());
        let fname = gguf_path.rsplit('/').next().unwrap_or(&gguf_path).to_string();
        self.models.job_running = true;
        self.models.job_status = format!("Downloading {fname}...");
        self.models.job_progress = None;
        let cfg = self.cfg.clone();
        let tx = self.event_tx.clone();
        self.model_job_handle = Some(tokio::spawn(async move {
            let (ptx, mut prx) = mpsc::unbounded_channel::<ProgressMsg>();
            let tx_fwd = tx.clone();
            let fwd = tokio::spawn(async move {
                while let Some(msg) = prx.recv().await {
                    let _ = tx_fwd.send(AppEvent::ModelJobProgress(msg));
                }
            });
            let res = install::download_hf_model_progress(
                &cfg,
                &repo_id,
                &gguf_path,
                mmproj_path.as_deref(),
                &ptx,
            )
            .await
            .map_err(|e| e.to_string());
            drop(ptx);
            let _ = fwd.await;
            let _ = tx.send(AppEvent::ModelJobDone(res));
        }));
    }

    fn send_chat_input(&mut self) {
        let raw = self.chat.input.value().trim().to_string();
        if raw.is_empty() {
            return;
        }
        self.chat.input.clear();
        if raw == "/export" || raw.starts_with("/export ") {
            let arg = raw.strip_prefix("/export").unwrap_or("").trim();
            let custom = if arg.is_empty() { None } else { Some(arg) };
            self.export_current_chat_markdown(custom);
            return;
        }
        if raw == "/avatar" || raw.starts_with("/avatar ") {
            let arg = raw.strip_prefix("/avatar").unwrap_or("").trim().to_ascii_lowercase();
            self.chat.avatar_enabled = match arg.as_str() {
                "on" | "1" | "true" => true,
                "off" | "0" | "false" => false,
                _ => !self.chat.avatar_enabled,
            };
            self.chat.history.push(ChatMessage {
                role: ChatRole::Notice,
                content: format!(
                    "(video-maker avatar: {} · ws: {})",
                    if self.chat.avatar_enabled { "ON" } else { "OFF" },
                    self.video_maker.ws_url
                ),
            });
            return;
        }
        if raw == "/mode" || raw.starts_with("/mode ") {
            let arg = raw.strip_prefix("/mode").unwrap_or("").trim().to_ascii_lowercase();
            match arg.as_str() {
                "llm" | "chat" => self.chat.avatar_mode = AvatarMode::Llm,
                "repeat" | "promo" | "script" => self.chat.avatar_mode = AvatarMode::Repeat,
                _ => self.chat.avatar_mode.toggle(),
            }
            self.chat.history.push(ChatMessage {
                role: ChatRole::Notice,
                content: format!("(avatar mode: {})", self.chat.avatar_mode.label()),
            });
            return;
        }
        if raw == "/record" || raw.starts_with("/record ") {
            let arg = raw.strip_prefix("/record").unwrap_or("").trim().to_ascii_lowercase();
            self.chat.avatar_record = match arg.as_str() {
                "on" | "1" | "true" => true,
                "off" | "0" | "false" => false,
                _ => !self.chat.avatar_record,
            };
            self.chat.history.push(ChatMessage {
                role: ChatRole::Notice,
                content: format!(
                    "(video-maker record: {})",
                    if self.chat.avatar_record { "ON" } else { "OFF" }
                ),
            });
            return;
        }
        if raw == "/lang" || raw.starts_with("/lang ") {
            let arg = raw.strip_prefix("/lang").unwrap_or("").trim().to_ascii_lowercase();
            if matches!(arg.as_str(), "en" | "ja" | "fr") {
                self.chat.avatar_lang = arg;
                self.chat.history.push(ChatMessage {
                    role: ChatRole::Notice,
                    content: format!("(avatar lang: {})", self.chat.avatar_lang),
                });
            } else {
                self.chat.history.push(ChatMessage {
                    role: ChatRole::Notice,
                    content: "Usage: /lang <en|ja|fr>".into(),
                });
            }
            return;
        }
        if raw == "/voice" || raw.starts_with("/voice ") {
            let arg = raw.strip_prefix("/voice").unwrap_or("").trim();
            if arg.is_empty() || arg.eq_ignore_ascii_case("off") || arg.eq_ignore_ascii_case("none") {
                self.chat.avatar_voice = None;
            } else {
                self.chat.avatar_voice = Some(arg.to_string());
            }
            self.chat.history.push(ChatMessage {
                role: ChatRole::Notice,
                content: format!(
                    "(avatar voice: {})",
                    self.chat.avatar_voice.as_deref().unwrap_or("default")
                ),
            });
            return;
        }
        if let Some(script) = raw.strip_prefix("/repeat ") {
            let script = script.trim();
            if !script.is_empty() {
                self.send_repeat_to_video_maker(script);
                return;
            }
        }
        match raw.as_str() {
            "exit" | "quit" => {
                self.mode = InputMode::Normal;
                self.chat.history.push(ChatMessage {
                    role: ChatRole::Notice,
                    content: "(left chat input; press 'q' to quit app)".into(),
                });
                return;
            }
            "/fast" => {
                self.chat.fast = true;
                self.chat.history.push(ChatMessage {
                    role: ChatRole::Notice,
                    content: "(thinking off)".into(),
                });
                return;
            }
            "/think" => {
                self.chat.fast = false;
                self.chat.history.push(ChatMessage {
                    role: ChatRole::Notice,
                    content: "(thinking on)".into(),
                });
                return;
            }
            "/reset" | "/new" => {
                self.new_chat_session();
                return;
            }
            "/retry" => {
                self.retry_last_chat();
                return;
            }
            "/stats" => {
                let text = match &self.chat.last_stats {
                    Some(st) => format_summary_plain(st, false),
                    None => "(no answer yet)".into(),
                };
                self.chat.history.push(ChatMessage {
                    role: ChatRole::Notice,
                    content: text,
                });
                return;
            }
            "/history" => {
                save_chat_session(&self.cfg.llm_home, &self.chat);
                let sessions = list_saved_chat_sessions(&self.cfg.llm_home);
                if sessions.is_empty() {
                    self.toast("No saved conversations in ~/llm/chats yet.", ToastKind::Info);
                } else {
                    self.open_modal(Modal::ChatHistory {
                        sessions,
                        selected: 0,
                    });
                }
                return;
            }
            _ => {}
        }

        if doctor::has_doctor_mention(&raw) && doctor::extract_doctor_query(&raw).is_none() {
            self.chat.history.push(ChatMessage {
                role: ChatRole::Notice,
                content: "Usage: @doctor <your health or medicine question>".into(),
            });
            return;
        }

        if self.chat.streaming {
            self.toast("Wait for current reply or press Esc to cancel.", ToastKind::Warn);
            return;
        }
        self.chat.push_user_message(raw.clone());
        append_chat_history_markdown(
            &self.cfg.llm_home,
            &mut self.chat.chat_log_path,
            "you",
            &raw,
        );
        save_chat_session(&self.cfg.llm_home, &self.chat);
        self.dispatch_chat_prompt(raw);
    }

    fn retry_last_chat(&mut self) {
        if self.chat.streaming {
            self.toast("Wait for current reply or press Esc to cancel.", ToastKind::Warn);
            return;
        }
        let Some(user_idx) = self
            .chat
            .history
            .iter()
            .rposition(|m| matches!(m.role, ChatRole::User))
        else {
            self.toast("No user message to re-execute.", ToastKind::Info);
            return;
        };
        let raw = self.chat.history[user_idx].content.clone();
        self.chat.history.truncate(user_idx + 1);
        while self
            .chat
            .api_messages
            .last()
            .and_then(|m| m.get("role").and_then(|r| r.as_str()))
            == Some("assistant")
        {
            self.chat.api_messages.pop();
        }
        let already_has_user = self
            .chat
            .api_messages
            .last()
            .map(|m| {
                m.get("role").and_then(|r| r.as_str()) == Some("user")
                    && m.get("content").and_then(|c| c.as_str()) == Some(raw.as_str())
            })
            .unwrap_or(false);
        if !already_has_user {
            self.chat
                .api_messages
                .push(json!({"role": "user", "content": raw}));
        }
        save_chat_session(&self.cfg.llm_home, &self.chat);
        self.dispatch_chat_prompt(raw);
    }

    fn send_repeat_to_video_maker(&mut self, text: &str) {
        let turn_id = uuid::Uuid::new_v4().to_string();
        let chunks = SentenceChunker::chunk_text(text);
        let count = chunks.len();
        for chunk in chunks {
            self.video_maker.send_speak(
                &turn_id,
                AvatarMode::Repeat,
                self.chat.avatar_record,
                chunk,
                &self.chat.avatar_lang,
                self.chat.avatar_voice.as_deref(),
            );
        }
        self.video_maker.send_end_turn(&turn_id);
        self.chat.history.push(ChatMessage {
            role: ChatRole::Notice,
            content: format!(
                "(sent {count} chunk{} to video-maker [repeat{}])",
                if count == 1 { "" } else { "s" },
                if self.chat.avatar_record { " · REC" } else { "" }
            ),
        });
    }

    fn dispatch_chat_prompt(&mut self, raw: String) {
        if self.chat.avatar_enabled && self.chat.avatar_mode == AvatarMode::Repeat {
            self.send_repeat_to_video_maker(&raw);
            return;
        }

        self.chat.streaming = true;
        self.chat.stream_status = "waiting for server...".into();
        self.chat.live_reasoning.clear();
        self.chat.live_answer.clear();
        self.chat.live_tokens = 0;
        self.chat.live_tps = 0.0;
        self.chat.scroll_from_bottom = 0;

        if let Some(question) = doctor::extract_doctor_query(&raw) {
            let fallback_rows = self.cfg.read_installed_models();
            let selection = doctor::select_doctor_models(&self.models.installed, &fallback_rows);
            let labels = selection.all_labels();
            let notice = if labels.is_empty() {
                "(@doctor: no Ayurveda or Chinese medicine models installed)".to_string()
            } else {
                format!("(@doctor consulting {})", labels.join(" · "))
            };
            self.chat.history.push(ChatMessage {
                role: ChatRole::Notice,
                content: notice,
            });
            let api = self.api.clone();
            let tx = self.event_tx.clone();
            let fast = self.chat.fast;
            self.chat_handle = Some(tokio::spawn(async move {
                let tx_ev = tx.clone();
                let res = doctor::run_doctor_chat(&api, &question, &selection, fast, move |ev| {
                    let _ = tx_ev.send(AppEvent::ChatStream(ev));
                })
                .await;
                let _ = tx.send(AppEvent::ChatDone(res));
            }));
            return;
        }

        if let Some(criteria) = mercari::extract_mercari_query(&raw) {
            let model_id = mercari::select_mercari_model(
                &self.models.installed,
                &self.chat.model,
                &self.cfg.default_model(),
            );
            let model_id = if self.chat.fast && !model_id.ends_with(":fast") {
                format!("{model_id}:fast")
            } else {
                model_id
            };
            self.chat.history.push(ChatMessage {
                role: ChatRole::Notice,
                content: format!("(@mercari using local model `{model_id}` + mercari-mcp)"),
            });
            let api = self.api.clone();
            let tx = self.event_tx.clone();
            self.chat_handle = Some(tokio::spawn(async move {
                let tx_ev = tx.clone();
                let tx_cards = tx.clone();
                let res = mercari::run_mercari_chat_search(
                    &api,
                    &criteria,
                    &model_id,
                    move |ev| {
                        let _ = tx_ev.send(AppEvent::ChatStream(ev));
                    },
                    move |cards| {
                        let _ = tx_cards.send(AppEvent::MercariResults(cards));
                    },
                )
                .await
                .map_err(|e| e.to_string());
                let _ = tx.send(AppEvent::ChatDone(res));
            }));
            return;
        }

        let model_id = if self.chat.fast && !self.chat.model.ends_with(":fast") {
            format!("{}:fast", self.chat.model)
        } else {
            self.chat.model.clone()
        };
        let body = json!({
            "model": model_id,
            "messages": self.chat.api_messages,
        });
        let api = self.api.clone();
        let tx = self.event_tx.clone();
        let avatar_enabled = self.chat.avatar_enabled;
        let avatar_record = self.chat.avatar_record;
        let avatar_lang = self.chat.avatar_lang.clone();
        let avatar_voice = self.chat.avatar_voice.clone();
        let turn_id = uuid::Uuid::new_v4().to_string();
        self.chat.active_turn_id = if avatar_enabled { Some(turn_id.clone()) } else { None };
        let vm = self.video_maker.clone();
        self.chat_handle = Some(tokio::spawn(async move {
            let tx_ev = tx.clone();
            let mut chunker = SentenceChunker::new();
            let res = api
                .stream_chat_with_events(body, |ev| {
                    if avatar_enabled {
                        if let StreamEvent::ContentDelta(ref delta) = ev {
                            for sentence in chunker.push_delta(delta) {
                                vm.send_speak(
                                    &turn_id,
                                    AvatarMode::Llm,
                                    avatar_record,
                                    sentence,
                                    &avatar_lang,
                                    avatar_voice.as_deref(),
                                );
                            }
                        }
                    }
                    let _ = tx_ev.send(AppEvent::ChatStream(ev));
                })
                .await
                .map_err(|e| e.to_string());
            if avatar_enabled {
                if let Some(rest) = chunker.flush_remaining() {
                    vm.send_speak(
                        &turn_id,
                        AvatarMode::Llm,
                        avatar_record,
                        rest,
                        &avatar_lang,
                        avatar_voice.as_deref(),
                    );
                }
                vm.send_end_turn(&turn_id);
            }
            let _ = tx.send(AppEvent::ChatDone(res));
        }));
    }

    fn start_analyze(&mut self) {
        if self.analyze_ocr.a_running {
            return;
        }
        let source = self.analyze_ocr.a_source.value().trim().to_string();
        if source.is_empty() {
            self.toast("Enter a source file path or URL.", ToastKind::Warn);
            return;
        }
        let lang = self.analyze_ocr.a_lang.value().trim().to_string();
        let model_opt = Some(self.analyze_ocr.a_model.value().trim().to_string())
            .filter(|s| !s.is_empty());
        let host_opt = Some(self.analyze_ocr.a_host.value().trim().to_string())
            .filter(|s| !s.is_empty());
        let fast = self.analyze_ocr.a_fast;
        let api = ApiClient::new(&self.cfg, host_opt.as_deref());

        self.analyze_ocr.a_running = true;
        self.analyze_ocr.a_status = "starting...".into();
        self.analyze_ocr.a_reasoning.clear();
        self.analyze_ocr.a_output.clear();
        self.analyze_ocr.a_summary.clear();
        self.analyze_ocr.a_saved_path = None;
        self.analyze_ocr.a_error = None;
        self.analyze_ocr.a_scroll = 0;

        let tx = self.event_tx.clone();
        self.analyze_handle = Some(tokio::spawn(async move {
            let (atx, mut arx) = mpsc::unbounded_channel::<AnalyzeEvent>();
            let tx_fwd = tx.clone();
            let fwd = tokio::spawn(async move {
                while let Some(ev) = arx.recv().await {
                    let _ = tx_fwd.send(AppEvent::Analyze(ev));
                }
            });
            let res = analyze::run_analyze_streaming(
                &api,
                &source,
                if lang.is_empty() { "the same language as the article" } else { &lang },
                fast,
                model_opt.as_deref(),
                atx,
            )
            .await
            .map_err(|e| e.to_string());
            let _ = fwd.await;
            let _ = tx.send(AppEvent::AnalyzeFinished(res));
        }));
    }

    fn start_ocr(&mut self) {
        if self.analyze_ocr.o_running {
            return;
        }
        let image = self.analyze_ocr.o_image.value().trim().to_string();
        if image.is_empty() {
            self.toast("Enter an image path.", ToastKind::Warn);
            return;
        }
        let mode = OCR_MODES[self.analyze_ocr.o_mode_idx % OCR_MODES.len()].to_string();
        let split = self.analyze_ocr.o_split.value().trim().to_string();
        let crop = Some(self.analyze_ocr.o_crop.value().trim().to_string())
            .filter(|s| !s.is_empty());
        let model = Some(self.analyze_ocr.o_model.value().trim().to_string())
            .filter(|s| !s.is_empty());
        let max_tokens = self
            .analyze_ocr
            .o_max_tokens
            .value()
            .trim()
            .parse::<u64>()
            .unwrap_or(4096);
        let out_opt = Some(self.analyze_ocr.o_out.value().trim().to_string())
            .filter(|s| !s.is_empty());

        self.analyze_ocr.o_running = true;
        self.analyze_ocr.o_status = "preparing image...".into();
        self.analyze_ocr.o_output.clear();
        self.analyze_ocr.o_stuck = false;
        self.analyze_ocr.o_saved_path = None;
        self.analyze_ocr.o_error = None;
        self.analyze_ocr.o_scroll = 0;

        let api = self.api.clone();
        let tx = self.event_tx.clone();
        self.ocr_handle = Some(tokio::spawn(async move {
            let (otx, mut orx) = mpsc::unbounded_channel::<OcrEvent>();
            let tx_fwd = tx.clone();
            let fwd = tokio::spawn(async move {
                while let Some(ev) = orx.recv().await {
                    let _ = tx_fwd.send(AppEvent::Ocr(ev));
                }
            });
            let res = ocr::run_ocr_streaming(
                &api,
                &image,
                &mode,
                if split.is_empty() { "auto" } else { &split },
                model.as_deref(),
                crop.as_deref(),
                max_tokens,
                out_opt.as_deref(),
                otx,
            )
            .await
            .map_err(|e| e.to_string());
            let _ = fwd.await;
            let _ = tx.send(AppEvent::OcrFinished(res));
        }));
    }

    fn start_bench(&mut self) {
        if self.bench_eval.bench_running {
            return;
        }
        let model = self.bench_eval.bench_model.clone();
        self.bench_eval.bench_running = true;
        self.bench_eval.bench_status = format!("Starting benchmark for {model}...");
        self.bench_eval.bench_results.clear();
        self.bench_eval.bench_error = None;
        let api = self.api.clone();
        let tx = self.event_tx.clone();
        self.bench_handle = Some(tokio::spawn(async move {
            let (btx, mut brx) = mpsc::unbounded_channel::<BenchEvent>();
            let tx_fwd = tx.clone();
            let fwd = tokio::spawn(async move {
                while let Some(ev) = brx.recv().await {
                    let _ = tx_fwd.send(AppEvent::Bench(ev));
                }
            });
            let res = eval::run_bench_streaming(&api, &model, btx)
                .await
                .map_err(|e| e.to_string());
            let _ = fwd.await;
            let _ = tx.send(AppEvent::BenchFinished(res));
        }));
    }

    fn start_eval(&mut self) {
        if self.bench_eval.eval_running {
            return;
        }
        if self.bench_eval.eval_selected_models.is_empty() {
            self.toast("Select at least one model for eval.", ToastKind::Warn);
            return;
        }
        let pairs = self.bench_eval.selected_pairs();
        let what = EVAL_SUITES[self.bench_eval.eval_suite_idx % EVAL_SUITES.len()].to_string();
        if (what == "all" || what == "translation") && pairs.is_empty() {
            self.toast("Select at least one translation pair.", ToastKind::Warn);
            return;
        }
        let cfg = EvalConfig {
            what,
            models: self.bench_eval.eval_selected_models.clone(),
            judge: self.bench_eval.eval_judge.clone(),
            pairs,
            fast: self.bench_eval.eval_fast,
            step: self.bench_eval.eval_step,
            no_run: self.bench_eval.eval_no_run,
        };
        let (cancel_tx, cancel_rx) = oneshot::channel();
        let (step_tx, step_rx) = mpsc::unbounded_channel();
        self.eval_cancel_tx = Some(cancel_tx);
        self.eval_step_tx = Some(step_tx);
        self.bench_eval.eval_running = true;
        self.bench_eval.eval_status = "starting...".into();
        self.bench_eval.eval_done = 0;
        self.bench_eval.eval_total = 0;
        self.bench_eval.eval_items.clear();
        self.bench_eval.eval_summary.clear();
        self.bench_eval.eval_report_path = None;
        self.bench_eval.eval_error = None;
        self.bench_eval.eval_scroll = 0;
        self.bench_eval.eval_step_pause = None;

        let api = self.api.clone();
        let tx = self.event_tx.clone();
        self.eval_handle = Some(tokio::spawn(async move {
            let (etx, mut erx) = mpsc::unbounded_channel::<EvalEvent>();
            let tx_fwd = tx.clone();
            let fwd = tokio::spawn(async move {
                while let Some(ev) = erx.recv().await {
                    let _ = tx_fwd.send(AppEvent::Eval(ev));
                }
            });
            let res = eval::run_eval_streaming(api, cfg, etx, cancel_rx, step_rx)
                .await
                .map_err(|e| e.to_string());
            let _ = fwd.await;
            let _ = tx.send(AppEvent::EvalFinished(res));
        }));
    }

    // ---- Agent: call an MCP site, and pay it

    /// Run a step of the agent. One at a time, and its last event ends it.
    fn spawn_agent<F>(&mut self, status: &str, work: impl FnOnce(mpsc::UnboundedSender<AgentEvent>) -> F)
    where
        F: std::future::Future<Output = AgentEvent> + Send + 'static,
    {
        self.agent.running = true;
        self.agent.status = status.into();
        self.agent.error = None;
        self.agent.scroll = 0;
        let (atx, mut arx) = mpsc::unbounded_channel::<AgentEvent>();
        let work = work(atx);
        let tx = self.event_tx.clone();
        self.agent_handle = Some(tokio::spawn(async move {
            tokio::pin!(work);
            let last = loop {
                tokio::select! {
                    biased;
                    Some(ev) = arx.recv() => { let _ = tx.send(AppEvent::Agent(ev)); }
                    last = &mut work => break last,
                }
            };
            while let Ok(ev) = arx.try_recv() {
                let _ = tx.send(AppEvent::Agent(ev));
            }
            let _ = tx.send(AppEvent::Agent(last));
        }));
    }

    fn start_agent_connect(&mut self) {
        let site = self.agent.site.value().trim().to_string();
        if mercari::is_local_mercari_site(&site) {
            self.agent.client = None;
            self.agent.tools.clear();
            self.agent.reply = None;
            self.spawn_agent("connecting to local mercari-mcp...", |_| async move {
                AgentEvent::LocalTools(mercari::list_mercari_tools().await.map_err(|e| e.to_string()))
            });
            return;
        }
        let signer = match Signer::load(&self.cfg, self.agent.signing) {
            Ok(s) => s,
            Err(e) => return self.toast(format!("{e}"), ToastKind::Error),
        };
        self.agent.client = None;
        self.agent.tools.clear();
        self.agent.reply = None;
        self.spawn_agent("asking the site for its tools...", |_| async move { AgentEvent::Tools(Client::connect(&site, signer).await.map(|(c, t)| (Box::new(c), t))) });
    }

    fn start_agent_call(&mut self) {
        if mercari::is_local_mercari_site(self.agent.site.value()) {
            let Some(tool) = self.agent.tool().cloned() else {
                self.toast("Press r to load mercari-mcp tools first.", ToastKind::Warn);
                return;
            };
            let args = self.agent.args.value().to_string();
            self.agent.reply = None;
            self.spawn_agent("calling mercari-mcp...", |_| async move {
                AgentEvent::Reply(
                    mercari::call_mercari_tool_for_agent(&tool.name, &args)
                        .await
                        .map_err(|e| e.to_string()),
                )
            });
            return;
        }
        let (Some(client), Some(tool)) = (self.agent.client.clone(), self.agent.tool().cloned()) else {
            self.toast("Press r to load the site's tools first.", ToastKind::Warn);
            return;
        };
        let call = match Call::new(&tool.name, self.agent.args.value()) {
            Ok(c) => c,
            Err(e) => return self.toast(e, ToastKind::Error),
        };
        let mut set = self.agent.settings.clone();
        set.site = client.url().to_string();
        set.network = self.agent.network;
        let mut tracker = self.agent.tracker.clone();
        let metrics = self.agent.metrics.clone();
        self.agent.reply = None;
        self.spawn_agent("calling...", |tx| async move {
            match agent::call_autonomous(&client, &call, &set, &mut tracker, metrics.as_deref()).await {
                Ok((reply, Some(dec))) => {
                    let _ = tx.send(AgentEvent::Decision(dec));
                    AgentEvent::Reply(Ok(reply))
                }
                Ok((reply, None)) => AgentEvent::Reply(Ok(reply)),
                Err(e) => AgentEvent::Reply(Err(e)),
            }
        });
    }

    fn start_agent_discover(&mut self) {
        let site = self.agent.site.value().trim().to_string();
        let signer = match Signer::load(&self.cfg, self.agent.signing) {
            Ok(s) => s,
            Err(e) => return self.toast(format!("{e}"), ToastKind::Error),
        };
        let existing_client = self.agent.client.clone().filter(|c| c.url() == site);
        let existing_tools = self.agent.tools.clone();
        let mut set = self.agent.settings.clone();
        set.site = site.clone();
        set.network = self.agent.network;
        let mut tracker = self.agent.tracker.clone();
        let metrics = self.agent.metrics.clone();
        let llm_home = self.cfg.llm_home.clone();
        let crawl_site = self.agent.discover_site.value().trim().to_string();
        if crawl_site.is_empty() {
            return self.toast("Discover site is empty (press D to set it).", ToastKind::Warn);
        }
        let max_per_run = self.agent.discover_max.max(1);
        self.agent.reply = None;
        self.spawn_agent(&format!("discovering from {crawl_site}..."), |tx| async move {
            let client = match existing_client {
                Some(c) if !existing_tools.is_empty() => c,
                _ => match Client::connect(&site, signer).await {
                    Ok((c, t)) => {
                        let _ = tx.send(AgentEvent::Tools(Ok((Box::new(c.clone()), t))));
                        c
                    }
                    Err(e) => return AgentEvent::Reply(Err(e)),
                },
            };
            AgentEvent::Reply(
                agent::discover::discover_and_discuss(
                    &client,
                    &set,
                    &mut tracker,
                    metrics.as_deref(),
                    &llm_home,
                    &crawl_site,
                    max_per_run,
                    Some(&tx),
                )
                .await,
            )
        });
    }

    fn start_news_fetch(&mut self) {
        let site = self.agent.site.value().trim().to_string();
        let signer = match Signer::load(&self.cfg, self.agent.signing) {
            Ok(s) => s,
            Err(e) => return self.toast(format!("{e}"), ToastKind::Error),
        };
        let existing_client = self.agent.client.clone().filter(|c| c.url() == site);
        let existing_tools = self.agent.tools.clone();
        let mut set = self.agent.settings.clone();
        set.site = site.clone();
        set.network = self.agent.network;
        set.guardrails.auto_tip = true;
        let mut tracker = self.agent.tracker.clone();
        let metrics = self.agent.metrics.clone();
        self.agent.news_article = None;
        self.agent.news_scroll = 0;
        self.spawn_agent("loading news (auto-tip)...", |tx| async move {
            let (client, tools) = match existing_client {
                Some(c) if !existing_tools.is_empty() => (c, existing_tools),
                _ => match Client::connect(&site, signer).await {
                    Ok((c, t)) => {
                        let _ = tx.send(AgentEvent::Tools(Ok((Box::new(c.clone()), t.clone()))));
                        (c, t)
                    }
                    Err(e) => return AgentEvent::Reply(Err(e)),
                },
            };
            let tool_name = tools
                .iter()
                .find(|t| t.name == "front_page" || t.name == "latest")
                .map(|t| t.name.clone())
                .unwrap_or_else(|| "front_page".into());
            let Ok(call) = Call::new(&tool_name, "{}") else {
                return AgentEvent::Reply(Err("Invalid news tool call".into()));
            };
            match agent::call_autonomous(&client, &call, &set, &mut tracker, metrics.as_deref()).await {
                Ok((reply, Some(dec))) => {
                    let _ = tx.send(AgentEvent::Decision(dec));
                    AgentEvent::Reply(Ok(reply))
                }
                Ok((reply, None)) => AgentEvent::Reply(Ok(reply)),
                Err(e) => AgentEvent::Reply(Err(e)),
            }
        });
    }

    fn start_news_read(&mut self) {
        let Some(item) = self.agent.news_items.get(self.agent.news_selected).cloned() else {
            return;
        };
        self.agent.news_scroll = 0;
        let story_tool = self
            .agent
            .tools
            .iter()
            .find(|t| matches!(t.name.as_str(), "get_story" | "story" | "read_story" | "item" | "article"))
            .map(|t| t.name.clone());
        let (Some(client), Some(tool_name), Some(id)) = (self.agent.client.clone(), story_tool, item.id) else {
            self.agent.news_article = item.body.or(Some(item.title));
            return;
        };
        let args = serde_json::json!({ "id": id }).to_string();
        let Ok(call) = Call::new(&tool_name, &args) else {
            return;
        };
        let mut set = self.agent.settings.clone();
        set.site = client.url().to_string();
        set.network = self.agent.network;
        set.guardrails.auto_tip = true;
        let mut tracker = self.agent.tracker.clone();
        let metrics = self.agent.metrics.clone();
        self.spawn_agent("reading story (auto-tip)...", |tx| async move {
            match agent::call_autonomous(&client, &call, &set, &mut tracker, metrics.as_deref()).await {
                Ok((reply, Some(dec))) => {
                    let _ = tx.send(AgentEvent::Decision(dec));
                    AgentEvent::Reply(Ok(reply))
                }
                Ok((reply, None)) => AgentEvent::Reply(Ok(reply)),
                Err(e) => AgentEvent::Reply(Err(e)),
            }
        });
    }

    /// The connection to the site that an order is for: no other site sees its proof.
    fn agent_client_for(&mut self, order: &Order) -> Option<Client> {
        let client = self.agent.client.clone().filter(|c| c.url() == order.site);
        if client.is_none() {
            self.toast(format!("That payment is for {}. Go back to that site and press r first.", order.site), ToastKind::Warn);
        }
        client
    }

    fn start_agent_payment(&mut self, order: Order) {
        let (Some(client), Some(wallet)) = (self.agent_client_for(&order), self.agent.wallet.clone()) else { return };
        self.agent.paying = true;
        self.spawn_agent("your wallet is paying...", |tx| async move {
            AgentEvent::Reply(agent::pay_and_call(&client, order, &wallet, &tx).await)
        });
    }

    /// Make the paid call with its proof, the first time or again.
    fn send_agent_proof(&mut self, order: Order, proof: Proof) {
        self.agent.paid = Some((order.clone(), proof.clone()));
        let Some(client) = self.agent_client_for(&order) else { return };
        self.spawn_agent("calling again with the proof...", |_| async move {
            AgentEvent::Reply(client.call(&order.call, Some(&proof), order.quote.network).await)
        });
    }

    /// Sign the next calls, or not. Without a key or its address, ask for that first.
    fn set_agent_signing(&mut self, how: Signing) {
        if how != Signing::Off && !identity::exists(&self.cfg) {
            return self.toast("There is no agent key yet: press g to make one.", ToastKind::Warn);
        }
        if how != Signing::Off && identity::address(&self.cfg).is_none() {
            return self.ask_to_publish();
        }
        match Signer::load(&self.cfg, how) {
            Ok(signer) => {
                if let Some(c) = &mut self.agent.client {
                    c.sign(signer);
                }
                self.agent.signing = how;
                self.toast(format!("The next calls are {}.", how.words()), ToastKind::Info);
            }
            Err(e) => self.toast(format!("{e}"), ToastKind::Error),
        }
    }

    /// Show what would be published and where, and wait for a yes.
    fn ask_to_publish(&mut self) {
        match GitHub::new().and_then(|g| g.plan(&self.cfg)) {
            Ok(plan) => self.open_modal(Modal::Publish(plan)),
            Err(e) => self.toast(format!("{e}"), ToastKind::Error),
        }
    }

    fn start_publish(&mut self) {
        let cfg = self.cfg.clone();
        self.agent.reply = None;
        self.spawn_agent("asking GitHub...", |tx| async move {
            AgentEvent::Published(match GitHub::new() {
                Ok(g) => g.publish(&cfg, &tx).await,
                Err(e) => Err(e.to_string()),
            })
        });
    }

    fn make_agent_key(&mut self) {
        if identity::exists(&self.cfg) {
            return self.toast("There is a key already. To replace it: llm agent identity new", ToastKind::Info);
        }
        self.agent.error = None;
        match identity::create(&self.cfg) {
            Ok(_) => {
                self.toast("Made an agent key.", ToastKind::Ok);
                self.agent.reply = Some(Reply::note(format!("Press P to publish the public key to a GitHub gist, or do it yourself and press a.\n\n{}", identity::next_steps(&self.cfg))));
                self.ask_to_publish();
            }
            Err(e) => self.toast(format!("{e}"), ToastKind::Error),
        }
    }

    fn use_typed_preimage(&mut self) {
        let typed = self.agent.preimage.value().to_string();
        self.agent.preimage.clear();
        let Some(order) = self.agent.order().cloned() else { return };
        match order.proof(&typed) {
            Some(proof) => self.send_agent_proof(order, proof),
            None => self.toast("That is not the preimage of this invoice.", ToastKind::Error),
        }
    }

    fn handle_agent_event(&mut self, ev: AgentEvent) {
        match ev {
            AgentEvent::Status(s) => {
                self.agent.status = s;
                return;
            }
            AgentEvent::Paid(order, proof) => {
                self.agent.paying = false;
                self.agent.paid = Some((*order, proof));
                return;
            }
            AgentEvent::Decision(dec) => {
                self.agent.tracker.reload_day();
                self.agent.tracker.set_session_spent(dec.session_spent_sats);
                if let Some(bal) = dec.balance_after_sats {
                    self.agent.balance_sats = Some(bal);
                }
                self.agent.payment_log = self.agent.tracker.recent_audit(100);
                if dec.decision == "paid" {
                    self.toast(
                        format!("Paid {} ({}): {} sats", dec.kind, dec.protocol, dec.amount_sats),
                        ToastKind::Ok,
                    );
                } else {
                    self.toast(dec.summary_line(), ToastKind::Warn);
                }
                self.agent.last_decision = Some(dec);
                return;
            }
            AgentEvent::Tools(Ok((client, tools))) => {
                if self.agent.view == AgentView::Tools {
                    self.toast(format!("{} tools.", tools.len()), ToastKind::Ok);
                }
                self.agent.client = Some(*client);
                self.agent.tools = tools;
                self.agent.select(0);
                if matches!(self.agent.view, AgentView::News | AgentView::Payments) {
                    return;
                }
            }
            AgentEvent::LocalTools(Ok(tools)) => {
                self.toast(format!("{} mercari-mcp tools.", tools.len()), ToastKind::Ok);
                self.agent.client = None;
                self.agent.tools = tools;
                self.agent.select(0);
            }
            AgentEvent::LocalTools(Err(e)) => self.agent.error = Some(e),
            AgentEvent::Reply(Ok(reply)) => {
                // The site answered on the payment, whichever way: sending the proof again changes nothing.
                if reply.payment.is_some() {
                    self.agent.paid = None;
                }
                if self.agent.view == AgentView::News {
                    let parsed = agent::parse_news_items(&reply);
                    if !parsed.is_empty() {
                        self.agent.news_items = parsed;
                        self.agent.news_selected = 0;
                        self.agent.news_article = None;
                    } else {
                        self.agent.news_article = Some(reply.text.clone());
                    }
                }
                self.agent.reply = Some(reply);
            }
            AgentEvent::Code { code, page } => {
                self.agent.status = "waiting for you to approve it on GitHub (Esc stops)...".into();
                self.agent.reply = Some(Reply::note(format!("Open {page}\n\nand type this code:  {code}")));
                return;
            }
            AgentEvent::Published(Ok(words)) => {
                self.agent.reply = Some(Reply::note(words));
                self.set_agent_signing(Signing::On);
            }
            AgentEvent::Published(Err(e)) => {
                self.agent.reply = None;
                self.agent.error = Some(e);
            }
            AgentEvent::Tools(Err(e)) | AgentEvent::Reply(Err(e)) => self.agent.error = Some(e),
        }
        self.agent.running = false;
        self.agent.paying = false;
        self.agent_handle = None;
    }

    fn edit_agent_field(&mut self, field: AgentField) {
        self.agent.field = field;
        self.mode = InputMode::Editing;
    }

    fn handle_agent_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('J') | KeyCode::PageDown if self.agent.view == AgentView::News => {
                self.agent.news_scroll += 5;
            }
            KeyCode::Char('K') | KeyCode::PageUp if self.agent.view == AgentView::News => {
                self.agent.news_scroll = self.agent.news_scroll.saturating_sub(5);
            }
            KeyCode::Char('J') | KeyCode::PageDown | KeyCode::Down | KeyCode::Char('j')
                if self.agent.view == AgentView::Payments =>
            {
                self.agent.payment_scroll += 1;
            }
            KeyCode::Char('K') | KeyCode::PageUp | KeyCode::Up | KeyCode::Char('k')
                if self.agent.view == AgentView::Payments =>
            {
                self.agent.payment_scroll = self.agent.payment_scroll.saturating_sub(1);
            }
            KeyCode::Char('J') | KeyCode::PageDown => self.agent.scroll += 5,
            KeyCode::Char('K') | KeyCode::PageUp => self.agent.scroll = self.agent.scroll.saturating_sub(5),
            KeyCode::Char('Q') if self.agent.invoice().is_some() => self.agent.show_qr = true,
            KeyCode::Esc if self.agent.paying => self.toast("Your wallet is paying: this can't be stopped here.", ToastKind::Warn),
            KeyCode::Esc if self.agent.running => {
                if let Some(h) = self.agent_handle.take() {
                    h.abort();
                }
                self.agent.running = false;
                self.toast("Stopped.", ToastKind::Info);
            }
            _ if self.agent.running => self.toast("Still working. Esc stops it.", ToastKind::Info),
            KeyCode::Char('w') => {
                self.agent.view = match self.agent.view {
                    AgentView::Tools => AgentView::News,
                    AgentView::News => AgentView::Payments,
                    AgentView::Payments => AgentView::Tools,
                };
                if self.agent.view == AgentView::News && self.agent.news_items.is_empty() {
                    self.start_news_fetch();
                } else if self.agent.view == AgentView::Payments {
                    self.agent.payment_log = self.agent.tracker.recent_audit(100);
                    self.agent.payment_scroll = 0;
                }
            }
            KeyCode::Char('L') => {
                if self.agent.view == AgentView::Payments {
                    self.agent.view = AgentView::Tools;
                } else {
                    self.agent.view = AgentView::Payments;
                    self.agent.payment_log = self.agent.tracker.recent_audit(100);
                    self.agent.payment_scroll = 0;
                }
            }
            KeyCode::Char('d') => self.start_agent_discover(),
            KeyCode::Char('D') => self.edit_agent_field(AgentField::DiscoverSite),
            KeyCode::Char('[') => {
                self.agent.discover_max = self.agent.discover_max.saturating_sub(1).max(1);
                self.toast(format!("Discover max per run: {}", self.agent.discover_max), ToastKind::Info);
            }
            KeyCode::Char(']') => {
                self.agent.discover_max = (self.agent.discover_max + 1).min(10);
                self.toast(format!("Discover max per run: {}", self.agent.discover_max), ToastKind::Info);
            }
            KeyCode::Char('r') if self.agent.view == AgentView::News => self.start_news_fetch(),
            KeyCode::Char('r') if self.agent.view == AgentView::Payments => {
                self.agent.payment_log = self.agent.tracker.recent_audit(100);
                self.agent.payment_scroll = 0;
                self.toast("Payment log reloaded.", ToastKind::Info);
            }
            KeyCode::Down | KeyCode::Char('j') if self.agent.view == AgentView::News => {
                if !self.agent.news_items.is_empty() {
                    self.agent.news_selected = (self.agent.news_selected + 1).min(self.agent.news_items.len() - 1);
                    self.agent.news_scroll = 0;
                }
            }
            KeyCode::Up | KeyCode::Char('k') if self.agent.view == AgentView::News => {
                self.agent.news_selected = self.agent.news_selected.saturating_sub(1);
                self.agent.news_scroll = 0;
            }
            KeyCode::Enter if self.agent.view == AgentView::News => self.start_news_read(),
            KeyCode::Char('r') => self.start_agent_connect(),
            KeyCode::Char('u') => self.edit_agent_field(AgentField::Site),
            KeyCode::Char('e') => self.edit_agent_field(AgentField::Args),
            KeyCode::Char('s') => self.set_agent_signing(self.agent.signing.next()),
            KeyCode::Char('g') => self.make_agent_key(),
            KeyCode::Char('x') => match identity::disable(&self.cfg) {
                Ok(()) => {
                    self.agent.identity_status = identity::status(&self.cfg);
                    self.set_agent_signing(Signing::Off);
                    self.toast("Agent identity disabled (anonymous).", ToastKind::Info);
                }
                Err(e) => self.toast(format!("{e}"), ToastKind::Error),
            },
            KeyCode::Char('P') => self.ask_to_publish(),
            KeyCode::Char('a') => {
                self.agent.address.set_value(identity::address(&self.cfg).unwrap_or_default());
                self.edit_agent_field(AgentField::Address);
            }
            KeyCode::Char('n') => {
                self.agent.network = match self.agent.network {
                    Network::Testnet3 => Network::Mainnet,
                    Network::Mainnet => Network::Testnet3,
                };
                // Terms were read for the other network.
                self.agent.reply = None;
                self.toast(format!("Payments use {}.", agent::money(self.agent.network)), ToastKind::Warn);
            }
            KeyCode::Down | KeyCode::Char('j') => self.agent.select(self.agent.selected + 1),
            KeyCode::Home => self.agent.select(0),
            KeyCode::End => self.agent.select(self.agent.tools.len().saturating_sub(1)),
            KeyCode::Up | KeyCode::Char('k') => self.agent.select(self.agent.selected.saturating_sub(1)),
            KeyCode::Enter | KeyCode::Char('c') => self.start_agent_call(),
            KeyCode::Char('i') if self.agent.order().is_some() => self.edit_agent_field(AgentField::Preimage),
            KeyCode::Char('p') => {
                if let Some((order, proof)) = self.agent.paid.clone() {
                    self.send_agent_proof(order, proof);
                } else if let Some(order) = self.agent.order().cloned() {
                    if self.agent.wallet.is_some() {
                        self.open_modal(Modal::Pay(Box::new(order)));
                    } else {
                        self.toast("Set LLM_PAY_COMMAND to pay from here, or use Q and i.", ToastKind::Warn);
                    }
                } else {
                    self.toast("Nothing to pay: call a paid tool first.", ToastKind::Info);
                }
            }
            _ => {}
        }
    }

    pub fn open_model_picker(&mut self, target: ModelPickerTarget) {
        let mut options: Vec<String> = self
            .models
            .installed
            .iter()
            .map(|m| m.id.clone())
            .collect();
        if options.is_empty() {
            options.push(self.cfg.default_model());
        }
        if matches!(target, ModelPickerTarget::EvalJudge) {
            options.insert(0, "(self)".into());
        } else if matches!(
            target,
            ModelPickerTarget::AnalyzeModel
                | ModelPickerTarget::OcrModel
                | ModelPickerTarget::HfAdvisorModel
        ) {
            options.insert(0, "(auto/default)".into());
        }
        self.open_modal(Modal::ModelPicker {
            target,
            options,
            selected: 0,
        });
    }

    pub fn handle_event(&mut self, ev: AppEvent) {
        match ev {
            AppEvent::Key(key) => {
                if key.kind == KeyEventKind::Press {
                    self.handle_key(key);
                }
            }
            AppEvent::Mouse(mouse) => {
                self.handle_mouse(mouse);
            }
            AppEvent::Resize => {}
            AppEvent::Tick => {
                self.tick_count = self.tick_count.wrapping_add(1);
                if let Some(ref t) = self.toast {
                    if Instant::now() >= t.expires_at {
                        self.toast = None;
                    }
                }
                // Check if managed child exited unexpectedly
                if let Some(ref mut child) = self.server_child {
                    if let Ok(Some(st)) = child.try_wait() {
                        let code = st.code();
                        self.server_child = None;
                        self.dashboard.server_owned = false;
                        self.dashboard
                            .push_log(format!("llama-swap exited (code: {code:?})"));
                        self.toast(format!("llama-swap exited ({code:?})"), ToastKind::Warn);
                        self.spawn_status_refresh();
                    }
                }
            }
            AppEvent::RefreshTick => {
                self.spawn_status_refresh();
                if self.logs.sub_view == LogsSubView::Errors && self.logs.errors_watch {
                    self.spawn_errors_refresh();
                }
                if self.logs.sub_view == LogsSubView::History && self.logs.show_follow {
                    self.spawn_conversations_refresh();
                }
            }
            AppEvent::StatusUpdated(s) => {
                self.dashboard.status = Some(s);
            }
            AppEvent::MonitorUpdated(m) => {
                self.dashboard.monitor = Some(m);
            }
            AppEvent::ServerOutput(line) => {
                self.dashboard.push_log(line);
            }
            AppEvent::InstallProgress(pm) => match pm {
                ProgressMsg::Log(l) => self.dashboard.push_log(l),
                ProgressMsg::Warn(w) => self.dashboard.push_log(format!("WARN: {w}")),
                ProgressMsg::Download {
                    file,
                    done_bytes,
                    total_bytes,
                    pct,
                    retry,
                } => {
                    self.dashboard.install_progress = Some(DownloadProgress {
                        file,
                        done_bytes,
                        total_bytes,
                        pct,
                        retry,
                    });
                }
            },
            AppEvent::InstallDone(res) => {
                self.dashboard.install_running = false;
                self.dashboard.install_progress = None;
                self.install_handle = None;
                match res {
                    Ok(msg) if msg == "__start_after_update__" => {
                        self.spawn_llama_swap_child();
                    }
                    Ok(msg) => {
                        self.dashboard.push_log(msg.clone());
                        self.toast(msg, ToastKind::Ok);
                        self.spawn_status_refresh();
                        self.spawn_models_refresh(false);
                    }
                    Err(e) => {
                        self.dashboard.push_log(format!("ERR: {e}"));
                        self.toast(format!("Install error: {e}"), ToastKind::Error);
                    }
                }
            }
            AppEvent::DiagLoaded(res) => {
                if let Some(Modal::DiagView {
                    loading,
                    releases,
                    error,
                    ..
                }) = self.modal.as_mut()
                {
                    *loading = false;
                    match res {
                        Ok(r) => *releases = r,
                        Err(e) => *error = Some(e),
                    }
                }
            }
            AppEvent::InstalledModelsLoaded { rows, avail_ram_gb } => {
                self.models.avail_ram_gb = avail_ram_gb;
                match rows {
                    Ok(r) => {
                        if !r.is_empty() && self.chat.model.is_empty() {
                            self.chat.model = r[0].id.clone();
                        }
                        self.models.installed = r;
                    }
                    Err(e) => self.toast(format!("Models error: {e}"), ToastKind::Error),
                }
            }
            AppEvent::ModelJobProgress(pm) => match pm {
                ProgressMsg::Log(l) => self.models.job_status = l,
                ProgressMsg::Warn(w) => {
                    self.models.job_status = w.clone();
                    self.toast(w, ToastKind::Warn);
                }
                ProgressMsg::Download {
                    file,
                    done_bytes,
                    total_bytes,
                    pct,
                    retry,
                } => {
                    self.models.job_progress = Some(DownloadProgress {
                        file,
                        done_bytes,
                        total_bytes,
                        pct,
                        retry,
                    });
                }
            },
            AppEvent::ModelJobDone(res) => {
                self.models.job_running = false;
                self.models.job_progress = None;
                self.model_job_handle = None;
                match res {
                    Ok(msg) => {
                        self.models.job_status = msg.clone();
                        self.toast(msg, ToastKind::Ok);
                        self.spawn_models_refresh(false);
                        self.spawn_status_refresh();
                    }
                    Err(e) => {
                        self.models.job_status = format!("Error: {e}");
                        self.toast(format!("Download error: {e}"), ToastKind::Error);
                    }
                }
            }
            AppEvent::CleanupLoaded(report) => {
                self.models.cleanup = Some(report);
            }
            AppEvent::HfSearchLoaded(res) => {
                self.models.hf_searching = false;
                match res {
                    Ok(repos) => {
                        self.models.hf_repos = repos;
                        self.models.sort_hf_repos();
                        self.models.hf_repo_sel = 0;
                        self.models.hf_focus_files = false;
                        if self.models.hf_repos.is_empty() {
                            self.models.hf_error = Some("No GGUF repos found.".into());
                        }
                    }
                    Err(e) => self.models.hf_error = Some(e),
                }
            }
            AppEvent::HfSearchAiLoaded(res) => {
                self.models.hf_searching = false;
                match res {
                    Ok(search_res) => {
                        self.models.hf_repos = search_res.repos;
                        self.models.sort_hf_repos();
                        self.models.hf_ai_queries = search_res.queries;
                        self.models.hf_repo_sel = 0;
                        self.models.hf_focus_files = false;
                        if self.models.hf_repos.is_empty() {
                            self.models.hf_error = Some("No GGUF repos found.".into());
                        }
                        if let Some(n) = search_res.note {
                            self.models.hf_ai_running = false;
                            self.models.hf_ai_status.clear();
                            self.models.hf_ai_error = Some(n);
                        } else if search_res.used_ai && !self.models.hf_repos.is_empty() {
                            self.start_hf_ai_recommend_repos();
                        } else {
                            self.models.hf_ai_running = false;
                            self.models.hf_ai_status.clear();
                        }
                    }
                    Err(e) => {
                        self.models.hf_ai_running = false;
                        self.models.hf_ai_status.clear();
                        self.models.hf_error = Some(e);
                    }
                }
            }
            AppEvent::HfFilesLoaded(res) => {
                self.models.hf_searching = false;
                match res {
                    Ok(files) => {
                        self.models.hf_files = Some(files);
                        self.models.hf_file_sel = 0;
                        self.models.hf_focus_files = true;
                        self.models.hf_ai_picked_file = None;
                        if self.models.hf_ai_enabled {
                            self.start_hf_ai_recommend_file();
                        }
                    }
                    Err(e) => self.models.hf_error = Some(e),
                }
            }
            AppEvent::HfAdvisor(ev) => match ev {
                HfAdvisorEvent::Status(s) => self.models.hf_ai_status = s,
                HfAdvisorEvent::Delta(d) => self.models.hf_ai_answer.push_str(&d),
                HfAdvisorEvent::Done {
                    picked_repo,
                    picked_file,
                } => {
                    self.models.hf_ai_running = false;
                    self.models.hf_ai_status.clear();
                    if let Some(r) = picked_repo {
                        self.models.hf_ai_picked_repo = Some(r);
                    }
                    if let Some(f) = picked_file {
                        self.models.hf_ai_picked_file = Some(f);
                    }
                }
                HfAdvisorEvent::Error(e) => {
                    self.models.hf_ai_running = false;
                    self.models.hf_ai_status.clear();
                    self.models.hf_ai_error = Some(e);
                }
            },
            AppEvent::ChatStream(se) => match se {
                StreamEvent::Status(s) => self.chat.stream_status = s,
                StreamEvent::PromptProgress {
                    processed,
                    total,
                    cache,
                    rate_tps,
                } => {
                    self.chat.stream_status = format!(
                        "reading {processed}/{total} ({rate_tps:.0} tok/s, {cache} cached)"
                    );
                }
                StreamEvent::ReasoningDelta(d) => self.chat.live_reasoning.push_str(&d),
                StreamEvent::ContentDelta(d) => self.chat.live_answer.push_str(&d),
                StreamEvent::Timings {
                    predicted_n,
                    predicted_per_second,
                    cache_n,
                    prompt_n,
                    n_ctx,
                } => {
                    self.chat.live_tokens = predicted_n;
                    self.chat.live_tps = predicted_per_second;
                    self.chat.live_ctx_used = cache_n + prompt_n + predicted_n;
                    self.chat.live_ctx_total = n_ctx;
                }
            },
            AppEvent::ChatDone(res) => {
                self.chat.streaming = false;
                self.chat.active_turn_id = None;
                self.chat_handle = None;
                let live_r = std::mem::take(&mut self.chat.live_reasoning);
                let live_a = std::mem::take(&mut self.chat.live_answer);
                match res {
                    Ok((ans, reasoning, stats)) => {
                        if !reasoning.is_empty() {
                            self.chat.history.push(ChatMessage {
                                role: ChatRole::Reasoning,
                                content: reasoning,
                            });
                        }
                        self.chat.history.push(ChatMessage {
                            role: ChatRole::Assistant,
                            content: ans.clone(),
                        });
                        append_chat_history_markdown(
                            &self.cfg.llm_home,
                            &mut self.chat.chat_log_path,
                            &stats.model,
                            &ans,
                        );
                        self.chat
                            .api_messages
                            .push(json!({"role": "assistant", "content": ans}));
                        self.chat.last_stats = Some(stats);
                        save_chat_session(&self.cfg.llm_home, &self.chat);
                    }
                    Err(e) => {
                        if !live_r.is_empty() {
                            self.chat.history.push(ChatMessage {
                                role: ChatRole::Reasoning,
                                content: live_r,
                            });
                        }
                        if !live_a.is_empty() {
                            self.chat.history.push(ChatMessage {
                                role: ChatRole::Assistant,
                                content: live_a,
                            });
                        }
                        self.chat.history.push(ChatMessage {
                            role: ChatRole::Error,
                            content: e,
                        });
                        self.chat.api_messages.pop();
                    }
                }
            }
            AppEvent::MercariResults(cards) => {
                self.chat.mercari_cards =
                    cards.into_iter().map(MercariCardPreview::from_card).collect();
                self.chat.mercari_sel = 0;
                self.chat.show_mercari_overview = !self.chat.mercari_cards.is_empty();
            }
            AppEvent::MercariImagesRefetched(imgs) => {
                self.chat.apply_mercari_images(imgs);
            }
            AppEvent::VideoMakerError(err) => {
                self.toast(err, ToastKind::Warn);
            }
            AppEvent::WatchItem(entry) => {
                if self.logs.watch_entries.len() >= 500 {
                    self.logs.watch_entries.remove(0);
                    if self.logs.watch_selected > 0 {
                        self.logs.watch_selected -= 1;
                    }
                }
                self.logs.watch_entries.push(entry);
                if !self.logs.watch_paused {
                    self.logs.watch_selected = self.logs.watch_entries.len().saturating_sub(1);
                }
            }
            AppEvent::ErrorsLoaded(res) => match res {
                Ok(errs) => {
                    self.logs.errors = errs;
                    self.logs.errors_msg = None;
                }
                Err(e) => {
                    self.logs.errors_msg = Some(e);
                }
            },
            AppEvent::ConversationsLoaded(res) => match res {
                Ok(rows) => {
                    let prev_len = self.logs.conversations.len();
                    self.logs.conv_error = None;
                    self.logs.conversations = rows;
                    if self.logs.show_follow && self.logs.conversations.len() > prev_len {
                        self.logs.conv_selected = self.logs.conversations.len().saturating_sub(1);
                        if let Some(last) = self.logs.conversations.last() {
                            self.spawn_conversation_detail(last.raw.clone());
                        }
                    } else if self.logs.conv_detail.is_none() {
                        if let Some(last) = self.logs.conversations.last() {
                            self.logs.conv_selected = self.logs.conversations.len() - 1;
                            self.spawn_conversation_detail(last.raw.clone());
                        }
                    }
                }
                Err(e) => {
                    self.logs.conv_error = Some(e);
                }
            },
            AppEvent::ConversationDetailLoaded(detail) => {
                self.logs.conv_detail = Some(detail);
                self.logs.detail_scroll = 0;
            }
            AppEvent::Analyze(ev) => match ev {
                AnalyzeEvent::Notice(n) => self.analyze_ocr.a_status = n,
                AnalyzeEvent::Stream(se) => match se {
                    StreamEvent::Status(s) => self.analyze_ocr.a_status = s,
                    StreamEvent::PromptProgress { processed, total, .. } => {
                        self.analyze_ocr.a_status = format!("reading {processed}/{total}");
                    }
                    StreamEvent::ReasoningDelta(d) => self.analyze_ocr.a_reasoning.push_str(&d),
                    StreamEvent::ContentDelta(d) => self.analyze_ocr.a_output.push_str(&d),
                    StreamEvent::Timings { predicted_n, predicted_per_second, .. } => {
                        self.analyze_ocr.a_status =
                            format!("{predicted_n} tok @ {predicted_per_second:.1} tok/s");
                    }
                },
                AnalyzeEvent::Done { stats, saved_path } => {
                    self.analyze_ocr.a_summary = format_summary_plain(&stats, false);
                    self.analyze_ocr.a_saved_path = Some(saved_path.display().to_string());
                }
            },
            AppEvent::AnalyzeFinished(res) => {
                self.analyze_ocr.a_running = false;
                self.analyze_handle = None;
                match res {
                    Ok(()) => self.toast("Analysis complete.", ToastKind::Ok),
                    Err(e) => {
                        self.analyze_ocr.a_error = Some(e.clone());
                        self.toast(format!("Analyze error: {e}"), ToastKind::Error);
                    }
                }
            }
            AppEvent::Ocr(ev) => match ev {
                OcrEvent::Notice(n) => self.analyze_ocr.o_status = n,
                OcrEvent::ColumnStart { index, total } => {
                    if total > 1 {
                        self.analyze_ocr
                            .o_output
                            .push_str(&format!("\n% --- column {index} ---\n"));
                    }
                }
                OcrEvent::Stream(se) => match se {
                    StreamEvent::Status(s) => self.analyze_ocr.o_status = s,
                    StreamEvent::ContentDelta(d) => self.analyze_ocr.o_output.push_str(&d),
                    StreamEvent::Timings { predicted_n, predicted_per_second, .. } => {
                        self.analyze_ocr.o_status =
                            format!("{predicted_n} tok @ {predicted_per_second:.1} tok/s");
                    }
                    _ => {}
                },
                OcrEvent::ColumnDone { stats, .. } => {
                    self.analyze_ocr
                        .o_output
                        .push_str(&format!("\n{}\n", format_summary_plain(&stats, true)));
                }
                OcrEvent::Done {
                    stuck, saved_path, ..
                } => {
                    self.analyze_ocr.o_stuck = stuck;
                    self.analyze_ocr.o_saved_path = saved_path;
                }
            },
            AppEvent::OcrFinished(res) => {
                self.analyze_ocr.o_running = false;
                self.ocr_handle = None;
                match res {
                    Ok(()) => self.toast("OCR complete.", ToastKind::Ok),
                    Err(e) => {
                        self.analyze_ocr.o_error = Some(e.clone());
                        self.toast(format!("OCR error: {e}"), ToastKind::Error);
                    }
                }
            }
            AppEvent::Bench(ev) => match ev {
                BenchEvent::Status(s) => self.bench_eval.bench_status = s,
                BenchEvent::RunDone(r) => self.bench_eval.bench_results.push(r),
            },
            AppEvent::BenchFinished(res) => {
                self.bench_eval.bench_running = false;
                self.bench_handle = None;
                match res {
                    Ok(()) => self.toast("Benchmark complete.", ToastKind::Ok),
                    Err(e) => {
                        self.bench_eval.bench_error = Some(e.clone());
                        self.toast(format!("Bench error: {e}"), ToastKind::Error);
                    }
                }
            }
            AppEvent::Eval(ev) => match ev {
                EvalEvent::Started {
                    total, report_path, ..
                } => {
                    self.bench_eval.eval_total = total;
                    self.bench_eval.eval_report_path = Some(report_path.display().to_string());
                }
                EvalEvent::Status(s) => self.bench_eval.eval_status = s,
                EvalEvent::ItemDone {
                    index,
                    total,
                    row,
                    summary,
                } => {
                    self.bench_eval.eval_done = index;
                    self.bench_eval.eval_total = total;
                    self.bench_eval.eval_items.push(row);
                    self.bench_eval.eval_summary = summary;
                }
                EvalEvent::StepPause {
                    index,
                    total,
                    name,
                    output_preview,
                    test_log,
                } => {
                    self.bench_eval.eval_step_pause = Some(StepPauseState {
                        index,
                        total,
                        name,
                        output_preview,
                        test_log,
                    });
                }
                EvalEvent::BackTranslationStart { count } => {
                    self.bench_eval.eval_status = format!("back-translating {count} items...");
                }
                EvalEvent::BackTranslationUpdate {
                    done,
                    total,
                    model,
                    name,
                    score,
                    summary,
                } => {
                    let sc = score.map(|s| format!("{s:.1}")).unwrap_or_else(|| "err".into());
                    self.bench_eval.eval_status = format!("back-tr [{done}/{total}] {model} {name}: {sc}");
                    self.bench_eval.eval_summary = summary;
                }
                EvalEvent::Finished {
                    report_path,
                    summary,
                    cancelled,
                    ..
                } => {
                    self.bench_eval.eval_summary = summary;
                    self.bench_eval.eval_report_path = Some(report_path.display().to_string());
                    self.bench_eval.eval_step_pause = None;
                    let msg = if cancelled {
                        format!("Eval stopped; report written: {}", report_path.display())
                    } else {
                        format!("Eval done; report: {}", report_path.display())
                    };
                    self.toast(msg, if cancelled { ToastKind::Warn } else { ToastKind::Ok });
                }
            },
            AppEvent::HfDeviceCode { code, uri } => {
                self.settings.hf_code = Some((code, uri));
            }
            AppEvent::HfAuthDone(res) => {
                self.settings.hf_connecting = false;
                self.settings.hf_code = None;
                match res {
                    Ok(msg) => {
                        self.settings.last_message = Some(msg.clone());
                        self.toast(msg, ToastKind::Ok);
                    }
                    Err(e) => {
                        self.settings.last_message = Some(e.clone());
                        self.toast(e, ToastKind::Error);
                    }
                }
            }
            AppEvent::Agent(ev) => self.handle_agent_event(ev),
            AppEvent::EvalFinished(res) => {
                self.bench_eval.eval_running = false;
                self.bench_eval.eval_step_pause = None;
                self.eval_cancel_tx = None;
                self.eval_step_tx = None;
                self.eval_handle = None;
                if let Err(e) = res {
                    self.bench_eval.eval_error = Some(e.clone());
                    self.toast(format!("Eval error: {e}"), ToastKind::Error);
                }
            }
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        // Ctrl+C always triggers immediate clean shutdown
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.should_quit = true;
            return;
        }

        match self.mode {
            InputMode::Modal => self.handle_modal_key(key),
            InputMode::Editing => self.handle_editing_key(key),
            InputMode::Normal => self.handle_normal_key(key),
        }
    }

    fn handle_modal_key(&mut self, key: KeyEvent) {
        let Some(modal) = self.modal.take() else {
            self.mode = InputMode::Normal;
            return;
        };
        match modal {
            Modal::Publish(plan) => match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    self.mode = InputMode::Normal;
                    self.start_publish();
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => self.mode = InputMode::Normal,
                _ => self.modal = Some(Modal::Publish(plan)),
            },
            Modal::MercariZoom { cards, mut selected } => match key.code {
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('z') => {
                    self.mode = InputMode::Normal;
                }
                KeyCode::Left | KeyCode::Char('h') => {
                    if !cards.is_empty() {
                        selected = if selected == 0 { cards.len() - 1 } else { selected - 1 };
                        self.chat.mercari_sel = selected;
                    }
                    self.modal = Some(Modal::MercariZoom { cards, selected });
                }
                KeyCode::Right | KeyCode::Char('l') => {
                    if !cards.is_empty() {
                        selected = (selected + 1) % cards.len();
                        self.chat.mercari_sel = selected;
                    }
                    self.modal = Some(Modal::MercariZoom { cards, selected });
                }
                KeyCode::Char('o') | KeyCode::Enter => {
                    if let Some(card) = cards.get(selected) {
                        let url = card.url.clone();
                        self.launch_browser(&url);
                    }
                    self.modal = Some(Modal::MercariZoom { cards, selected });
                }
                KeyCode::Char('p') => {
                    if let Some(card) = cards.get(selected) {
                        self.open_mercari_picture(card);
                    }
                    self.modal = Some(Modal::MercariZoom { cards, selected });
                }
                KeyCode::Char('c') => {
                    if let Some(card) = cards.get(selected) {
                        self.copy_to_clipboard(&card.url);
                    }
                    self.modal = Some(Modal::MercariZoom { cards, selected });
                }
                _ => self.modal = Some(Modal::MercariZoom { cards, selected }),
            },
            Modal::ChatHistory { sessions, mut selected } => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => self.mode = InputMode::Normal,
                KeyCode::Down | KeyCode::Char('j') => {
                    if !sessions.is_empty() {
                        selected = (selected + 1) % sessions.len();
                    }
                    self.modal = Some(Modal::ChatHistory { sessions, selected });
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    if !sessions.is_empty() {
                        selected = if selected == 0 { sessions.len() - 1 } else { selected - 1 };
                    }
                    self.modal = Some(Modal::ChatHistory { sessions, selected });
                }
                KeyCode::Enter => {
                    self.mode = InputMode::Normal;
                    if let Some(s) = sessions.get(selected).cloned() {
                        self.restore_chat_session(s);
                        self.toast("Restored conversation history.", ToastKind::Ok);
                    }
                }
                _ => self.modal = Some(Modal::ChatHistory { sessions, selected }),
            },
            Modal::BrowserEdit { mut input, error: _ } => match key.code {
                KeyCode::Esc => self.mode = InputMode::Normal,
                KeyCode::Enter => {
                    let val = input.value().trim().to_string();
                    match self.cfg.set_browser_cmd(&val) {
                        Ok(()) => {
                            self.mode = InputMode::Normal;
                            let saved = self.cfg.browser_cmd();
                            self.settings.last_message =
                                Some(format!("Browser saved to settings.json: {saved}"));
                            self.toast(format!("Browser: {saved}"), ToastKind::Ok);
                        }
                        Err(e) => {
                            self.modal = Some(Modal::BrowserEdit {
                                input,
                                error: Some(e.to_string()),
                            });
                        }
                    }
                }
                KeyCode::Backspace => {
                    input.backspace();
                    self.modal = Some(Modal::BrowserEdit { input, error: None });
                }
                KeyCode::Delete => {
                    input.delete();
                    self.modal = Some(Modal::BrowserEdit { input, error: None });
                }
                KeyCode::Left => {
                    input.move_left();
                    self.modal = Some(Modal::BrowserEdit { input, error: None });
                }
                KeyCode::Right => {
                    input.move_right();
                    self.modal = Some(Modal::BrowserEdit { input, error: None });
                }
                KeyCode::Home => {
                    input.home();
                    self.modal = Some(Modal::BrowserEdit { input, error: None });
                }
                KeyCode::End => {
                    input.end();
                    self.modal = Some(Modal::BrowserEdit { input, error: None });
                }
                KeyCode::Char(c) => {
                    input.insert_char(c);
                    self.modal = Some(Modal::BrowserEdit { input, error: None });
                }
                _ => self.modal = Some(Modal::BrowserEdit { input, error: None }),
            },
            Modal::Pay(order) => match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    self.mode = InputMode::Normal;
                    self.start_agent_payment(*order);
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => self.mode = InputMode::Normal,
                _ => self.modal = Some(Modal::Pay(order)),
            },
            Modal::Help => {
                if matches!(key.code, KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q') | KeyCode::Enter) {
                    self.mode = InputMode::Normal;
                } else {
                    self.modal = Some(Modal::Help);
                }
            }
            Modal::Confirm {
                title,
                message,
                action,
                alt_label,
                alt_action,
            } => match key.code {
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                    self.mode = InputMode::Normal;
                }
                KeyCode::Char('a') | KeyCode::Char('A') => {
                    self.mode = InputMode::Normal;
                    if let Some(act) = alt_action {
                        self.execute_gpu_action(act);
                    }
                }
                KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
                    self.mode = InputMode::Normal;
                    match action {
                        ConfirmAction::QuitApp => self.should_quit = true,
                        ConfirmAction::SuspendForGpuOn(act) => {
                            self.suspend_request = Some(act);
                        }
                        ConfirmAction::KeyOff => match config::apply_key_action(&self.cfg, "off") {
                            Ok(r) => {
                                self.settings.last_message = Some(r.message.clone());
                                self.toast(r.message, ToastKind::Warn);
                                self.spawn_status_refresh();
                            }
                            Err(e) => self.toast(format!("{e}"), ToastKind::Error),
                        },
                        ConfirmAction::KeyNew => match config::apply_key_action(&self.cfg, "new") {
                            Ok(r) => {
                                self.settings.last_message = Some(r.message.clone());
                                self.toast("API key rotated.", ToastKind::Ok);
                                self.spawn_status_refresh();
                            }
                            Err(e) => self.toast(format!("{e}"), ToastKind::Error),
                        },
                    }
                }
                _ => {
                    self.modal = Some(Modal::Confirm {
                        title,
                        message,
                        action,
                        alt_label,
                        alt_action,
                    });
                }
            },
            Modal::CtxEdit {
                model_id,
                mut input,
                error: _,
            } => match key.code {
                KeyCode::Esc => {
                    self.mode = InputMode::Normal;
                }
                KeyCode::Enter => {
                    let s = input.value().trim().to_string();
                    let parsed = if s == "default" {
                        Ok(None)
                    } else if let Ok(n) = s.parse::<u64>() {
                        if n >= 2048 {
                            Ok(Some(n))
                        } else {
                            Err("Must be >= 2048 or 'default'.".to_string())
                        }
                    } else {
                        Err("Enter an integer >= 2048 or 'default'.".to_string())
                    };
                    match parsed {
                        Ok(sz) => match config::set_ctx(&self.cfg, &model_id, sz) {
                            Ok(applied) => {
                                self.mode = InputMode::Normal;
                                self.toast(
                                    format!("{model_id}: context {applied}. Restart server to apply."),
                                    ToastKind::Ok,
                                );
                                self.spawn_models_refresh(false);
                            }
                            Err(e) => {
                                self.modal = Some(Modal::CtxEdit {
                                    model_id,
                                    input,
                                    error: Some(e.to_string()),
                                });
                            }
                        },
                        Err(e) => {
                            self.modal = Some(Modal::CtxEdit {
                                model_id,
                                input,
                                error: Some(e),
                            });
                        }
                    }
                }
                KeyCode::Backspace => {
                    input.backspace();
                    self.modal = Some(Modal::CtxEdit { model_id, input, error: None });
                }
                KeyCode::Delete => {
                    input.delete();
                    self.modal = Some(Modal::CtxEdit { model_id, input, error: None });
                }
                KeyCode::Left => {
                    input.move_left();
                    self.modal = Some(Modal::CtxEdit { model_id, input, error: None });
                }
                KeyCode::Right => {
                    input.move_right();
                    self.modal = Some(Modal::CtxEdit { model_id, input, error: None });
                }
                KeyCode::Char(c) => {
                    input.insert_char(c);
                    self.modal = Some(Modal::CtxEdit { model_id, input, error: None });
                }
                _ => {
                    self.modal = Some(Modal::CtxEdit { model_id, input, error: None });
                }
            },
            Modal::DiagView {
                loading,
                releases,
                error,
                mut scroll,
            } => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => self.mode = InputMode::Normal,
                KeyCode::Down | KeyCode::Char('j') => {
                    scroll = scroll.saturating_add(1);
                    self.modal = Some(Modal::DiagView { loading, releases, error, scroll });
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    scroll = scroll.saturating_sub(1);
                    self.modal = Some(Modal::DiagView { loading, releases, error, scroll });
                }
                _ => {
                    self.modal = Some(Modal::DiagView { loading, releases, error, scroll });
                }
            },
            Modal::ModelPicker {
                target,
                options,
                mut selected,
            } => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => self.mode = InputMode::Normal,
                KeyCode::Down | KeyCode::Char('j') => {
                    if !options.is_empty() {
                        selected = (selected + 1) % options.len();
                    }
                    self.modal = Some(Modal::ModelPicker { target, options, selected });
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    if !options.is_empty() {
                        selected = if selected == 0 { options.len() - 1 } else { selected - 1 };
                    }
                    self.modal = Some(Modal::ModelPicker { target, options, selected });
                }
                KeyCode::Enter => {
                    self.mode = InputMode::Normal;
                    if let Some(choice) = options.get(selected) {
                        match target {
                            ModelPickerTarget::ChatModel => {
                                self.chat.model = choice.clone();
                                self.toast(format!("Chat model: {choice}"), ToastKind::Info);
                            }
                            ModelPickerTarget::AnalyzeModel => {
                                let v = if choice.starts_with('(') { "" } else { choice.as_str() };
                                self.analyze_ocr.a_model.set_value(v);
                            }
                            ModelPickerTarget::OcrModel => {
                                let v = if choice.starts_with('(') { "" } else { choice.as_str() };
                                self.analyze_ocr.o_model.set_value(v);
                            }
                            ModelPickerTarget::BenchModel => {
                                self.bench_eval.bench_model = choice.clone();
                            }
                            ModelPickerTarget::EvalJudge => {
                                self.bench_eval.eval_judge = if choice.starts_with('(') {
                                    None
                                } else {
                                    Some(choice.clone())
                                };
                            }
                            ModelPickerTarget::HfAdvisorModel => {
                                self.models.hf_ai_model = if choice.starts_with('(') {
                                    None
                                } else {
                                    Some(choice.clone())
                                };
                                let label = self.hf_advisor_model();
                                self.toast(format!("HF AI advisor model: {label}"), ToastKind::Info);
                            }
                        }
                    }
                }
                _ => {
                    self.modal = Some(Modal::ModelPicker { target, options, selected });
                }
            },
            Modal::RenameCommands { commands, mut scroll } => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => self.mode = InputMode::Normal,
                KeyCode::Down | KeyCode::Char('j') => {
                    scroll = scroll.saturating_add(1);
                    self.modal = Some(Modal::RenameCommands { commands, scroll });
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    scroll = scroll.saturating_sub(1);
                    self.modal = Some(Modal::RenameCommands { commands, scroll });
                }
                _ => {
                    self.modal = Some(Modal::RenameCommands { commands, scroll });
                }
            },
        }
    }

    fn handle_editing_key(&mut self, key: KeyEvent) {
        if key.code == KeyCode::Esc {
            if self.tab == Tab::Models {
                self.models.filtering = false;
            }
            self.mode = InputMode::Normal;
            return;
        }

        match self.tab {
            Tab::Models => {
                if self.models.sub_view == ModelsSubView::HuggingFace {
                    match key.code {
                        KeyCode::Enter => {
                            self.models.filtering = false;
                            self.mode = InputMode::Normal;
                            self.start_hf_search();
                        }
                        KeyCode::Backspace => self.models.hf_query.backspace(),
                        KeyCode::Delete => self.models.hf_query.delete(),
                        KeyCode::Left => self.models.hf_query.move_left(),
                        KeyCode::Right => self.models.hf_query.move_right(),
                        KeyCode::Home => self.models.hf_query.home(),
                        KeyCode::End => self.models.hf_query.end(),
                        KeyCode::Char(c) => self.models.hf_query.insert_char(c),
                        _ => {}
                    }
                } else {
                    match key.code {
                        KeyCode::Enter => {
                            self.models.filtering = false;
                            self.mode = InputMode::Normal;
                        }
                        KeyCode::Backspace => {
                            self.models.catalog_filter.backspace();
                            self.models.catalog_sel = 0;
                        }
                        KeyCode::Delete => self.models.catalog_filter.delete(),
                        KeyCode::Left => self.models.catalog_filter.move_left(),
                        KeyCode::Right => self.models.catalog_filter.move_right(),
                        KeyCode::Home => self.models.catalog_filter.home(),
                        KeyCode::End => self.models.catalog_filter.end(),
                        KeyCode::Char(c) => {
                            self.models.catalog_filter.insert_char(c);
                            self.models.catalog_sel = 0;
                        }
                        _ => {}
                    }
                }
            }
            Tab::Chat => {
                if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('l') {
                    self.chat.reset();
                    return;
                }
                match key.code {
                    KeyCode::Enter => {
                        if key.modifiers.contains(KeyModifiers::SHIFT)
                            || key.modifiers.contains(KeyModifiers::ALT)
                        {
                            self.chat.input.insert_newline();
                        } else {
                            self.send_chat_input();
                        }
                    }
                    KeyCode::Tab => {
                        let ac = chat_autocomplete_candidates(self.chat.input.value());
                        if let Some((cmd, _)) = ac.first() {
                            let completed = if *cmd == "@mercari" || *cmd == "@doctor" {
                                format!("{cmd} ")
                            } else {
                                cmd.to_string()
                            };
                            self.chat.input.set_value(&completed);
                        }
                    }
                    KeyCode::Backspace => self.chat.input.backspace(),
                    KeyCode::Delete => self.chat.input.delete(),
                    KeyCode::Left => self.chat.input.move_left(),
                    KeyCode::Right => self.chat.input.move_right(),
                    KeyCode::Home => self.chat.input.home(),
                    KeyCode::End => self.chat.input.end(),
                    KeyCode::Up => {
                        self.chat.scroll_from_bottom = self.chat.scroll_from_bottom.saturating_add(2);
                    }
                    KeyCode::Down => {
                        self.chat.scroll_from_bottom = self.chat.scroll_from_bottom.saturating_sub(2);
                    }
                    KeyCode::PageUp => {
                        self.chat.scroll_from_bottom =
                            self.chat.scroll_from_bottom.saturating_add(10);
                    }
                    KeyCode::PageDown => {
                        self.chat.scroll_from_bottom =
                            self.chat.scroll_from_bottom.saturating_sub(10);
                    }
                    KeyCode::Char(c) => self.chat.input.insert_char(c),
                    _ => {}
                }
            }
            Tab::AnalyzeOcr => match key.code {
                KeyCode::Enter => self.mode = InputMode::Normal,
                KeyCode::Backspace => {
                    if let Some(ti) = self.analyze_ocr.active_text_input_mut() {
                        ti.backspace();
                    }
                }
                KeyCode::Delete => {
                    if let Some(ti) = self.analyze_ocr.active_text_input_mut() {
                        ti.delete();
                    }
                }
                KeyCode::Left => {
                    if let Some(ti) = self.analyze_ocr.active_text_input_mut() {
                        ti.move_left();
                    }
                }
                KeyCode::Right => {
                    if let Some(ti) = self.analyze_ocr.active_text_input_mut() {
                        ti.move_right();
                    }
                }
                KeyCode::Home => {
                    if let Some(ti) = self.analyze_ocr.active_text_input_mut() {
                        ti.home();
                    }
                }
                KeyCode::End => {
                    if let Some(ti) = self.analyze_ocr.active_text_input_mut() {
                        ti.end();
                    }
                }
                KeyCode::Char(c) => {
                    if let Some(ti) = self.analyze_ocr.active_text_input_mut() {
                        ti.insert_char(c);
                    }
                }
                _ => {}
            },
            Tab::Agent => match key.code {
                KeyCode::Enter => {
                    self.mode = InputMode::Normal;
                    match self.agent.field {
                        AgentField::Preimage => self.use_typed_preimage(),
                        AgentField::Address => match identity::set_address(&self.cfg, self.agent.address.value()) {
                            Ok(()) => self.set_agent_signing(Signing::On),
                            Err(e) => self.toast(format!("{e}"), ToastKind::Error),
                        },
                        AgentField::DiscoverSite => {
                            if self.agent.discover_site.value().trim().is_empty() {
                                self.agent.discover_site.set_value(agent::discover::DEFAULT_DISCOVER_SITE);
                            }
                            self.toast(
                                format!("Discover site: {}", self.agent.discover_site.value().trim()),
                                ToastKind::Info,
                            );
                        }
                        AgentField::Site | AgentField::Args => {}
                    }
                }
                KeyCode::Backspace => self.agent.input_mut().backspace(),
                KeyCode::Delete => self.agent.input_mut().delete(),
                KeyCode::Left => self.agent.input_mut().move_left(),
                KeyCode::Right => self.agent.input_mut().move_right(),
                KeyCode::Home => self.agent.input_mut().home(),
                KeyCode::End => self.agent.input_mut().end(),
                KeyCode::Char(c) => self.agent.input_mut().insert_char(c),
                _ => {}
            },
            _ => {
                self.mode = InputMode::Normal;
            }
        }
    }

    fn handle_normal_key(&mut self, key: KeyEvent) {
        if self.agent.show_qr {
            self.agent.show_qr = false;
            return;
        }
        // Global tab shortcuts
        match key.code {
            KeyCode::Char('1') => { self.tab = Tab::Dashboard; return; }
            KeyCode::Char('2') => { self.tab = Tab::Models; return; }
            KeyCode::Char('3') => { self.tab = Tab::Chat; return; }
            KeyCode::Char('4') => { self.tab = Tab::Logs; return; }
            KeyCode::Char('5') => { self.tab = Tab::AnalyzeOcr; return; }
            KeyCode::Char('6') => { self.tab = Tab::BenchEval; return; }
            KeyCode::Char('7') => { self.tab = Tab::Settings; return; }
            KeyCode::Char('8') => { self.tab = Tab::Agent; return; }
            KeyCode::Tab => { self.tab = self.tab.next(); return; }
            KeyCode::BackTab => { self.tab = self.tab.prev(); return; }
            KeyCode::Char('?') => { self.open_modal(Modal::Help); return; }
            KeyCode::Char('q') => {
                let active = self.active_work_labels();
                if !active.is_empty() {
                    self.open_modal(Modal::Confirm {
                        title: "Quit llm tui".into(),
                        message: format!("Still running: {}. Stop and quit?", active.join(", ")),
                        action: ConfirmAction::QuitApp,
                        alt_label: None,
                        alt_action: None,
                    });
                } else {
                    save_chat_session(&self.cfg.llm_home, &self.chat);
                    self.should_quit = true;
                }
                return;
            }
            _ => {}
        }

        match self.tab {
            Tab::Dashboard => self.handle_dashboard_key(key),
            Tab::Models => self.handle_models_key(key),
            Tab::Chat => self.handle_chat_key(key),
            Tab::Logs => self.handle_logs_key(key),
            Tab::AnalyzeOcr => self.handle_analyze_ocr_key(key),
            Tab::BenchEval => self.handle_bench_eval_key(key),
            Tab::Settings => self.handle_settings_key(key),
            Tab::Agent => self.handle_agent_key(key),
        }
    }

    fn handle_dashboard_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('s') => self.request_gpu_action(PendingGpuAction::StartServer { update: false }),
            KeyCode::Char('S') => self.request_gpu_action(PendingGpuAction::StartServer { update: true }),
            KeyCode::Char('x') => {
                if self.has_owned_server() {
                    if let Some(ref mut child) = self.server_child {
                        if let Some(pid) = child.id() {
                            unsafe { libc::kill(pid as i32, libc::SIGTERM); }
                        }
                    }
                    self.dashboard.push_log("Sending SIGTERM to llama-swap...".into());
                    self.toast("Stopping llama-swap...", ToastKind::Info);
                } else {
                    self.toast("No TUI-owned server to stop.", ToastKind::Info);
                }
            }
            KeyCode::Char('I') => self.request_gpu_action(PendingGpuAction::Install { update: false }),
            KeyCode::Char('u') => self.request_gpu_action(PendingGpuAction::Install { update: true }),
            KeyCode::Char('d') => self.spawn_diag(),
            KeyCode::Char('l') => self.dashboard.show_logs = !self.dashboard.show_logs,
            KeyCode::Char('r') => {
                self.spawn_status_refresh();
                self.toast("Refreshed status.", ToastKind::Info);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.dashboard.scroll = self.dashboard.scroll.saturating_add(1);
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.dashboard.scroll = self.dashboard.scroll.saturating_sub(1);
            }
            _ => {}
        }
    }

    fn handle_models_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Left | KeyCode::Char('h') => {
                self.models.sub_view = self.models.sub_view.prev();
                return;
            }
            KeyCode::Right | KeyCode::Char('l') => {
                self.models.sub_view = self.models.sub_view.next();
                return;
            }
            KeyCode::Char('X') => {
                if let Some(h) = self.model_job_handle.take() {
                    h.abort();
                    self.models.job_running = false;
                    self.models.job_progress = None;
                    self.models.job_status = "Cancelled.".into();
                    self.toast("Download cancelled.", ToastKind::Warn);
                }
                return;
            }
            _ => {}
        }

        match self.models.sub_view {
            ModelsSubView::Installed => match key.code {
                KeyCode::Down | KeyCode::Char('j') => {
                    if !self.models.installed.is_empty() {
                        self.models.installed_sel =
                            (self.models.installed_sel + 1).min(self.models.installed.len() - 1);
                    }
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.models.installed_sel = self.models.installed_sel.saturating_sub(1);
                }
                KeyCode::Char('d') => {
                    if let Some(m) = self.models.installed.get(self.models.installed_sel) {
                        let id = m.id.clone();
                        match config::set_default_model(&self.cfg, &id) {
                            Ok(()) => {
                                self.toast(format!("Default model: {id}"), ToastKind::Ok);
                                self.spawn_models_refresh(false);
                                self.spawn_status_refresh();
                            }
                            Err(e) => self.toast(format!("{e}"), ToastKind::Error),
                        }
                    }
                }
                KeyCode::Char('c') => {
                    if let Some(m) = self.models.installed.get(self.models.installed_sel) {
                        self.open_modal(Modal::CtxEdit {
                            model_id: m.id.clone(),
                            input: TextInput::new(m.ctx_size.to_string()),
                            error: None,
                        });
                    }
                }
                KeyCode::Char('v') => {
                    if let Some(m) = self.models.installed.get(self.models.installed_sel) {
                        if let Some(cat_name) = m.catalog_mmproj {
                            self.start_mmproj_download(cat_name.to_string());
                        } else {
                            self.toast("No missing catalog vision part for this model.", ToastKind::Info);
                        }
                    }
                }
                KeyCode::Char('r') => {
                    self.spawn_models_refresh(true);
                    self.toast("Rescanned models & regenerated config.yaml.", ToastKind::Ok);
                }
                _ => {}
            },
            ModelsSubView::Catalog => {
                let indices = self.models.filtered_catalog_indices();
                match key.code {
                    KeyCode::Down | KeyCode::Char('j') => {
                        if !indices.is_empty() {
                            self.models.catalog_sel =
                                (self.models.catalog_sel + 1).min(indices.len() - 1);
                        }
                    }
                    KeyCode::Up | KeyCode::Char('k') => {
                        self.models.catalog_sel = self.models.catalog_sel.saturating_sub(1);
                    }
                    KeyCode::Char('/') => {
                        self.models.filtering = true;
                        self.mode = InputMode::Editing;
                    }
                    KeyCode::Char('v') => {
                        self.models.catalog_vision = !self.models.catalog_vision;
                    }
                    KeyCode::Enter | KeyCode::Char('a') => {
                        if let Some(&idx) = indices.get(self.models.catalog_sel) {
                            let entry = &CATALOG[idx];
                            let vis = self.models.catalog_vision && !entry.mmproj.is_empty();
                            self.start_model_download(entry.name.to_string(), vis);
                        }
                    }
                    KeyCode::Char('4') => {
                        self.start_model_download("qwen3.5-4b".into(), false);
                    }
                    KeyCode::Char('c') => {
                        if let Some(&idx) = indices.get(self.models.catalog_sel) {
                            let c = &CATALOG[idx];
                            let txt = format!(
                                "{} — {} GiB, ~{}G RAM — {} (https://huggingface.co/{})",
                                c.name, c.gb, c.ram, c.what, c.repo
                            );
                            self.copy_to_clipboard(&txt);
                        }
                    }
                    _ => {}
                }
            }
            ModelsSubView::HuggingFace => match key.code {
                KeyCode::Char('/') => {
                    self.models.filtering = true;
                    self.mode = InputMode::Editing;
                }
                KeyCode::Char(' ') => {
                    if self.models.hf_files.is_some() {
                        self.models.hf_focus_files = !self.models.hf_focus_files;
                    }
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if self.models.hf_focus_files {
                        if let Some(files) = &self.models.hf_files {
                            if !files.ggufs.is_empty() {
                                self.models.hf_file_sel =
                                    (self.models.hf_file_sel + 1).min(files.ggufs.len() - 1);
                            }
                        }
                    } else if !self.models.hf_repos.is_empty() {
                        self.models.hf_repo_sel =
                            (self.models.hf_repo_sel + 1).min(self.models.hf_repos.len() - 1);
                    }
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    if self.models.hf_focus_files {
                        self.models.hf_file_sel = self.models.hf_file_sel.saturating_sub(1);
                    } else {
                        self.models.hf_repo_sel = self.models.hf_repo_sel.saturating_sub(1);
                    }
                }
                KeyCode::Enter | KeyCode::Char('a') => {
                    if self.models.hf_focus_files {
                        self.start_hf_download();
                    } else if let Some(repo) = self.models.hf_repos.get(self.models.hf_repo_sel) {
                        self.start_hf_files(repo.id.clone());
                    }
                }
                KeyCode::Char('r') => {
                    if self.models.hf_focus_files && self.models.hf_files.is_some() {
                        self.start_hf_ai_recommend_file();
                    } else if !self.models.hf_repos.is_empty() {
                        self.start_hf_ai_recommend_repos();
                    } else if self.models.hf_files.is_some() {
                        self.start_hf_ai_recommend_file();
                    } else {
                        self.toast("Search for a model first (press /).", ToastKind::Info);
                    }
                }
                KeyCode::Char('t') => {
                    self.models.hf_ai_enabled = !self.models.hf_ai_enabled;
                    self.toast(
                        if self.models.hf_ai_enabled {
                            "HF AI search & advisor ON"
                        } else {
                            "HF AI search & advisor OFF"
                        },
                        ToastKind::Info,
                    );
                }
                KeyCode::Char('s') => {
                    self.models.hf_sort = self.models.hf_sort.toggle();
                    self.models.sort_hf_repos();
                    self.models.hf_repo_sel = 0;
                    self.toast(
                        format!("Sorted repositories by: {}", self.models.hf_sort.label()),
                        ToastKind::Info,
                    );
                }
                KeyCode::Char('m') => self.open_model_picker(ModelPickerTarget::HfAdvisorModel),
                KeyCode::Char('x') => self.toggle_hf_compare(),
                KeyCode::Char('c') => self.copy_hf_selection(),
                KeyCode::Char('C') => self.start_hf_ai_compare(),
                KeyCode::Char('J') => {
                    self.models.hf_ai_scroll = self.models.hf_ai_scroll.saturating_add(1);
                }
                KeyCode::Char('K') => {
                    self.models.hf_ai_scroll = self.models.hf_ai_scroll.saturating_sub(1);
                }
                KeyCode::Char('X') | KeyCode::Esc => {
                    if self.models.hf_ai_running {
                        self.cancel_hf_ai();
                        self.toast("AI recommendation cancelled.", ToastKind::Info);
                    }
                }
                _ => {}
            },
            ModelsSubView::Cleanup => match key.code {
                KeyCode::Down | KeyCode::Char('j') => {
                    self.models.cleanup_scroll = self.models.cleanup_scroll.saturating_add(1);
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.models.cleanup_scroll = self.models.cleanup_scroll.saturating_sub(1);
                }
                KeyCode::Char('r') => {
                    self.spawn_cleanup_scan();
                    self.toast("Rescanning models directory...", ToastKind::Info);
                }
                KeyCode::Char('m') => {
                    let cmds = self
                        .models
                        .cleanup
                        .as_ref()
                        .map(|c| c.rename_commands.clone())
                        .unwrap_or_default();
                    self.open_modal(Modal::RenameCommands { commands: cmds, scroll: 0 });
                }
                _ => {}
            },
        }
    }

    fn copy_to_clipboard(&mut self, text: &str) {
        use std::io::Write;
        use std::process::{Command, Stdio};

        let candidates: &[(&str, &[&str])] = &[
            ("wl-copy", &[]),
            ("xclip", &["-selection", "clipboard"]),
            ("xsel", &["--clipboard", "--input"]),
        ];
        for (prog, args) in candidates {
            if let Ok(mut child) = Command::new(prog)
                .args(*args)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(text.as_bytes());
                }
                if child.wait().map(|s| s.success()).unwrap_or(false) {
                    self.toast(format!("Copied: {text}"), ToastKind::Ok);
                    return;
                }
            }
        }
        self.toast(
            format!("No clipboard tool (wl-copy/xclip/xsel): {text}"),
            ToastKind::Warn,
        );
    }

    fn launch_browser(&mut self, target: &str) {
        match self.cfg.open_in_browser(target) {
            Ok(_) => self.toast(format!("Opening {target}"), ToastKind::Info),
            Err(e) => self.toast(
                format!(
                    "Browser launch failed ({}): {e}. Press 'b' in Settings to change.",
                    self.cfg.browser_cmd()
                ),
                ToastKind::Error,
            ),
        }
    }

    fn last_chat_url(&self) -> Option<String> {
        for msg in self.chat.history.iter().rev() {
            for word in msg.content.split_whitespace().rev() {
                let clean = word.trim_matches(|c: char| {
                    matches!(c, '"' | '\'' | '(' | ')' | '[' | ']' | '<' | '>' | ',' | '.' | ';')
                });
                if clean.starts_with("http://") || clean.starts_with("https://") {
                    return Some(clean.to_string());
                }
            }
        }
        None
    }

    fn open_mercari_picture(&mut self, card: &crate::mercari::MercariProductCard) {
        if let Some(ref bytes) = card.image_bytes {
            let dir = self.cfg.llm_home.join("chats").join("images");
            if std::fs::create_dir_all(&dir).is_ok() {
                let path = dir.join(format!("{}.jpg", card.id));
                if std::fs::write(&path, bytes).is_ok() {
                    let s = path.display().to_string();
                    self.launch_browser(&s);
                    return;
                }
            }
        }
        if !card.photo_url.is_empty() {
            let url = crate::mercari::upgrade_mercari_photo_to_720px(&card.photo_url);
            self.launch_browser(&url);
            return;
        }
        self.toast("No photo available for this item.", ToastKind::Warn);
    }

    fn export_current_chat_markdown(&mut self, custom_path: Option<&str>) {
        match export_chat_markdown(&self.cfg.llm_home, &self.chat, custom_path) {
            Ok(path) => {
                self.toast(format!("Exported chat to {}", path.display()), ToastKind::Ok);
            }
            Err(e) => {
                self.toast(format!("Export failed: {e}"), ToastKind::Warn);
            }
        }
    }

    fn new_chat_session(&mut self) {
        if self.chat.streaming {
            if let Some(h) = self.chat_handle.take() {
                h.abort();
            }
            if self.chat.avatar_enabled {
                if let Some(tid) = self.chat.active_turn_id.take() {
                    self.video_maker.send_interrupt(&tid);
                }
            }
            self.chat.streaming = false;
        }
        save_chat_session(&self.cfg.llm_home, &self.chat);
        self.chat.reset();
        self.toast(
            "Started new chat (press '[' or 'H' to switch back).",
            ToastKind::Info,
        );
    }

    fn switch_chat_relative(&mut self, delta: isize) {
        if self.chat.streaming {
            self.toast("Wait for current reply or press Esc to cancel.", ToastKind::Warn);
            return;
        }
        save_chat_session(&self.cfg.llm_home, &self.chat);
        let sessions = list_saved_chat_sessions(&self.cfg.llm_home);
        if sessions.is_empty() {
            self.toast("No saved conversations in ~/llm/chats yet.", ToastKind::Info);
            return;
        }
        let cur_idx = self
            .chat
            .chat_log_path
            .as_ref()
            .and_then(|p| sessions.iter().position(|s| &s.log_path == p));
        let target_idx = match cur_idx {
            Some(idx) => {
                let next = idx as isize + delta;
                if next < 0 {
                    self.toast("Already at newest saved chat.", ToastKind::Info);
                    return;
                }
                let next = next as usize;
                if next >= sessions.len() {
                    self.toast("Already at oldest saved chat.", ToastKind::Info);
                    return;
                }
                next
            }
            None => {
                if delta > 0 {
                    0
                } else {
                    self.toast("Already at newest chat.", ToastKind::Info);
                    return;
                }
            }
        };
        let target = sessions[target_idx].clone();
        let preview = target.preview();
        self.restore_chat_session(target);
        self.toast(
            format!(
                "Chat {}/{}: {}",
                target_idx + 1,
                sessions.len(),
                crate::tui::text::truncate_display(&preview, 44)
            ),
            ToastKind::Ok,
        );
    }

    fn handle_mouse(&mut self, mouse: MouseEvent) {
        if self.tab != Tab::Chat || self.modal.is_some() {
            return;
        }
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let hit = self
                    .chat
                    .link_regions
                    .borrow()
                    .iter()
                    .find(|h| {
                        mouse.column >= h.rect.x
                            && mouse.column < h.rect.x + h.rect.width
                            && mouse.row >= h.rect.y
                            && mouse.row < h.rect.y + h.rect.height
                    })
                    .map(|h| h.url.clone());
                if let Some(url) = hit {
                    self.launch_browser(&url);
                }
            }
            MouseEventKind::ScrollUp => {
                self.chat.scroll_from_bottom = self.chat.scroll_from_bottom.saturating_add(3);
            }
            MouseEventKind::ScrollDown => {
                self.chat.scroll_from_bottom = self.chat.scroll_from_bottom.saturating_sub(3);
            }
            _ => {}
        }
    }

    fn handle_chat_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('l') {
            self.new_chat_session();
            return;
        }
        match key.code {
            KeyCode::Char('i') | KeyCode::Enter => {
                self.mode = InputMode::Editing;
            }
            KeyCode::Char('n') => {
                self.new_chat_session();
            }
            KeyCode::Char('r') => {
                self.retry_last_chat();
            }
            KeyCode::Char('[') => {
                self.switch_chat_relative(1);
            }
            KeyCode::Char(']') => {
                self.switch_chat_relative(-1);
            }
            KeyCode::Char('m') => self.open_model_picker(ModelPickerTarget::ChatModel),
            KeyCode::Char('t') => {
                self.chat.fast = !self.chat.fast;
                self.toast(
                    if self.chat.fast { "Thinking off (:fast)" } else { "Thinking on" },
                    ToastKind::Info,
                );
            }
            KeyCode::Char('R') => {
                self.chat.show_reasoning = !self.chat.show_reasoning;
            }
            KeyCode::Char('A') => {
                self.chat.avatar_enabled = !self.chat.avatar_enabled;
                self.toast(
                    if self.chat.avatar_enabled {
                        format!("video-maker avatar ON ({})", self.video_maker.ws_url)
                    } else {
                        "video-maker avatar OFF".into()
                    },
                    ToastKind::Info,
                );
            }
            KeyCode::Char('M') => {
                self.chat.avatar_mode.toggle();
                self.toast(
                    format!("Avatar mode: {}", self.chat.avatar_mode.label()),
                    ToastKind::Info,
                );
            }
            KeyCode::Char('W') => {
                self.chat.avatar_record = !self.chat.avatar_record;
                self.toast(
                    if self.chat.avatar_record {
                        "video-maker record ON"
                    } else {
                        "video-maker record OFF"
                    },
                    ToastKind::Info,
                );
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.chat.scroll_from_bottom = self.chat.scroll_from_bottom.saturating_add(2);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.chat.scroll_from_bottom = self.chat.scroll_from_bottom.saturating_sub(2);
            }
            KeyCode::PageUp => {
                self.chat.scroll_from_bottom = self.chat.scroll_from_bottom.saturating_add(10);
            }
            KeyCode::PageDown => {
                self.chat.scroll_from_bottom = self.chat.scroll_from_bottom.saturating_sub(10);
            }
            KeyCode::Left | KeyCode::Char('h') => {
                if !self.chat.mercari_cards.is_empty() {
                    let n = self.chat.mercari_cards.len();
                    self.chat.mercari_sel = if self.chat.mercari_sel == 0 {
                        n - 1
                    } else {
                        self.chat.mercari_sel - 1
                    };
                }
            }
            KeyCode::Right | KeyCode::Char('l') => {
                if !self.chat.mercari_cards.is_empty() {
                    self.chat.mercari_sel =
                        (self.chat.mercari_sel + 1) % self.chat.mercari_cards.len();
                }
            }
            KeyCode::Char('z') => {
                if !self.chat.mercari_cards.is_empty() {
                    let cards = self
                        .chat
                        .mercari_cards
                        .iter()
                        .map(|p| p.card.clone())
                        .collect();
                    let selected = self
                        .chat
                        .mercari_sel
                        .min(self.chat.mercari_cards.len() - 1);
                    self.open_modal(Modal::MercariZoom { cards, selected });
                }
            }
            KeyCode::Char('o') => {
                if let Some(prev) = self.chat.mercari_cards.get(self.chat.mercari_sel) {
                    let url = prev.card.url.clone();
                    self.launch_browser(&url);
                } else if let Some(url) = self.last_chat_url() {
                    self.launch_browser(&url);
                } else {
                    self.toast(
                        "No URL in chat to open. Configure browser in Settings ('b').",
                        ToastKind::Info,
                    );
                }
            }
            KeyCode::Char('c') => {
                if let Some(prev) = self.chat.mercari_cards.get(self.chat.mercari_sel) {
                    let url = prev.card.url.clone();
                    self.copy_to_clipboard(&url);
                }
            }
            KeyCode::Char('H') => {
                save_chat_session(&self.cfg.llm_home, &self.chat);
                let sessions = list_saved_chat_sessions(&self.cfg.llm_home);
                if sessions.is_empty() {
                    self.toast("No saved conversations in ~/llm/chats yet.", ToastKind::Info);
                } else {
                    self.open_modal(Modal::ChatHistory {
                        sessions,
                        selected: 0,
                    });
                }
            }
            KeyCode::Char('E') => {
                self.export_current_chat_markdown(None);
            }
            KeyCode::Char('p') => {
                if let Some(prev) = self.chat.mercari_cards.get(self.chat.mercari_sel).cloned() {
                    self.open_mercari_picture(&prev.card);
                }
            }
            KeyCode::Char('v') => {
                if !self.chat.mercari_cards.is_empty() {
                    self.chat.show_mercari_overview = !self.chat.show_mercari_overview;
                }
            }
            KeyCode::Esc => {
                if self.chat.streaming {
                    if let Some(h) = self.chat_handle.take() {
                        h.abort();
                    }
                    if self.chat.avatar_enabled {
                        if let Some(tid) = self.chat.active_turn_id.take() {
                            self.video_maker.send_interrupt(&tid);
                        }
                    }
                    self.chat.streaming = false;
                    self.chat.api_messages.pop();
                    self.chat.history.push(ChatMessage {
                        role: ChatRole::Notice,
                        content: "(stream cancelled)".into(),
                    });
                }
            }
            _ => {}
        }
    }

    fn handle_logs_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('w') => { self.logs.sub_view = LogsSubView::Watch; return; }
            KeyCode::Char('e') => {
                self.logs.sub_view = LogsSubView::Errors;
                self.spawn_errors_refresh();
                return;
            }
            KeyCode::Char('h') => {
                self.logs.sub_view = LogsSubView::History;
                self.spawn_conversations_refresh();
                return;
            }
            _ => {}
        }
        match self.logs.sub_view {
            LogsSubView::Watch => match key.code {
                KeyCode::Char('p') => self.logs.watch_paused = !self.logs.watch_paused,
                KeyCode::Down | KeyCode::Char('j') => {
                    if !self.logs.watch_entries.is_empty() {
                        self.logs.watch_selected =
                            (self.logs.watch_selected + 1).min(self.logs.watch_entries.len() - 1);
                    }
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.logs.watch_selected = self.logs.watch_selected.saturating_sub(1);
                }
                KeyCode::Enter => {
                    if let Some(entry) = self.logs.watch_entries.get(self.logs.watch_selected) {
                        if let Some(rid) = entry.request_id {
                            self.logs.sub_view = LogsSubView::History;
                            if let Some(pos) = self.logs.conversations.iter().position(|c| c.id == rid) {
                                self.logs.conv_selected = pos;
                                let raw = self.logs.conversations[pos].raw.clone();
                                self.spawn_conversation_detail(raw);
                            } else {
                                self.spawn_conversations_refresh();
                            }
                        }
                    }
                }
                _ => {}
            },
            LogsSubView::Errors => match key.code {
                KeyCode::Char('+') | KeyCode::Char('=') => {
                    self.logs.errors_last = (self.logs.errors_last + 5).min(200);
                    self.spawn_errors_refresh();
                }
                KeyCode::Char('-') => {
                    self.logs.errors_last = self.logs.errors_last.saturating_sub(5).max(5);
                    self.spawn_errors_refresh();
                }
                KeyCode::Char('W') => {
                    self.logs.errors_watch = !self.logs.errors_watch;
                }
                KeyCode::Char('r') => self.spawn_errors_refresh(),
                KeyCode::Down | KeyCode::Char('j') => {
                    self.logs.errors_scroll = self.logs.errors_scroll.saturating_add(2);
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.logs.errors_scroll = self.logs.errors_scroll.saturating_sub(2);
                }
                _ => {}
            },
            LogsSubView::History => match key.code {
                KeyCode::Char(' ') => self.logs.detail_focus = !self.logs.detail_focus,
                KeyCode::Char('F') => self.logs.show_follow = !self.logs.show_follow,
                KeyCode::Char('H') => self.logs.show_history = !self.logs.show_history,
                KeyCode::Char('R') => self.logs.show_reasoning = !self.logs.show_reasoning,
                KeyCode::Char('r') => self.spawn_conversations_refresh(),
                KeyCode::Char('g') => {
                    if self.logs.detail_focus {
                        self.logs.detail_scroll = 0;
                    } else if !self.logs.conversations.is_empty() {
                        self.logs.conv_selected = 0;
                        let raw = self.logs.conversations[0].raw.clone();
                        self.spawn_conversation_detail(raw);
                    }
                }
                KeyCode::Char('G') => {
                    if !self.logs.conversations.is_empty() {
                        self.logs.conv_selected = self.logs.conversations.len() - 1;
                        let raw = self.logs.conversations[self.logs.conv_selected].raw.clone();
                        self.spawn_conversation_detail(raw);
                    }
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if self.logs.detail_focus {
                        self.logs.detail_scroll = self.logs.detail_scroll.saturating_add(2);
                    } else if !self.logs.conversations.is_empty() {
                        let next = (self.logs.conv_selected + 1)
                            .min(self.logs.conversations.len() - 1);
                        if next != self.logs.conv_selected {
                            self.logs.conv_selected = next;
                            let raw = self.logs.conversations[next].raw.clone();
                            self.spawn_conversation_detail(raw);
                        }
                    }
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    if self.logs.detail_focus {
                        self.logs.detail_scroll = self.logs.detail_scroll.saturating_sub(2);
                    } else if !self.logs.conversations.is_empty() {
                        let prev = self.logs.conv_selected.saturating_sub(1);
                        if prev != self.logs.conv_selected {
                            self.logs.conv_selected = prev;
                            let raw = self.logs.conversations[prev].raw.clone();
                            self.spawn_conversation_detail(raw);
                        }
                    }
                }
                _ => {}
            },
        }
    }

    fn handle_analyze_ocr_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('a') => { self.analyze_ocr.sub_view = AnalyzeOcrSubView::Analyze; return; }
            KeyCode::Char('o') => { self.analyze_ocr.sub_view = AnalyzeOcrSubView::Ocr; return; }
            KeyCode::Esc => {
                match self.analyze_ocr.sub_view {
                    AnalyzeOcrSubView::Analyze => {
                        if let Some(h) = self.analyze_handle.take() {
                            h.abort();
                            self.analyze_ocr.a_running = false;
                            self.toast("Analyze cancelled.", ToastKind::Warn);
                        }
                    }
                    AnalyzeOcrSubView::Ocr => {
                        if let Some(h) = self.ocr_handle.take() {
                            h.abort();
                            self.analyze_ocr.o_running = false;
                            self.toast("OCR cancelled.", ToastKind::Warn);
                        }
                    }
                }
                return;
            }
            _ => {}
        }

        match self.analyze_ocr.sub_view {
            AnalyzeOcrSubView::Analyze => match key.code {
                KeyCode::Down | KeyCode::Char('j') => {
                    self.analyze_ocr.a_field = (self.analyze_ocr.a_field + 1) % 7;
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.analyze_ocr.a_field = if self.analyze_ocr.a_field == 0 { 6 } else { self.analyze_ocr.a_field - 1 };
                }
                KeyCode::Char('J') => self.analyze_ocr.a_scroll = self.analyze_ocr.a_scroll.saturating_add(2),
                KeyCode::Char('K') => self.analyze_ocr.a_scroll = self.analyze_ocr.a_scroll.saturating_sub(2),
                KeyCode::Char('R') => self.start_analyze(),
                KeyCode::Char('m') => self.open_model_picker(ModelPickerTarget::AnalyzeModel),
                KeyCode::Char(' ') => match self.analyze_ocr.a_field {
                    1 => {
                        let cur = self.analyze_ocr.a_lang.value();
                        let idx = LANG_PRESETS.iter().position(|&p| p == cur).unwrap_or(0);
                        self.analyze_ocr.a_lang.set_value(LANG_PRESETS[(idx + 1) % LANG_PRESETS.len()]);
                    }
                    3 => self.analyze_ocr.a_fast = !self.analyze_ocr.a_fast,
                    4 => self.analyze_ocr.a_show_thinking = !self.analyze_ocr.a_show_thinking,
                    _ => {}
                },
                KeyCode::Enter | KeyCode::Char('i') => match self.analyze_ocr.a_field {
                    0 | 1 | 2 | 5 => self.mode = InputMode::Editing,
                    3 => self.analyze_ocr.a_fast = !self.analyze_ocr.a_fast,
                    4 => self.analyze_ocr.a_show_thinking = !self.analyze_ocr.a_show_thinking,
                    6 => self.start_analyze(),
                    _ => {}
                },
                _ => {}
            },
            AnalyzeOcrSubView::Ocr => match key.code {
                KeyCode::Down | KeyCode::Char('j') => {
                    self.analyze_ocr.o_field = (self.analyze_ocr.o_field + 1) % 8;
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.analyze_ocr.o_field = if self.analyze_ocr.o_field == 0 { 7 } else { self.analyze_ocr.o_field - 1 };
                }
                KeyCode::Char('J') => self.analyze_ocr.o_scroll = self.analyze_ocr.o_scroll.saturating_add(2),
                KeyCode::Char('K') => self.analyze_ocr.o_scroll = self.analyze_ocr.o_scroll.saturating_sub(2),
                KeyCode::Char('R') => self.start_ocr(),
                KeyCode::Char('m') => self.open_model_picker(ModelPickerTarget::OcrModel),
                KeyCode::Char(' ') => {
                    if self.analyze_ocr.o_field == 1 {
                        self.analyze_ocr.o_mode_idx = (self.analyze_ocr.o_mode_idx + 1) % OCR_MODES.len();
                    }
                }
                KeyCode::Enter | KeyCode::Char('i') => match self.analyze_ocr.o_field {
                    0 | 2 | 3 | 4 | 5 | 6 => self.mode = InputMode::Editing,
                    1 => self.analyze_ocr.o_mode_idx = (self.analyze_ocr.o_mode_idx + 1) % OCR_MODES.len(),
                    7 => self.start_ocr(),
                    _ => {}
                },
                _ => {}
            },
        }
    }

    fn handle_bench_eval_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('b') => { self.bench_eval.sub_view = BenchEvalSubView::Bench; return; }
            KeyCode::Char('e') => { self.bench_eval.sub_view = BenchEvalSubView::Eval; return; }
            _ => {}
        }

        match self.bench_eval.sub_view {
            BenchEvalSubView::Bench => match key.code {
                KeyCode::Char('m') => self.open_model_picker(ModelPickerTarget::BenchModel),
                KeyCode::Char('r') | KeyCode::Enter => self.start_bench(),
                KeyCode::Esc => {
                    if let Some(h) = self.bench_handle.take() {
                        h.abort();
                        self.bench_eval.bench_running = false;
                        self.toast("Benchmark cancelled.", ToastKind::Warn);
                    }
                }
                _ => {}
            },
            BenchEvalSubView::Eval => {
                // Step pause intercepts Enter / Esc
                if self.bench_eval.eval_step_pause.is_some() {
                    match key.code {
                        KeyCode::Enter => {
                            self.bench_eval.eval_step_pause = None;
                            if let Some(ref tx) = self.eval_step_tx {
                                let _ = tx.send(());
                            }
                            return;
                        }
                        KeyCode::Esc => {
                            self.bench_eval.eval_step_pause = None;
                            if let Some(tx) = self.eval_cancel_tx.take() {
                                let _ = tx.send(());
                            }
                            return;
                        }
                        _ => return,
                    }
                }
                match key.code {
                    KeyCode::Esc => {
                        if let Some(tx) = self.eval_cancel_tx.take() {
                            let _ = tx.send(());
                            self.toast("Stopping eval & writing report...", ToastKind::Warn);
                        }
                    }
                    KeyCode::Char('r') => self.start_eval(),
                    KeyCode::Char('s') => {
                        self.bench_eval.eval_suite_idx =
                            (self.bench_eval.eval_suite_idx + 1) % EVAL_SUITES.len();
                    }
                    KeyCode::Char('J') => self.open_model_picker(ModelPickerTarget::EvalJudge),
                    KeyCode::Char('f') => self.bench_eval.eval_fast = !self.bench_eval.eval_fast,
                    KeyCode::Char('N') => self.bench_eval.eval_no_run = !self.bench_eval.eval_no_run,
                    KeyCode::Char('S') => self.bench_eval.eval_step = !self.bench_eval.eval_step,
                    KeyCode::Char('v') => {
                        self.bench_eval.eval_config_section =
                            (self.bench_eval.eval_config_section + 1) % 3;
                    }
                    KeyCode::Left | KeyCode::Char('h') => match self.bench_eval.eval_config_section {
                        1 => {
                            self.bench_eval.eval_model_cursor =
                                self.bench_eval.eval_model_cursor.saturating_sub(1);
                        }
                        2 => {
                            self.bench_eval.eval_pair_cursor =
                                self.bench_eval.eval_pair_cursor.saturating_sub(1);
                        }
                        _ => {}
                    },
                    KeyCode::Right | KeyCode::Char('l') => match self.bench_eval.eval_config_section {
                        1 => {
                            if !self.models.installed.is_empty() {
                                self.bench_eval.eval_model_cursor =
                                    (self.bench_eval.eval_model_cursor + 1)
                                        .min(self.models.installed.len() - 1);
                            }
                        }
                        2 => {
                            self.bench_eval.eval_pair_cursor =
                                (self.bench_eval.eval_pair_cursor + 1).min(DEFAULT_PAIRS.len() - 1);
                        }
                        _ => {}
                    },
                    KeyCode::Char(' ') => match self.bench_eval.eval_config_section {
                        1 => {
                            if let Some(m) = self.models.installed.get(self.bench_eval.eval_model_cursor) {
                                if let Some(pos) =
                                    self.bench_eval.eval_selected_models.iter().position(|x| x == &m.id)
                                {
                                    self.bench_eval.eval_selected_models.remove(pos);
                                } else {
                                    self.bench_eval.eval_selected_models.push(m.id.clone());
                                }
                            }
                        }
                        2 => {
                            if let Some(b) = self.bench_eval.eval_pairs.get_mut(self.bench_eval.eval_pair_cursor) {
                                *b = !*b;
                            }
                        }
                        _ => {}
                    },
                    KeyCode::Down | KeyCode::Char('j') => {
                        self.bench_eval.eval_scroll = self.bench_eval.eval_scroll.saturating_add(1);
                    }
                    KeyCode::Up | KeyCode::Char('k') => {
                        self.bench_eval.eval_scroll = self.bench_eval.eval_scroll.saturating_sub(1);
                    }
                    _ => {}
                }
            }
        }
    }

    fn handle_settings_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('v') => self.settings.reveal_key = !self.settings.reveal_key,
            KeyCode::Char('b') => {
                self.open_modal(Modal::BrowserEdit {
                    input: TextInput::new(self.cfg.browser_cmd()),
                    error: None,
                });
            }
            KeyCode::Char('o') => match config::apply_key_action(&self.cfg, "on") {
                Ok(r) => {
                    self.settings.last_message = Some(r.message.clone());
                    self.toast("API key turned on. Restart server to apply.", ToastKind::Ok);
                    self.spawn_status_refresh();
                }
                Err(e) => self.toast(format!("{e}"), ToastKind::Error),
            },
            KeyCode::Char('f') => {
                self.open_modal(Modal::Confirm {
                    title: "Turn Off API Key".into(),
                    message: "Anyone on your network will be able to access the server without a key. Turn off API key?".into(),
                    action: ConfirmAction::KeyOff,
                    alt_label: None,
                    alt_action: None,
                });
            }
            KeyCode::Char('n') => {
                self.open_modal(Modal::Confirm {
                    title: "Rotate API Key".into(),
                    message: "Generating a new key invalidates the old key after restarting llama-swap. Continue?".into(),
                    action: ConfirmAction::KeyNew,
                    alt_label: None,
                    alt_action: None,
                });
            }
            KeyCode::Char('r') => match config::write_config(&self.cfg) {
                Ok(_) => {
                    self.settings.last_message =
                        Some("Regenerated config.yaml and models.txt. Restart llama-swap to apply.".into());
                    self.toast("Regenerated config.yaml.", ToastKind::Ok);
                    self.spawn_models_refresh(false);
                    self.spawn_status_refresh();
                }
                Err(e) => self.toast(format!("{e}"), ToastKind::Error),
            },
            KeyCode::Char('H') => self.start_hf_oauth(),
            KeyCode::Char('D') => match hf::logout(&self.cfg) {
                Ok(true) => {
                    self.settings.last_message = Some("Disconnected Hugging Face token.".into());
                    self.toast("Disconnected from Hugging Face.", ToastKind::Ok);
                }
                Ok(false) => self.toast("No stored Hugging Face token.", ToastKind::Info),
                Err(e) => self.toast(format!("{e}"), ToastKind::Error),
            },
            _ => {}
        }
    }

    fn start_hf_oauth(&mut self) {
        if self.settings.hf_connecting {
            return;
        }
        self.settings.hf_connecting = true;
        self.settings.hf_code = None;
        let cfg = self.cfg.clone();
        let tx = self.event_tx.clone();
        tokio::spawn(async move {
            let base = hf::hf_base();
            if let Some(client_id) = hf::hf_client_id().filter(|_| hf::is_headless_or_ssh()) {
                let dc = match hf::start_device_flow(&base, &client_id).await {
                    Ok(d) => d,
                    Err(e) => {
                        let _ = tx.send(AppEvent::HfAuthDone(Err(e)));
                        return;
                    }
                };
                let _ = tx.send(AppEvent::HfDeviceCode {
                    code: dc.user_code.clone(),
                    uri: dc.verification_uri.clone(),
                });
                let res = hf::poll_device_token(&cfg, &base, &client_id, &dc)
                    .await
                    .map(|s| {
                        let who = s.username.unwrap_or_else(|| "Hugging Face".into());
                        format!("Connected to Hugging Face as @{who}")
                    });
                let _ = tx.send(AppEvent::HfAuthDone(res));
                return;
            }

            let (listener, client, auth_url, state, verifier) = match hf::prepare_pkce_login(&cfg, &base).await {
                Ok(v) => v,
                Err(e) => {
                    let _ = tx.send(AppEvent::HfAuthDone(Err(e)));
                    return;
                }
            };
            let _ = tx.send(AppEvent::HfDeviceCode {
                code: "Browser PKCE".into(),
                uri: auth_url.clone(),
            });
            let _ = cfg.open_in_browser(&auth_url);
            let res = hf::finish_pkce_login(&cfg, listener, &client, &state, &verifier)
                .await
                .map(|s| {
                    let who = s.username.unwrap_or_else(|| "Hugging Face".into());
                    format!("Connected to Hugging Face as @{who}")
                });
            let _ = tx.send(AppEvent::HfAuthDone(res));
        });
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::path::PathBuf;

    pub fn test_config() -> AppConfig {
        AppConfig {
            home_dir: PathBuf::from("/tmp"),
            llm_home: PathBuf::from("/tmp/llm-test"),
            models_dir: PathBuf::from("/tmp/llm-test/models"),
            bin_dir: PathBuf::from("/tmp/llm-test/bin"),
            lcpp_dir: PathBuf::from("/tmp/llm-test/llama.cpp"),
            port: 9931,
            listen_host: "127.0.0.1".into(),
            listen_addr: "127.0.0.1:9931".into(),
            key_file: PathBuf::from("/tmp/llm-test/api-key"),
            nokey_flag: PathBuf::from("/tmp/llm-test/no-key"),
            ttl: "900".into(),
            capture_mb: "64".into(),
            log_level: "warn".into(),
            unload_nvidia_drm: false,
        }
    }

    fn test_app() -> App {
        let cfg = test_config();
        let api = ApiClient::new(&cfg, None);
        let (tx, _rx) = mpsc::unbounded_channel();
        App::new(cfg, api, tx, Tab::Dashboard)
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn test_tab_navigation_and_parsing() {
        assert_eq!(Tab::from_str_name("models"), Some(Tab::Models));
        assert_eq!(Tab::from_str_name("OCR"), Some(Tab::AnalyzeOcr));
        assert_eq!(Tab::from_str_name("eval"), Some(Tab::BenchEval));
        assert_eq!(Tab::from_str_name("nope"), None);
        assert_eq!(Tab::Dashboard.next(), Tab::Models);
        assert_eq!(Tab::Dashboard.prev(), Tab::Agent);

        let mut app = test_app();
        app.handle_key(key(KeyCode::Char('3')));
        assert_eq!(app.tab, Tab::Chat);
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.tab, Tab::Logs);
        app.handle_key(key(KeyCode::BackTab));
        assert_eq!(app.tab, Tab::Chat);
    }

    #[test]
    fn test_editing_mode_gates_global_keys() {
        let mut app = test_app();
        app.tab = Tab::Chat;
        app.handle_key(key(KeyCode::Char('i')));
        assert_eq!(app.mode, InputMode::Editing);

        for c in ['q', '1', 'j', 'k', '?'] {
            app.handle_key(key(KeyCode::Char(c)));
        }
        assert!(!app.should_quit);
        assert_eq!(app.tab, Tab::Chat);
        assert!(app.modal.is_none());
        assert_eq!(app.chat.input.value(), "q1jk?");

        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.mode, InputMode::Normal);
    }

    #[test]
    fn test_modal_gates_quit() {
        let mut app = test_app();
        app.handle_key(key(KeyCode::Char('?')));
        assert_eq!(app.mode, InputMode::Modal);
        assert!(matches!(app.modal, Some(Modal::Help)));
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.mode, InputMode::Normal);
        assert!(app.modal.is_none());
    }

    #[test]
    fn test_quit_confirms_when_job_running() {
        let mut app = test_app();
        app.models.job_running = true;
        app.handle_key(key(KeyCode::Char('q')));
        assert!(!app.should_quit);
        match app.modal {
            Some(Modal::Confirm { ref message, .. }) => {
                assert!(message.contains("Model download"), "message was: {message}");
            }
            _ => panic!("expected Confirm modal"),
        }
        app.handle_key(key(KeyCode::Char('y')));
        assert!(app.should_quit);
    }

    #[tokio::test]
    async fn test_retry_last_chat_trims_error_and_prepares_stream() {
        let mut app = test_app();
        app.tab = Tab::Chat;
        app.chat.push_user_message("hello world".into());
        app.chat.api_messages.pop(); // simulate ChatDone(Err) popping user msg
        app.chat.history.push(ChatMessage {
            role: ChatRole::Error,
            content: "connection refused".into(),
        });

        app.handle_key(key(KeyCode::Char('r')));
        assert!(app.chat.streaming);
        assert_eq!(app.chat.history.len(), 1);
        assert!(matches!(app.chat.history[0].role, ChatRole::User));
        assert_eq!(app.chat.api_messages.len(), 1);
        assert_eq!(app.chat.api_messages[0]["content"], "hello world");
        if let Some(h) = app.chat_handle.take() {
            h.abort();
        }
    }

    /// Take the app's own events until its agent step has ended.
    async fn settle(app: &mut App, rx: &mut mpsc::UnboundedReceiver<AppEvent>) {
        while app.agent.running {
            let ev = tokio::time::timeout(Duration::from_secs(10), rx.recv()).await.expect("in time").unwrap();
            app.handle_event(ev);
        }
    }

    fn screen(app: &App, w: u16, h: u16) -> String {
        let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        t.draw(|f| crate::tui::ui::draw(f, app)).unwrap();
        let b = t.backend().buffer().clone();
        (0..h).map(|y| (0..w).map(|x| b[(x, y)].symbol()).collect::<String>() + "\n").collect()
    }

    #[tokio::test]
    async fn test_agent_pays_only_on_y() {
        use crate::agent::tests::{preimage, site};
        let (url, seen) = site().await;
        let mut app = test_app();
        let (tx, mut rx) = mpsc::unbounded_channel();
        app.event_tx = tx;
        app.agent.site.set_value(url);
        app.agent.network = Network::Testnet3;
        app.agent.wallet = Some(format!("echo {}", preimage()));

        app.handle_key(key(KeyCode::Char('8')));
        assert_eq!(app.tab, Tab::Agent);
        assert!(seen.lock().unwrap().is_empty(), "no network before it is asked for");
        app.handle_key(key(KeyCode::Char('r')));
        settle(&mut app, &mut rx).await;
        app.handle_key(key(KeyCode::Enter));
        settle(&mut app, &mut rx).await;
        assert!(app.agent.order().is_some());
        for (w, h) in [(80, 24), (120, 40)] {
            assert!(screen(&app, w, h).contains("100 sats"));
        }

        app.handle_key(key(KeyCode::Char('p')));
        assert!(matches!(app.modal, Some(Modal::Pay(_))));
        let s = screen(&app, 80, 24);
        assert!(s.contains("[y]") && s.contains("Time left") && s.contains("test money"), "{s}");
        app.handle_key(key(KeyCode::Enter));
        assert!(matches!(app.modal, Some(Modal::Pay(_))), "Enter is not a yes to money");
        app.handle_key(key(KeyCode::Esc));
        assert!(!app.agent.running && app.modal.is_none());

        // The QR code needs room, and any key leaves it.
        app.handle_key(key(KeyCode::Char('Q')));
        assert!(screen(&app, 80, 24).contains("too small"));
        assert!(screen(&app, 120, 50).contains("▀"));
        app.handle_key(key(KeyCode::Char('q')));
        assert!(!app.agent.show_qr && !app.should_quit);

        app.handle_key(key(KeyCode::Char('p')));
        app.handle_key(key(KeyCode::Char('y')));
        app.handle_key(key(KeyCode::Esc));
        assert!(app.agent.running, "a payment on its way is not stopped");
        settle(&mut app, &mut rx).await;
        assert!(app.agent.paid.is_none());
        assert!(screen(&app, 80, 24).contains("Paid. The site took the payment"));
    }

    #[tokio::test]
    async fn test_agent_takes_a_typed_preimage_and_keeps_it_for_its_site() {
        use crate::agent::tests::{preimage, site};
        let (url, _) = site().await;
        let mut app = test_app();
        let (tx, mut rx) = mpsc::unbounded_channel();
        app.event_tx = tx;
        app.agent.site.set_value(url.clone());
        app.agent.network = Network::Testnet3;
        app.agent.wallet = None;
        app.tab = Tab::Agent;
        app.handle_key(key(KeyCode::Char('r')));
        settle(&mut app, &mut rx).await;
        app.handle_key(key(KeyCode::Enter));
        settle(&mut app, &mut rx).await;
        app.handle_key(key(KeyCode::Char('i')));
        "nonsense".chars().for_each(|c| app.handle_key(key(KeyCode::Char(c))));
        app.handle_key(key(KeyCode::Enter));
        assert!(!app.agent.running && app.agent.paid.is_none());

        // Another site never sees the proof.
        let order = app.agent.order().unwrap().clone();
        let proof = order.proof(&preimage()).unwrap();
        let (other, seen) = site().await;
        app.agent.site.set_value(other);
        app.handle_key(key(KeyCode::Char('r')));
        settle(&mut app, &mut rx).await;
        app.send_agent_proof(order, proof);
        assert!(!app.agent.running && app.agent.paid.is_some());
        assert_eq!(seen.lock().unwrap().len(), 2);
        // Back at the first, p sends it.
        app.agent.site.set_value(url);
        app.handle_key(key(KeyCode::Char('r')));
        settle(&mut app, &mut rx).await;
        app.handle_key(key(KeyCode::Char('p')));
        settle(&mut app, &mut rx).await;
        assert!(app.agent.paid.is_none());
    }

    #[test]
    fn test_the_key_is_published_only_on_y() {
        let mut app = test_app();
        app.cfg.llm_home = std::env::temp_dir().join(format!("llm-publish-{}", std::process::id()));
        app.tab = Tab::Agent;
        app.handle_key(key(KeyCode::Char('P')));
        assert!(app.modal.is_none(), "no key yet");
        app.handle_key(key(KeyCode::Char('g')));
        assert!(matches!(app.modal, Some(Modal::Publish(_))));
        let s = screen(&app, 80, 24);
        assert!(s.contains("[y]") && s.contains("Ed25519") && s.contains("Seen by"), "{s}");
        app.handle_key(key(KeyCode::Enter));
        assert!(matches!(app.modal, Some(Modal::Publish(_))));
        app.handle_key(key(KeyCode::Esc));
        assert!(app.modal.is_none() && !app.agent.running);
        std::fs::remove_dir_all(&app.cfg.llm_home).unwrap();
    }
}
