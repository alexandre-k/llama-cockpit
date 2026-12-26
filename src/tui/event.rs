use crate::agent::AgentEvent;
use crate::analyze::AnalyzeEvent;
use crate::api::{RunStats, StreamEvent};
use crate::config::InstalledModelRow;
use crate::eval::{BenchEvent, EvalEvent};
use crate::hf_advisor::HfAdvisorEvent;
use crate::install::{DiagRelease, HfRepo, HfRepoFiles, ProgressMsg, StatusSnapshot};
use crate::mercari::MercariProductCard;
use crate::monitor::MonitorSnapshot;
use crate::ocr::OcrEvent;
use crate::orphans::CleanupReport;
use crate::show::{ActivitySummary, ConversationDetail};
use crate::watch::{ErrorEntry, WatchEntry};
use crossterm::event::KeyEvent;

#[derive(Debug)]
pub enum AppEvent {
    Key(KeyEvent),
    Resize,
    Tick,
    RefreshTick,

    // Dashboard & lifecycle
    StatusUpdated(StatusSnapshot),
    MonitorUpdated(MonitorSnapshot),
    ServerOutput(String),
    InstallProgress(ProgressMsg),
    InstallDone(Result<String, String>),
    DiagLoaded(Result<Vec<DiagRelease>, String>),

    // Models
    InstalledModelsLoaded {
        rows: Result<Vec<InstalledModelRow>, String>,
        avail_ram_gb: u64,
    },
    ModelJobProgress(ProgressMsg),
    ModelJobDone(Result<String, String>),
    CleanupLoaded(CleanupReport),
    HfSearchLoaded(Result<Vec<HfRepo>, String>),
    HfSearchAiLoaded(Result<(Vec<HfRepo>, bool, Option<String>), String>),
    HfFilesLoaded(Result<HfRepoFiles, String>),
    HfAdvisor(HfAdvisorEvent),

    // Chat
    ChatStream(StreamEvent),
    ChatDone(Result<(String, String, RunStats), String>),
    MercariResults(Vec<MercariProductCard>),

    // Logs (Watch / Errors / Show)
    WatchItem(WatchEntry),
    ErrorsLoaded(Result<Vec<ErrorEntry>, String>),
    ConversationsLoaded(Result<Vec<ActivitySummary>, String>),
    ConversationDetailLoaded(ConversationDetail),

    // Analyze & OCR
    Analyze(AnalyzeEvent),
    AnalyzeFinished(Result<(), String>),
    Ocr(OcrEvent),
    OcrFinished(Result<(), String>),

    // Bench & Eval
    Bench(BenchEvent),
    BenchFinished(Result<(), String>),
    Eval(EvalEvent),
    EvalFinished(Result<(), String>),

    // Agent
    Agent(AgentEvent),

    // Hugging Face OAuth (Settings tab)
    HfDeviceCode { code: String, uri: String },
    HfAuthDone(Result<String, String>),
}
