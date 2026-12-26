# Architecture — `llama-cockpit`

`llama-cockpit` is a single Rust binary (`edition = "2021"`, crate `llama-cockpit`, binary `llm`) that wraps `llama-swap` and `llama.cpp` CUDA builds (`llama-server`) with both a scriptable CLI and a full-screen Ratatui TUI sharing the same backend modules.

## System Overview

```text
+-------------------------------------------------------------------+
|                        llm (single binary)                        |
|  +---------------------------+   +-----------------------------+  |
|  | CLI Subcommands (clap)    |   | Ratatui TUI (`llm tui`)     |  |
|  | cmd_* stdout/stderr       |   | mpsc / structured APIs      |  |
|  +-------------+-------------+   +--------------+--------------+  |
|                +---------------+----------------+                 |
|                                |                                  |
|                     Shared Backend Modules                        |
|  config, api, install, monitor, analyze, ocr, eval, show, watch,  |
|  explain, orphans                                                 |
+--------------------------------+----------------------------------+
                                 | HTTP / SSE (localhost:$LLM_PORT)
                                 | Bearer API key (unless off)
                                 v
+-------------------------------------------------------------------+
|                  llama-swap (default :9931)                       |
|  - OpenAI-compatible proxy: /v1/chat/completions, /v1/embeddings, |
|    /v1/rerank                                                     |
|  - Management & telemetry: /running, /api/events (SSE),           |
|    /api/metrics/activity, /api/captures/{id}, /logs/stream/{mid}, |
|    /upstream/{mid}/v1/models, /upstream/{mid}/slots               |
|  - Web UI: /ui                                                    |
+--------------------------------+----------------------------------+
                                 | spawns on demand (127.0.0.1:10001+)
                                 v
+-------------------------------------------------------------------+
|                llama-server (llama.cpp CUDA build)                |
|  - Loads GGUF + optional mmproj + optional .jinja chat template   |
|  - Dynamic --fit GPU offloading (300 MB VRAM margin)              |
+-------------------------------------------------------------------+
```

## Source Module Map

