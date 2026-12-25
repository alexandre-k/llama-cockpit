mod agent;
mod analyze;
mod api;
mod chat;
mod config;
mod eval;
mod explain;
mod github;
mod identity;
mod install;
mod monitor;
mod ocr;
mod orphans;
mod pay402;
mod show;
mod tui;
mod watch;

use api::ApiClient;
use identity::Signing;
use clap::{Parser, Subcommand};
use config::AppConfig;

#[derive(Parser)]
#[command(
    name = "llm",
    about = "llama-cockpit — Local LLM cockpit for llama.cpp (CUDA) + llama-swap. All state in ~/llm."
)]
struct Cli {
    /// Alias for the update subcommand
    #[arg(long = "update", global = false)]
    top_update: bool,
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Install llama.cpp and llama-swap (skips what is already installed)
    Install,
    /// Update llama.cpp and llama-swap to their newest builds
    Update,
    /// Start llama-swap and the live request watcher (Ctrl+C stops both)
    Start {
        /// Check for newer llama.cpp and llama-swap builds first
        #[arg(long)]
        update: bool,
    },
    /// List the models found and their names for --model
    Models,
    /// Analyse a news article (file path or URL)
    Analyze {
        source: String,
        #[arg(long, default_value = "the same language as the article")]
        lang: String,
        #[arg(long)]
        fast: bool,
        #[arg(long)]
        model: Option<String>,
        #[arg(long = "show-thinking")]
        show_thinking: bool,
        #[arg(long)]
        host: Option<String>,
    },
    /// Read text, formulas, tables, or handwritten notes from an image
    Ocr {
        image: String,
        #[arg(long, default_value = "text", value_parser = ["text", "formula", "table", "latex"])]
        mode: String,
        #[arg(long, default_value = "auto")]
        split: String,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        crop: Option<String>,
        #[arg(long = "max-tokens", default_value_t = 4096)]
        max_tokens: u64,
        #[arg(short = 'o', long = "out")]
        out: Option<String>,
    },
    /// Simple chat in the terminal (/fast, /think, /reset, /stats, exit)
    Chat {
        model: Option<String>,
        #[arg(long)]
        fast: bool,
    },
    /// Live overview: loaded model, tokens/s, context use, GPU/RAM/disk
    Monitor {
        #[arg(long)]
        once: bool,
    },
    /// List or download recommended models (--vision: include mmproj)
    Add {
        name: Option<String>,
        #[arg(long)]
        vision: bool,
    },
    /// Shortcut: add qwen3.5-4b
    #[command(name = "add-4b")]
    Add4b,
    /// Measure prompt-reading and generation speed (tok/s)
    Bench {
        name: Option<String>,
    },
    /// Quality test with an HTML report
    Eval {
        #[arg(default_value = "all", value_parser = ["all", "coding", "chat", "translation"])]
        what: String,
        #[arg(long)]
        models: Option<String>,
        #[arg(long)]
        judge: Option<String>,
        #[arg(long)]
        pairs: Option<String>,
        #[arg(long)]
        fast: bool,
        #[arg(long)]
        step: bool,
        #[arg(long = "no-run")]
        no_run: bool,
    },
    /// Choose the default model for analyze/chat
    Default {
        name: String,
    },
    /// Report files in the models folder that can be removed (deletes nothing)
    Cleanup,
    /// Show or change a model's context window (default 16384 tokens)
    Ctx {
        model: Option<String>,
        size: Option<String>,
    },
    /// API key for network access: show | on | off | new
    Key {
        #[arg(default_value = "show")]
        action: String,
    },
    /// Inspect stored conversations: list, ID, last, or --follow
    Show {
        target: Option<String>,
        #[arg(long)]
        follow: bool,
        #[arg(long = "no-history")]
        no_history: bool,
        #[arg(long = "no-reasoning")]
        no_reasoning: bool,
        #[arg(long)]
        history: bool,
    },
    /// Live request log in another terminal
    Watch,
    /// Recent failed requests with explanations and fixes
    Errors {
        #[arg(long, default_value_t = 10)]
        last: usize,
        #[arg(long)]
        watch: bool,
    },
    /// Show installation and server status
    Status,
    /// Show recent llama.cpp Linux release assets from GitHub
    Diag,
    /// Call an MCP site such as Agent News as an agent does, and pay what it asks
    Agent {
        /// The site's MCP address [env: LLM_AGENT_SITE]
        #[arg(long, global = true)]
        site: Option<String>,
        /// testnet3 (test money) or mainnet (real bitcoin) [env: LLM_PAY_NETWORK]
        #[arg(long, global = true)]
        network: Option<String>,
        /// Sign the calls as this agent (see `llm agent identity`)
        #[arg(long, global = true)]
        sign: bool,
        /// Sign them wrongly on purpose, to see the site refuse it
        #[arg(long = "bad-signature", global = true)]
        bad_signature: bool,
        #[command(subcommand)]
        what: AgentCommands,
    },
    /// Open the interactive full-screen terminal UI dashboard
    Tui {
        /// Jump straight to a tab (dashboard, models, chat, logs, analyze, bench, settings, agent)
        #[arg(long)]
        tab: Option<String>,
    },
    /// Interactive multi-protocol HTTP 402 ("Payment Required") TUI client
    #[command(visible_aliases = ["402", "pay"])]
    Pay402(pay402::Pay402Args),
}

