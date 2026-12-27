mod agent_tab;
mod analyze_eval;
mod chat;
mod modals;
mod models;
mod server;
#[cfg(test)]
pub mod tests;

use crate::agent::{self, AgentEvent, Call, Client, Order, Proof, Reply};
use crate::analyze::{self, AnalyzeEvent};
use crate::api::{ApiClient, StreamEvent, format_summary_plain};
use crate::config::{self, AppConfig, CATALOG};
use crate::doctor;
use crate::eval::{self, BenchEvent, DEFAULT_PAIRS, EvalConfig, EvalEvent};
use crate::github::GitHub;
use crate::hf;
use crate::hf_advisor::{self, HardwareContext, HfAdvisorEvent};
use crate::identity::{self, Signer, Signing};
use crate::install::{self, DiagRelease, ProgressMsg};
use crate::mercari;
use crate::ocr::{self, OcrEvent};
use crate::orphans;
use crate::show;
use crate::tui::event::{AppEvent, MemorySearchItem};
use crate::tui::tabs::agent::{AgentField, AgentState, AgentView};
use crate::tui::tabs::analyze_ocr::{AnalyzeOcrState, AnalyzeOcrSubView, LANG_PRESETS, OCR_MODES};
use crate::tui::tabs::bench_eval::{BenchEvalState, BenchEvalSubView, EVAL_SUITES, StepPauseState};
use crate::tui::tabs::chat::{
    ChatMessage, ChatRole, ChatState, MercariCardPreview, SavedChatSession,
    append_chat_history_markdown, chat_autocomplete_candidates, export_chat_markdown,
    list_saved_chat_sessions, load_latest_chat_session, save_chat_session,
};
use crate::tui::tabs::dashboard::DashboardState;
use crate::tui::tabs::logs::{LogsState, LogsSubView};
use crate::tui::tabs::models::{ModelsState, ModelsSubView};
use crate::tui::tabs::settings::SettingsState;
use crate::tui::text::TextInput;
use crate::video_maker::{AvatarMode, SentenceChunker, VideoMakerClient, resolve_ws_url};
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
        pic_idx: usize,
    },
    /// Recover a previous chat conversation from `~/llm/chats`.
    ChatHistory {
        sessions: Vec<SavedChatSession>,
        selected: usize,
    },
    MemorySearch {
        input: TextInput,
        items: Vec<MemorySearchItem>,
        selected: usize,
        loading: bool,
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

    #[allow(dead_code)]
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

    pub fn open_model_picker(&mut self, target: ModelPickerTarget) {
        let mut options: Vec<String> = self.models.installed.iter().map(|m| m.id.clone()).collect();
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
            AppEvent::ChatNotice(msg) => {
                self.chat.history.push(ChatMessage {
                    role: ChatRole::Notice,
                    content: msg,
                });
            }
            AppEvent::MemorySearchLoaded(items) => {
                if let Some(Modal::MemorySearch {
                    input, selected, ..
                }) = self.modal.take()
                {
                    let sel = if items.is_empty() {
                        0
                    } else {
                        selected.min(items.len() - 1)
                    };
                    self.modal = Some(Modal::MemorySearch {
                        input,
                        items,
                        selected: sel,
                        loading: false,
                    });
                }
            }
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
                            .push(json!({"role": "assistant", "content": ans.clone()}));
                        let auto_model = if stats.model.is_empty() {
                            self.chat.model.clone()
                        } else {
                            stats.model.clone()
                        };
                        self.chat.last_stats = Some(stats);
                        save_chat_session(&self.cfg.llm_home, &self.chat);
                        if self.chat.memory_enabled {
                            if let Some(user_q) = self.chat.last_user_prompt.take() {
                                let api = self.api.clone();
                                tokio::spawn(async move {
                                    let _ = crate::memory::auto_extract_and_save(
                                        &api,
                                        &auto_model,
                                        &user_q,
                                        &ans,
                                    )
                                    .await;
                                });
                            }
                        } else {
                            self.chat.last_user_prompt = None;
                        }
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
                self.chat.mercari_cards = cards
                    .into_iter()
                    .map(|c| MercariCardPreview::from_card(c, &self.chat.image_picker))
                    .collect();
                self.chat.mercari_zoom_image = None;
                self.chat.mercari_sel = 0;
                self.chat.sort_mercari_cards();
                self.chat.show_mercari_overview = !self.chat.mercari_cards.is_empty();
                if let Some(Modal::MercariZoom { selected, pic_idx, .. }) = self.modal.take() {
                    let zoom_cards: Vec<_> = self
                        .chat
                        .mercari_cards
                        .iter()
                        .map(|p| p.card.clone())
                        .collect();
                    let sel = selected.min(zoom_cards.len().saturating_sub(1));
                    self.modal = Some(Modal::MercariZoom {
                        cards: zoom_cards,
                        selected: sel,
                        pic_idx,
                    });
                }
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
                    StreamEvent::PromptProgress {
                        processed, total, ..
                    } => {
                        self.analyze_ocr.a_status = format!("reading {processed}/{total}");
                    }
                    StreamEvent::ReasoningDelta(d) => self.analyze_ocr.a_reasoning.push_str(&d),
                    StreamEvent::ContentDelta(d) => self.analyze_ocr.a_output.push_str(&d),
                    StreamEvent::Timings {
                        predicted_n,
                        predicted_per_second,
                        ..
                    } => {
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
                    StreamEvent::Timings {
                        predicted_n,
                        predicted_per_second,
                        ..
                    } => {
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
                    let sc = score
                        .map(|s| format!("{s:.1}"))
                        .unwrap_or_else(|| "err".into());
                    self.bench_eval.eval_status =
                        format!("back-tr [{done}/{total}] {model} {name}: {sc}");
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
                    self.toast(
                        msg,
                        if cancelled {
                            ToastKind::Warn
                        } else {
                            ToastKind::Ok
                        },
                    );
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
}