```text
src/
├── main.rs            Clap CLI parser (23 subcommands) & async Tokio entry point
├── config.rs          AppConfig, 32-entry CATALOG, model discovery, write_config(),
│                      API key & context window management (CLI + silent APIs)
├── api.rs             ApiClient, SSE streaming (stream_chat & stream_chat_with_events),
│                      waiting-reason polling, RunStats & plain/ANSI summaries
├── install.rs         GitHub release lookup, resumable HTTP Range downloads,
│                      tar.gz unpacking, gpu_on(), firewall hints, status & diag
├── monitor.rs         GPU (nvidia-smi), RAM (/proc/meminfo + RSS), disk (statvfs),
│                      slot phase/thinking/prompt inspection, load report parser
├── chat.rs            Interactive line-oriented CLI chat loop
├── analyze.rs         HTML/file article loader, CJK truncation, news analysis stream
│                      & Markdown persistence
├── ocr.rs             Image loader, JPEG EXIF orientation, separable box-blur column
│                      detection, repeat-loop detection, .tex output wrapper
├── eval.rs            2-pass speed bench, coding/chat/translation eval suites,
│                      python3 -I runner with rlimits, chrF-β2, back-translation, HTML report
├── show.rs            Activity list & base64 capture decoder (SSE & JSON bodies)
├── watch.rs           /api/events SSE watcher (modelStatus, inflight, activity) & errors
├── explain.rs         Regex error classifier with catalog-aware vision fixes
├── orphans.rs         Read-only GGUF metadata parser, SHA-256 duplicate finder,
│                      projector ownership matcher & Ollama store inspector
├── agent.rs           MCP client, x402/L402/Cashu NUT-24 terms & proofs, OptionalTip/402
│   ├── cashu.rs       External `LLM_CASHU_COMMAND` & `LLM_CASHU_BALANCE_COMMAND` runner
│   ├── guardrails.rs  Spend caps, mint/host allowlists, `agent-spend.json`, `agent-payments.jsonl`
│   ├── metrics.rs     Optional Prometheus `/metrics` endpoint (`LLM_AGENT_METRICS_ADDR`)
│   └── tests.rs       Mock MCP server tests for x402, OptionalTip, 402 retry, and caps
├── github.rs          Publishing the public key to a gist: OAuth device flow or `gh`
│                      (tests in github/tests.rs)
├── hf.rs              Hugging Face OAuth (RFC 7591 dynamic registration, PKCE, Device Flow, refresh renewal)
├── hf_advisor.rs      Local-LLM Hugging Face GGUF search planner (preserving user keywords) & repo/quant advisor
├── doctor.rs          `@doctor` chat router consulting installed Ayurveda / Chinese medicine models
├── mercari.rs         `@mercari` chat & Agent integration: `mercari-mcp` stdio client, web-search model discovery fallback, parallel photo fetch/refetch
├── identity.rs        The agent's signing key, public key file and HTTP Message Signatures
│                      (tests in identity/tests.rs)
└── tui/
    ├── mod.rs         TerminalGuard, panic hook, InputReader thread (keys + mouse), tokio::select! loop,
    │                  interactive suspend/resume for sudo modprobe
    ├── app.rs         App state, Tab/InputMode/Modal enums, key & mouse gating, managed server
    │                  child lifecycle, async task orchestration & unit tests
    ├── event.rs       AppEvent enum bridging terminal input, timers & async streams
    ├── text.rs        Unicode/CJK display width, wrapping, truncation, TextInput & tests
    ├── ui.rs          Palette, responsive top/bottom chrome, tab dispatch & modals
    └── tabs/
        ├── mod.rs
        ├── dashboard.rs     Tab 1: status, warnings, resource gauges, loaded models, logs
        ├── models.rs        Tab 2: Installed / Catalog / HuggingFace (+ AI Advisor) / Cleanup sub-views + job strip
        ├── chat.rs          Tab 3: streaming transcript, collapsible details/reasoning (`R`), multi-session (`n`/`[`/`]`/`H`), Mercari overview, clickable URL hitboxes, composer
        ├── logs.rs          Tab 4: Watch / Errors / History-Show split pane
        ├── analyze_ocr.rs   Tab 5: Analyze & OCR forms + live streaming output viewers
        ├── bench_eval.rs    Tab 6: Bench results + Eval config/progress/tables/step bar
        ├── settings.rs      Tab 7: API key controls & read-only env/paths table
        └── agent.rs         Tab 8: a site's tools, calls, payment terms & invoice QR code

docs/
└── assets/                README screenshots (`*.png`) and demo recordings (`demo.gif`, `demo.mp4`)
```

## On-Disk State Layout

```text
$LLM_HOME/ (default: ~/llm)
├── bin/
│   ├── llama-swap              llama-swap binary
│   └── .swap-tag               installed llama-swap release tag
├── llama.cpp/
│   ├── llama-server            llama.cpp CUDA binary (+ runtime libs)
│   └── .tag                    installed llama.cpp release tag
├── models/                     default model directory if ~/.cache/llama does not exist
├── config.yaml                 auto-generated by write_config() (rewritten on start/rescan)
├── config.custom.yaml          optional user override (never overwritten)
├── models.txt                  tab-separated index: <id>\t<file>\t[vision]
├── catalog.txt                 pipe-separated dump of the 32 built-in CATALOG entries
├── default-model               current default model ID
├── ctx.conf                    per-model context overrides: "<id> <tokens>"
├── api-key                     Bearer token (chmod 0600)
├── agent-key.json              the agent's private signing key (chmod 0600)
├── agent-keys-public.json      its public key (JWK Set), ready to publish
├── agent-address               https address where that file is published
├── agent-gist.json             the gist that holds it, updated when the key changes
├── agent-spend.json            persisted UTC daily spend totals for autonomous guardrails
├── agent-payments.jsonl        redacted JSONL audit log of 402/tip decisions
├── github-token.json           GitHub sign-in for gists (chmod 0600), until sign-out
├── hf-client.json              cached RFC 7591 dynamic OAuth client registration (chmod 0600)
├── hf-token.json               Hugging Face OAuth token (chmod 0600), until `llm hf logout`
├── no-key                      presence disables API key auth
├── analyses/
│   └── analysis_YYYYMMDD_HHMMSS.md
└── evals/
    └── YYYYMMDD_HHMMSS/
        ├── results.json
        └── report.html
```