#[derive(Subcommand)]
enum AgentCommands {
    /// List the site's tools and what they cost
    Tools,
    /// Call a tool; if it costs money, show the terms and ask before paying
    Call {
        tool: String,
        /// The tool's arguments, as a JSON object
        #[arg(default_value = "{}")]
        args: String,
    },
    /// Thank Agent News with a small tip over x402
    Tip {
        /// How much, in satoshis (default: what the site suggests)
        sats: Option<u64>,
    },
    /// Test whether a site recognises this agent by its signature
    Identity {
        #[command(subcommand)]
        what: IdentityCommands,
    },
}

#[derive(Subcommand)]
enum IdentityCommands {
    /// Make a key pair, and publish the public key if you say yes
    New,
    /// Show the public key and the address (never the private key)
    Show,
    /// Publish the public key to a GitHub gist, and use that as this agent's address
    Publish,
    /// Forget the GitHub sign-in used to publish
    SignOut,
    /// Say where you published the public file yourself
    Address { url: String },
    /// Sign a harmless call and show who the site says is calling (with --bad-signature: a wrong one)
    Check,
}

#[tokio::main]
async fn main() {
    if let Err(e) = run().await {
        config::fail_line(&format!("{e}"));
        std::process::exit(1);
    }
}

async fn run() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let cfg = AppConfig::load()?;
    let api = ApiClient::new(&cfg, None);

    let cmd = match (cli.top_update, cli.command) {
        (true, None) => Commands::Update,
        (_, Some(c)) => c,
        (false, None) => Commands::Install,
    };
    match cmd {
        Commands::Install => install::cmd_install(&cfg, false).await,
        Commands::Update => install::cmd_install(&cfg, true).await,
        Commands::Start { update } => install::cmd_start(&cfg, update).await,
        Commands::Models => config::cmd_models(&cfg),
        Commands::Analyze { source, lang, fast, model, show_thinking, host } => {
            let a = ApiClient::new(&cfg, host.as_deref());
            analyze::cmd_analyze(&a, &source, &lang, fast, model.as_deref(), show_thinking).await
        }
        Commands::Ocr { image, mode, split, model, crop, max_tokens, out } => {
            ocr::cmd_ocr(&api, &image, &mode, &split, model.as_deref(), crop.as_deref(), max_tokens, out.as_deref()).await
        }
        Commands::Chat { model, fast } => chat::cmd_chat(&api, model.as_deref(), fast).await,
        Commands::Monitor { once } => monitor::cmd_monitor(&api, once).await,
        Commands::Add { name, vision } => install::cmd_add(&cfg, name.as_deref(), vision).await,
        Commands::Add4b => install::cmd_add(&cfg, Some("qwen3.5-4b"), false).await,
        Commands::Bench { name } => eval::cmd_bench(&api, name.as_deref()).await,
        Commands::Eval { what, models, judge, pairs, fast, step, no_run } => {
            eval::cmd_eval(&api, &what, models.as_deref(), judge.as_deref(), pairs.as_deref(), fast, step, no_run).await
        }
        Commands::Default { name } => config::cmd_default(&cfg, &name),
        Commands::Cleanup => orphans::cmd_cleanup(&cfg.models_dir),
        Commands::Ctx { model, size } => config::cmd_ctx(&cfg, model.as_deref(), size.as_deref()),
        Commands::Key { action } => config::cmd_key(&cfg, &action),
        Commands::Show { target, follow, no_history, no_reasoning, history } => {
            show::cmd_show(&api, target.as_deref(), follow, no_history, no_reasoning, history).await
        }
        Commands::Watch => watch::cmd_watch(&api).await,
        Commands::Errors { last, watch } => watch::cmd_errors(&api, last, watch).await,
        Commands::Status => install::cmd_status(&cfg),
        Commands::Diag => install::cmd_diag().await,
        Commands::Agent { site, network, sign, bad_signature, what } => {
            let mut set = agent::Settings::load()?;
            if let Some(s) = site {
                set.site = s;
            }
            if let Some(n) = network {
                set.network = agent::parse_network(&n)?;
            }
            let signer = || {
                identity::Signer::load(&cfg, if bad_signature { Signing::Bad } else if sign { Signing::On } else { Signing::Off })
            };
            match what {
                AgentCommands::Identity { what } => match what {
                    IdentityCommands::New => identity::cmd_new(&cfg).await,
                    IdentityCommands::Publish => github::cmd_publish(&cfg).await,
                    IdentityCommands::SignOut => github::cmd_sign_out(&cfg),
                    IdentityCommands::Show => identity::cmd_show(&cfg),
                    IdentityCommands::Address { url } => identity::cmd_address(&cfg, &url),
                    IdentityCommands::Check => identity::cmd_check(&cfg, &set.site, bad_signature).await,
                },
                AgentCommands::Tools => agent::cmd_tools(&set.site, signer()?).await,
                AgentCommands::Call { tool, args } => agent::cmd_call(&set, signer()?, &tool, &args).await,
                AgentCommands::Tip { sats } => {
                    let args = sats.map_or("{}".into(), |n| format!("{{\"amount_sats\": {n}}}"));
                    agent::cmd_call(&set, signer()?, "tip", &args).await
                }
            }
        }
        Commands::Tui { tab } => tui::run_tui(cfg, api, tab.as_deref()).await,
        Commands::Pay402(args) => pay402::run_tui(args).await,
    }
}