## Backend / TUI Separation

While the TUI is running in alternate-screen/raw mode, any direct write to `stdout`/`stderr` corrupts the rendered frame. Shared backend modules therefore expose two parallel layers:

- **CLI wrappers (`cmd_*`)**: preserve exact terminal output, ANSI styling, and interactive prompts for all existing non-TUI commands.
- **Silent / structured / channel-emitting APIs**: return typed structs or push events over `tokio::sync::mpsc` / callbacks without calling `println!`, `eprintln!`, `say()`, `warn()`, `fail_line()`, or `StatusLine`:
  - `config.rs`: `read_ctx_map()`, `set_ctx()`, `set_default_model()`, `apply_key_action()`, `list_installed_models_detailed()`.
  - `explain.rs`: `explain_failure()` returning `FailureExplanation`.
  - `api.rs`: `stream_chat_with_events()` emitting `StreamEvent` + `format_summary_plain()`.
  - `install.rs`: `gather_status()`, `fetch_diag()`, `firewall_blocked_hint()`, `is_nvidia_uvm_loaded()`, and `*_progress()` functions emitting `ProgressMsg`.
  - `monitor.rs`: `MonitorCollector` (runs `nvidia-smi`, `/proc/meminfo`, `/proc/*/status`, `dir_size`, and `statvfs` inside `tokio::task::spawn_blocking`, maintains `/api/events` inflight map, aborts follower on `Drop`).
  - `orphans.rs`: `analyze_cleanup()` returning `CleanupReport`.
  - `show.rs`: `fetch_recent_conversations()`, `fetch_conversation_detail()`.
  - `watch.rs`: `stream_watch_events()` emitting `WatchEntry`, `fetch_errors()` returning `Vec<ErrorEntry>`.
  - `analyze.rs`: `run_analyze_streaming()` emitting `AnalyzeEvent`.
  - `ocr.rs`: `run_ocr_streaming()` emitting `OcrEvent` (image prep offloaded to `spawn_blocking`).
  - `eval.rs`: `run_bench_streaming()` emitting `BenchEvent`, `run_eval_streaming()` emitting `EvalEvent` with `cancel_rx` (`oneshot`) and `step_rx` (`mpsc`).
  - `agent.rs`: `Client::connect()`, `Client::call()` returning a typed `Reply`, `pay_and_call()` emitting `AgentEvent`.

## TUI Runtime Architecture

- **Terminal safety:** `TerminalGuard` enters raw mode + alternate screen on creation and restores both (plus cursor visibility) on `Drop`. A chained panic hook performs best-effort restoration even on panics.
- **Pauseable input reader:** `InputReader` polls `crossterm::event` on a dedicated `std::thread` (50 ms timeout) controlled by `stop` and `paused` `AtomicBool`s plus an acknowledgement channel, avoiding the need for `crossterm`'s `event-stream` feature.
- **Event loop:** `src/tui/mod.rs` drives rendering and state updates from one `tokio::select!` loop combining `AppEvent` channel receives (draining bursts before redraw), a 120 ms UI/spinner tick, and a 2 s status/refresh tick. Dedicated background tasks push `MonitorSnapshot` every 2 s and stream `/api/events` into `Logs -> Watch`.
- **Mode gating (`InputMode`):**
  - `Modal` captures all keys (`Esc` closes; `Enter`/`y`/`n` confirms; `CtxEdit` edits input; list/text modals scroll).
  - `Editing` sends all printable characters directly to the active text widget (`Models` filter, `Chat` composer, `Analyze/OCR` and `Agent` fields) so typing `q`, `1`–`8`, `j`, `k`, or `?` never triggers navigation or quits. `Esc` returns to `Normal` (or cancels an active Chat stream).
  - `Normal` handles global navigation (`1`–`8`, `Tab`/`Shift+Tab`, `?`, `q`) and delegates remaining keys to the active tab.
  - `Ctrl+C` always requests clean shutdown.
- **Managed `llama-swap` lifecycle:** Starting the server from the TUI spawns `llama-swap` with `stdout`/`stderr` piped into an in-app ring buffer (`VecDeque<String>`, max 300 lines) and `kill_on_drop(true)`. On stop or exit, the TUI sends `SIGTERM`, waits up to 5 s, and then kills the child.
- **Interactive `sudo` handling:** When starting the server from the TUI while `nvidia_uvm` is unloaded, a confirmation modal offers to suspend the TUI (pause `InputReader`, leave alternate screen, disable raw mode), run `install::gpu_on()` interactively so `sudo` prompts behave normally, resume/clear the TUI, and then launch `llama-swap`. `run_install_progress()` never invokes `sudo` directly.
- **Responsive layout & CJK text:** Widths `< 100` columns collapse side-by-side gauges and split panes into stacked layouts, and widths `< 108` shorten tab labels (usable down to `80x24`). `src/tui/text.rs` calculates East Asian wide/combining display widths so wrapping, truncation, and cursor placement stay aligned for Japanese/Chinese/Korean text.

## Agent Payments (`src/agent.rs`)

- **Protocol:** `mcp-open-access` `0.6.0` supporting x402 v2 (`exact` on `lnbtc`), L402, and Cashu NUT-24 (`X-Cashu`, `OptionalTip` via `X-Payment-Tip: optional` + `POST /tip`).
- **Flow:** Interactive mode prompts `y/N` before paying. Autonomous mode (`LLM_AUTO_PAY_402` / `LLM_AUTO_TIP`, default `false`) enforces `Guardrails` (per-request, per-session, UTC daily cap in `agent-spend.json`, `LLM_ALLOWED_MINTS`, `LLM_ALLOWED_HOSTS`) before invoking `LLM_CASHU_COMMAND` or `LLM_PAY_COMMAND`, retries `402` at most once (never double-paying on `5xx`), and records redacted decisions in `agent-payments.jsonl` and optional Prometheus `/metrics` (`LLM_AGENT_METRICS_ADDR`).
- **No keys:** the app holds no money or wallet keys; all wallet execution is delegated to external commands (`LLM_PAY_COMMAND`, `LLM_CASHU_COMMAND`, `LLM_CASHU_BALANCE_COMMAND`) without a shell.

## Agent Identity (`src/identity.rs`)

- **Signature:** Ed25519 HTTP Message Signatures (RFC 9421) with the tag `web-bot-auth`, over the site's address, the agent's address and the body's digest, good for five minutes and with a new nonce each time. So a signature can't be moved to another site, agent or call.
- **Every request is signed** when signing is on, payment proofs included. `Signing::Bad` flips one bit, to see a site refuse it.
- **Check:** the site's answer is read from `_meta["<site>/identity"]`. The tests hold the signature against `mcp-open-access`' own check, which Agent News runs.

- **Publishing (`src/github.rs`):** GitHub's OAuth device flow with the `gist` scope and no client secret, or `gh auth token` when no client ID is set. What goes up is rebuilt from the four public fields of a key, so nothing else in the file on disk can be published. The address is the gist's raw address without its revision, so it always gives the newest file. Release builds talk to `github.com` and `api.github.com` only; debug builds take a stand-in from `LLM_TEST_GITHUB`.

## Config Generation (`src/config.rs::write_config`)

Uses a raw string literal (`r#"..."#`) to preserve YAML indentation under `macros:` and `server: >-`, and applies these rules per discovered `.gguf` (skipping `blobs/`, `manifests/`, `metadata/` and `mmproj*` files):

- **Model IDs:** lowercase filename without `.gguf`, replacing runs outside `[a-z0-9._-]` with `-` (appending `-2` on collisions).
- **Base command:** `${server}` (`llama-server --port ${PORT} --host 127.0.0.1 --jinja --fit-target 300`), `--ctx-size` (default `16384` or `ctx.conf` override), `--cache-type-k q8_0 --cache-type-v q8_0`.
- **Vision pairing:** matches `mmproj*` in the same folder by normalized base stem (or sole main model in a subfolder), preferring `q8_0` > `f16` > `bf16` > `f32`. Adds `--no-mmproj-offload` when `model + mmproj >= 2.6 GB`.
- **Chat templates:** attaches matching `*.jinja` files from the same directory via `--chat-template-file`.
- **Family tuning:**
  - `qwen3.5` / `qwen3.6` / `qwen4`: `--temp 1.0 --top-p 0.95 --top-k 20 --presence-penalty 1.5` plus `filters.setParamsByID` defining `${MODEL_ID}` (`enable_thinking: true`) and `${MODEL_ID}:fast` (`enable_thinking: false`).
  - `gemma-4`: `--temp 1.0 --top-p 0.95 --top-k 64`.
  - `glm-ocr`: `--temp 0 --top-k 1 --dry-multiplier 0.8 --dry-allowed-length 4 --n-predict 4096`.
  - `hy-mt*`: `--temp 0.7 --top-p 0.6 --top-k 20 --repeat-penalty 1.05`.
  - `*embedding*`: `--embeddings --pooling last --batch-size 8192 --ubatch-size 8192`.
  - `*reranker*`: `--reranking --batch-size 8192 --ubatch-size 8192`.
  - MoE (`-a*b`, `gemma-4-26b`, `gpt-oss`): `--batch-size 2048 --ubatch-size 1024`.
- **Custom override:** If `~/llm/config.custom.yaml` exists, `active_config_path()` launches `llama-swap` with it instead of overwriting it.

## OCR & Eval Pipelines

- **OCR (`src/ocr.rs`):** Reads JPEG EXIF orientation (`0x0112`) and rotates/flips accordingly. With `--split auto`, downscales a grayscale thumbnail (max 1000 px), estimates paper background via separable box blur (`r = 25`), detects low-ink vertical gaps across 3%–97% height (min width 2%, min separation 20%), and crops overlapping column slices (1% padding, max side 2048 px) encoded as PNG data URIs. Strips markdown fences, detects 9x repeating tail loops (chunk lengths 2–40 chars) or `predicted_n >= max_tokens`, and wraps output in a `article` LaTeX preamble when `-o` ends with `.tex`.
- **Eval (`src/eval.rs`):** Runs 5 coding tasks, 5 chat tasks, and 3 sentences per translation pair (8 default pairs: `ja-en`, `es-en`, `pt-en`, `zh-en`, `ja-th`, `es-km`, `fr-vi`, `hi-de`).
  - Coding tests execute `python3 -I -c ...` in a throwaway temp dir with cleared env (`PATH=/usr/bin:/bin`), `RLIMIT_CPU=10 s`, `RLIMIT_AS=1 GB`, `RLIMIT_FSIZE=1 MB`, and a 15 s wall-clock timeout (skip with `--no-run`).
  - Translation scores use character n-gram `chrF` (n = 1..=6, β = 2) against references for `en`/`de` and via a back-translation pass to English (using `--judge` or the tested model) for other targets, plus target script regex checks.
  - Persists `results.json` incrementally after every item and writes `report.html` even on cancellation (`Ctrl+C` or TUI `Esc`).
