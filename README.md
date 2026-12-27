<div align="center">

# llama-cockpit

**A single-binary Rust CLI & full-screen TUI cockpit for running local LLMs, vision OCR, domain chat agents, and MCP tools.**

Manage [`llama.cpp`](https://github.com/ggml-org/llama.cpp) and [`llama-swap`](https://github.com/mostlygeek/llama-swap), search Hugging Face with a local AI advisor, chat with persistent memory and `@mercari` / `@doctor` agents, OCR documents to LaTeX, benchmark speed, run quality evals, and interact with paid MCP services — all from one terminal binary (`llm`).

[![Rust](https://img.shields.io/badge/built%20with-Rust%202024-orange?logo=rust)](Cargo.toml)
[![Platforms](https://img.shields.io/badge/platforms-Linux%20%C2%B7%20macOS%20%C2%B7%20FreeBSD%20%C2%B7%20Windows-informational)](#requirements)
[![TUI](https://img.shields.io/badge/TUI-Ratatui-39c5cf)](#interactive-tui-llm-tui)
[![License](https://img.shields.io/badge/license-Apache--2.0-green)](LICENSE)

[Why llama-cockpit?](#why-llama-cockpit) · [Tour](#tour-of-the-cockpit) · [Major Features](#major-features) · [Quick Start](#quick-start) · [TUI Tabs](#interactive-tui-llm-tui) · [CLI Reference](#cli-reference) · [Docs](#documentation)

<br>

![llama-cockpit interactive TUI walkthrough](docs/assets/demo.gif)

*<sub>Captured from the real <code>llm tui</code> binary against an isolated mock <code>llama-swap</code> server with sample data.</sub>*

</div>

---

## Why `llama-cockpit`?

Running local models shouldn't mean juggling Docker compose files, fragile Python virtualenvs, hand-edited YAML configs, and five terminal tabs just to see whether a model fits in VRAM.

`llama-cockpit` compiles down to a **single native binary** (`llm`) with both a full-screen **8-tab Ratatui TUI** and a scriptable **CLI**:

- **Zero-boilerplate setup** — `llm install` fetches the latest `llama.cpp` (CUDA on Linux) and `llama-swap`, generates an API key, checks `nvidia_uvm`, and downloads a ready-to-run default model.
- **On-demand model switching** — serve multiple GGUFs behind one OpenAI-compatible LAN endpoint (`http://<lan-ip>:9931/v1`) and built-in web UI (`/ui`), with automatic idle unloading.
- **Smart defaults, zero lock-in** — auto-pairs `mmproj` vision projectors, Jinja chat templates, Q8_0 KV cache, and family-specific sampling flags, while leaving `~/llm/config.custom.yaml` untouched whenever you want to hand-tune.
- **More than a model runner** — includes persistent hybrid memory (SQLite FTS5 + `qwen3-embed`), Hugging Face AI model search, `@mercari` & `@doctor` chat agents, OCR-to-LaTeX, quality evals, and an MCP client with HTTP `402` (x402 / L402 / Cashu) payments and Web Bot Auth identity.

---

## Tour of the Cockpit

### 1. Live Telemetry Dashboard
Monitor server state, `llama.cpp` / `llama-swap` versions, API key status, GPU/RAM/Disk gauges, active slot phase (`READING` / `THINKING` / `WRITING`), live `tok/s`, GPU layer offload, KV cache footprint, and spare VRAM headroom at a glance.

![llama-cockpit Dashboard](docs/assets/dashboard.png)

### 2. Curated Catalog, Installed Models & Hugging Face AI Advisor
Browse the **32-model curated catalog** (Qwen3.5/3.6, Gemma 4, GPT-OSS, Devstral, Phi-4, Hy-MT2, PLaMo-3, Swallow, Shizhen, GLM-OCR, embeddings, and rerankers), manage installed GGUFs and `mmproj` vision projectors, or search **Hugging Face** directly in the TUI with an **AI Advisor** that preserves your keywords and recommends the best repo and quant for your hardware.

![Curated 32-model catalog](docs/assets/models.png)

<table>
  <tr>
    <td width="50%"><img src="docs/assets/models-installed.png" alt="Installed models list" /></td>
    <td width="50%"><img src="docs/assets/models-hf.png" alt="Hugging Face GGUF search and AI Advisor" /></td>
  </tr>
  <tr>
    <td align="center"><sub><b>Installed Models</b> — spot <code>vision</code> / <code>+avail</code> projectors, edit ctx (<code>c</code>), set default (<code>d</code>)</sub></td>
    <td align="center"><sub><b>Hugging Face + AI Advisor</b> — keyword-preserving GGUF search &amp; auto-paired <code>mmproj</code></sub></td>
  </tr>
</table>

### 3. Streaming Chat, Domain Agents & Persistent Memory
Chat in the terminal with CJK-safe wrapping, collapsible reasoning (`R`), instant thinking toggle (`t` or `:fast`), multi-chat sessions (`n`/`/new`, `[`/`]`, `H`/`/history`, `E`/`/export`), clickable URLs, persistent memory (`/remember`, `/memories`, `/forget`, `/memory`), and built-in `@mercari` and `@doctor` agents.

![llama-cockpit Streaming Chat](docs/assets/chat.png)

### 4. Request Inspector & Plain-English Error Diagnostics
Inspect live `/api/events` streams, browse full captured prompts, reasoning, and answers in a split pane, and diagnose failed requests with human-readable **Why & Fix** suggestions.

<table>
  <tr>
    <td width="50%"><img src="docs/assets/logs.png" alt="Request history and detail split pane" /></td>
    <td width="50%"><img src="docs/assets/logs-errors.png" alt="Plain-English error diagnostics" /></td>
  </tr>
  <tr>
    <td align="center"><sub><b>History &amp; Show</b> — full captured prompts, reasoning, and answers</sub></td>
    <td align="center"><sub><b>Errors</b> — human-readable Why &amp; Fix hints for failed requests</sub></td>
  </tr>
</table>

### 5. Speed Benchmarks & Quality Evaluations
Run cold + warm 2-pass speed benchmarks (`tok/s` for prompt reading and token generation) or launch coding, chat, and translation (`chrF-β2`) eval suites that export self-contained HTML reports — even when cancelled early.

![llama-cockpit Speed Benchmark](docs/assets/bench.png)

### 6. MCP Agent, HTTP 402 Payments & Web Bot Auth
Discover and call MCP tools, read paid news feeds with optional Cashu auto-tipping (`w` toggles `Tools` / `News Reader`), sign requests with Ed25519 Web Bot Auth (`RFC 9421`), and pay HTTP `402` challenges (x402 v2, L402, Cashu NUT-24) under strict per-request, per-session, and UTC daily spend guardrails.

![llama-cockpit Agent tab](docs/assets/agent.png)

---

## Major Features

- **Automatic Lifecycle & LAN Serving**
  - Installs and updates `llama.cpp` and `llama-swap` into `~/llm`, manages `nvidia_uvm` safely (with interactive `sudo` prompt inside the TUI), warns on port conflicts (e.g. ComfyUI `:8188`) or firewall blocks, and manages LAN Bearer API keys.
  - Exposes an OpenAI-compatible `/v1` API and `/ui` web interface with per-model context windows (`>= 2048`), Q8_0 KV cache, and automatic idle unloading (`LLM_TTL`).

- **32-Model Curated Catalog & Hugging Face AI Advisor**
  - Resumable HTTP `Range` downloads, RAM requirement warnings, one-flag `--vision` (`mmproj`) pairing, and model-family sampling presets.
  - **Hugging Face Search & OAuth (`llm hf login`):** Search Hugging Face GGUF repos directly in `2:Models -> HuggingFace`, let your local LLM recommend the best repo/quant (`AI Advisor`), auto-pair `mmproj` vision files, and authenticate via OAuth Device Flow or token for gated/private models.

- **Streaming Chat, `@mercari` / `@doctor` Agents & Persistent Memory**
  - **Multi-chat & ergonomics:** Save/switch/export sessions (`n`, `[`/`]`, `H`, `E`), retry turns (`r`), toggle reasoning (`R`) or `:fast` mode (`t`), scroll with mouse wheel, and left-click URLs to open them in your browser.
  - **`@mercari`:** Connects a local ~2B model to the bundled `mercari-mcp` stdio MCP server (`mercari_search`, `mercari_get_item`), with automatic DuckDuckGo web-search fallback when descriptive queries return 0 direct hits, rendering product cards with thumbnails and clickable links.
  - **`@doctor`:** Routes health and traditional medicine questions to installed Ayurveda and Chinese medicine GGUF models.
  - **Persistent Local Memory (`llm memory`):** Stores facts and preferences in SQLite (`memory.db`) using hybrid FTS5 full-text + `qwen3-embed` vector semantic search, with automatic memory recall in Chat (`/remember`, `/memories`, `/forget`, `/memory`).
  - **Optional Avatar / Video Maker bridge:** Streams spoken chat turns over WebSocket (`ws://127.0.0.1:3000/ws/speak`) when enabled.

- **Vision OCR-to-LaTeX & Article Analysis**
  - `llm ocr`: EXIF orientation correction, separable box-blur automatic column splitting, repeat-loop detection, `text` / `formula` / `table` / `latex` modes, crop support, and standalone `.tex` output.
  - `llm analyze`: Fetches articles from URLs or files and streams structured 6-section Markdown analyses saved under `~/llm/analyses/`.

- **Benchmarks, Quality Evals & Observability**
  - 2-pass speed benchmarks (`llm bench`) plus coding (`python3 -I` with `rlimit` bounds, or `--no-run`), chat, and 8-pair translation (`chrF-β2` + back-translation) suites exporting `results.json` and `report.html`.
  - Live GPU/RAM/Disk gauges, `/api/events` watcher, split-pane capture inspector (`llm show`), plain-English error classifier (`llm errors`), and strictly **read-only** duplicate/orphan GGUF cleanup (`llm cleanup`).

- **MCP Client, HTTP 402 Payments & Web Bot Auth**
  - Supports `x402` v2 (`exact` on `lnbtc`), `L402`, and `Cashu` NUT-24 (`X-Cashu`, `OptionalTip`) via `mcp-open-access`, plus a built-in CDK Cashu wallet (`llm agent cashu`) and standalone `llm pay402` (`402` / `pay`) TUI client.
  - Ed25519 HTTP Message Signatures (`RFC 9421`, `web-bot-auth`) with optional GitHub Gist public-key publishing (`llm agent identity publish`).
  - Strict guardrails for autonomous mode (`--auto-pay-402`, `--auto-tip`): per-request, per-session, and UTC daily satoshi caps (`agent-spend.json`), mint/host allowlists, single-retry on `402`, and redacted audit logging (`agent-payments.jsonl`).

---

## Quick Start

### 1. Install or build

Download a prebuilt binary from [GitHub Releases](https://github.com/alexandre-k/llama-cockpit/releases) (`tui` or `headless` for Linux, macOS, FreeBSD, or Windows), or build from source:

```bash
git clone https://github.com/alexandre-k/llama-cockpit.git
cd llama-cockpit
cargo build --release
cp target/release/llm ~/.local/bin/llm
```

*(Ensure `~/.local/bin` is on your `PATH`, or run `cargo install --path .`.)*

### 2. First-time setup

```bash
llm install            # downloads llama.cpp, llama-swap, generates API key, and adds Qwen3.5-4B
```

### 3. Launch the cockpit

```bash
llm tui                # open the full-screen 8-tab interactive dashboard
```

Or run headless from the CLI:

```bash
llm start              # start llama-swap + live request watcher (Ctrl+C stops both cleanly)
llm models             # list installed GGUF models and IDs
llm chat               # start a streaming terminal chat
```

### 4. Connect external OpenAI-compatible apps

- **API Base URL:** `http://<lan-ip>:9931/v1` (or `http://127.0.0.1:9931/v1` locally)
- **Built-in Web UI:** `http://<lan-ip>:9931/ui`
- **Model IDs:** anything listed by `llm models` (append `:fast` on Qwen3.5/3.6 models to disable thinking)
- **API Key:** contents of `~/llm/api-key` (`Authorization: Bearer <key>`), or run `llm key off` on a trusted LAN

---

## Interactive TUI (`llm tui`)

Jump straight to any tab with `llm tui --tab dashboard|models|chat|logs|analyze|bench|settings|agent`.

| Tab | View | Key Highlights |
| --- | --- | --- |
| `1` | **Dashboard** | Status card, warnings strip, live GPU/RAM/Disk gauges, loaded model telemetry & VRAM headroom, Start/Stop/Install/Update/Diag (`s`/`S`/`x`/`I`/`u`/`d`/`l`/`r`) |
| `2` | **Models** | `Installed` (`d` default, `c` ctx, `v` missing `mmproj`), `Catalog` (`/` filter, `v` `--vision`, `Enter`/`a` download, `4` `add-4b`), `HuggingFace` (`/` search GGUF, AI Advisor `r`/`t`, auto-pairs `mmproj`), `Cleanup` (read-only + suggested `mv` modal) |
| `3` | **Chat** | Streaming chat, `@mercari` & `@doctor` mentions, `/remember` memory recall, multi-chat (`n`/`[`/`]`/`H`/`E`), model picker (`m`), `:fast` toggle (`t`), collapsible details/reasoning (`R`), clickable URLs |
| `4` | **Logs** | `w` live Watch (`p` pause, `Enter` inspect `#ID`), `e` Errors (`W` watch, `+/-` limit), `h` History/Show split pane (`Space` focus, `F` follow, `H` history, `R` reasoning) |
| `5` | **Analyze/OCR** | Streaming article analysis and OCR forms (`text`/`formula`/`table`/`latex`) with column split, crop, repeat-loop warnings, and `.tex` export |
| `6` | **Bench/Eval** | 2-pass speed benchmark + multi-model/pair quality eval runner with `--judge`, `--fast`, `--no-run`, `--step` pause bar, and graceful cancel that still writes `report.html` |
| `7` | **Settings** | API key status/reveal/on/off/rotate (with confirmations), browser command (`b`), effective environment/paths table, and config regeneration (`r`) |
| `8` | **Agent** | MCP `Tools` (`r` load, `Enter` call, `Q` QR, `p` pay), `News Reader` (`w` switch, Cashu auto-tipping), `Payment Log` (`L`), `d` discover, and Web Bot Auth identity (`g`, `P`, `a`, `s`) |

Global keys in `NORMAL` mode: `1`–`8` jump to tab · `Tab` / `Shift+Tab` cycle tabs · `?` help modal · `q` / `Ctrl+C` quit. Inside text inputs and the Chat composer, `EDIT` mode isolates all keys; press `Esc` to return to `NORMAL` mode (or cancel an active stream). See [HOWTO.md](HOWTO.md#9-tui-keybind-cheat-sheet) for the full cheat sheet.

---

## CLI Reference

<details>
<summary><b>Click to expand all CLI subcommands</b></summary>

```bash
# Lifecycle & Server
llm                          # install llama.cpp + llama-swap (skips existing)
llm install                  # first-time install
llm update                   # update llama.cpp and llama-swap (--update alias also works)
llm start [--update]         # run llama-swap + live request watcher (Ctrl+C stops both cleanly)
llm status                   # show versions, model count, default, server status, disk use
llm diag                     # inspect recent ggml-org/llama.cpp Linux release assets
llm key [show|on|off|new]    # manage API key for network access

# Models & Hugging Face
llm models                   # list detected GGUF models and IDs
llm add [NAME] [--vision]    # list or download recommended models (32-entry catalog)
llm add-4b                   # shortcut: add qwen3.5-4b
llm default NAME             # set the default model for analyze/chat
llm ctx [MODEL SIZE|default] # view or change context window (default 16384, min 2048)
llm cleanup                  # inspect unused/duplicate GGUF & projector files (deletes nothing)
llm hf login [--token TOKEN] # sign in to Hugging Face (OAuth Device Flow or token)
llm hf status|logout         # show or remove Hugging Face token (~/llm/hf-token.json)

# Chat, Memory, OCR & Analysis
llm chat [NAME] [--fast]     # interactive chat (/fast, /think, /reset, /stats, exit)
llm memory add TEXT [--tags] # save a fact or preference into memory.db
llm memory search QUERY      # hybrid FTS5 + qwen3-embed semantic search
llm memory list|forget|reindex|clear
llm analyze FILE|URL [--lang ja] [--fast] [--model NAME] [--show-thinking] [--host HOST:PORT]
llm ocr IMAGE [--mode text|formula|table|latex] [--split auto|none|0.33,0.66] [--crop X,Y,W,H] [--model NAME] [--max-tokens 4096] [-o out.tex]

# Monitoring, Benchmarks & Evals
llm monitor [--once]         # live dashboard: loaded model, tok/s, context, GPU/RAM/disk
llm bench [NAME]             # measure prompt-reading and generation speed (2 passes)
llm eval [all|coding|chat|translation] [--models a,b] [--judge M] [--pairs ja-en] [--fast] [--step] [--no-run]
llm show [ID|last] [--follow] [--no-history] [--no-reasoning] [--history]
llm watch                    # live request log stream
llm errors [--last N] [--watch] # recent failed requests with explanations and fixes

# MCP Agent, Payments & Identity
llm agent tools              # list an MCP site's tools and prices (default: Agent News)
llm agent call TOOL [JSON]   # call one; pay 402 challenges interactively or within guardrails
llm agent tip [SATS]         # thank Agent News with a small x402 tip
llm agent discover URL       # probe an endpoint for MCP / HTTP 402 / Cashu support
llm agent cashu balance|deposit|claim|receive
llm agent identity new|publish|disable|sign-out|show|address|check
llm agent --sign|--no-sign tip # override LLM_AGENT_SIGN per call
llm pay402 [URL]             # standalone multi-protocol HTTP 402 TUI client (aliases: 402, pay)

# Interactive Cockpit
llm tui [--tab TAB]          # full-screen interactive Ratatui dashboard covering all commands
```

</details>

<details>
<summary><b>Click to expand environment variables</b></summary>

| Variable | Default | Purpose |
| --- | --- | --- |
| `LLM_HOME` | `~/llm` | Root directory for binaries, config, API key, memory, chats, analyses, and eval reports. |
| `LLM_MODELS` | `~/.cache/llama` if it exists, else `$LLM_HOME/models` | Directory scanned for GGUF models and `mmproj` files. |
| `LLM_HOST` | `0.0.0.0` | Listen address passed to `llama-swap`. |
| `LLM_PORT` | `9931` | Listen port for `llama-swap`. |
| `LLM_NO_KEY` | unset | Non-empty disables API key authentication. |
| `LLM_TTL` | `900` | Idle model unload timeout in seconds (`0` disables unloading). |
| `LLM_CAPTURE_MB` | `64` | In-memory request/response capture buffer size in MB (for `llm show`). |
| `LLM_LOGLEVEL` | `warn` | `llama-swap` log level. |
| `LLM_UNLOAD_NVIDIA_DRM` | unset (`0`) | Opt-in (`1`) for hybrid/Sway setups: runs `sudo modprobe -r nvidia_drm nvidia_modeset` when loading `nvidia_uvm`. |
| `LLM_AGENT_SITE` | `https://news.packetwraith.site/mcp` | MCP address that `llm agent` and the Agent tab call. |
| `LLM_PAY_NETWORK` | `testnet3` | Where x402 payments are made: `testnet3` (test money) or `mainnet` (real bitcoin). |
| `LLM_GITHUB_CLIENT_ID` | unset | Public client ID of the OAuth app used to publish the agent's key to a gist. Unset: uses `gh` CLI sign-in. |
| `LLM_AGENT_SIGN` | `false` | Opt-in persistent toggle for Web Bot Auth request signing (`--sign` / `--no-sign` overrides per call). |
| `LLM_HF_CLIENT_ID` | unset | Optional override client ID; when unset, `llm hf login` auto-registers via RFC 7591 (`~/llm/hf-client.json`). |
| `HF_TOKEN` | unset | Optional Hugging Face token fallback (after `~/llm/hf-token.json`, before `~/.cache/huggingface/token`). |
| `LLM_PAY_COMMAND` | unset | Wallet command that pays a Lightning invoice and prints the preimage (`{invoice}` placeholder). Unset: pay by hand with a QR code. |
| `LLM_CASHU_COMMAND` | unset | External command that mints/splits a Cashu token (`cashuA`/`cashuB`) to stdout (`{mint}`, `{amount}`, `{unit}`, `{request}`). |
| `LLM_CASHU_BALANCE_COMMAND` | unset | Optional read-only command printing current Cashu wallet balance in sats to stdout for TUI/metrics observability. |
| `LLM_AUTO_PAY_402` | `false` | Opt-in: auto-pay mandatory HTTP `402` challenges within guardrails and retry at most once (never double-pays on `5xx`). |
| `LLM_AUTO_TIP` | `false` | Opt-in: automatically send voluntary Cashu tips on `200 OK` + `X-Payment-Tip: optional` responses without prompting. |
| `LLM_MAX_SATS_PER_REQUEST` | `5` | Maximum satoshis allowed per single autonomous payment or tip. |
| `LLM_MAX_SATS_PER_SESSION` | `100` | Maximum satoshis allowed per session. |
| `LLM_MAX_SATS_PER_DAY` | `500` | Maximum satoshis allowed per UTC day (persisted in `$LLM_HOME/agent-spend.json`). |
| `LLM_ALLOWED_MINTS` | unset | Comma-separated Cashu mint URL allowlist; any unlisted mint is refused. |
| `LLM_ALLOWED_HOSTS` | `LLM_AGENT_SITE` host | Comma-separated host allowlist for autonomous payments. |
| `LLM_AGENT_METRICS_ADDR` | unset | Optional listen address (e.g. `127.0.0.1:9932`) exposing Prometheus `/metrics` for agent spend. |

</details>

---

## Requirements

- **Primary Inference Target:** Linux (`x86_64`) with NVIDIA GPU + CUDA driver (`nvidia-smi` / `nvidia_uvm`)
- **Prebuilt Releases:** Linux (`x86_64`), macOS (`x86_64`, `arm64`), FreeBSD (`x86_64`), and Windows (`x86_64`) in both `tui` and `headless` (`--no-default-features`) variants
- **Build from Source:** Rust toolchain (`edition = "2024"`)
- **Runtime (optional):** `python3` for executing generated unit tests during `llm eval` coding suites (pass `--no-run` to skip execution); `pdflatex` if compiling `.tex` OCR output

`llama.cpp` and `llama-swap` release binaries are downloaded automatically into `~/llm` by `llm install`.

## Security & Operational Notes

- **Eval sandbox:** `llm eval` runs model-generated Python locally via `python3 -I` with basic Unix `rlimit` bounds (10 s CPU, 1 GB address space, 1 MB file size) and a 15 s wall-clock timeout — not a full container or VM sandbox. Pass `--no-run` (or toggle `N` in the TUI) for untrusted outputs.
- **Hand-tuning:** Copy `~/llm/config.yaml` to `~/llm/config.custom.yaml` to keep manual overrides; `config.custom.yaml` is never overwritten.
- **Secrets:** Never commit `~/llm/api-key`, `~/llm/agent-key.json`, `~/llm/github-token.json`, `~/llm/hf-token.json`, `~/llm/config.yaml`, `~/llm/memory.db`, or `~/llm/evals/`.
- **Payments:** The app holds no custodial wallet key by default. It runs `LLM_PAY_COMMAND` or `LLM_CASHU_COMMAND` only after you confirm `y` on the amount, network, and receiver — or when you explicitly opt into autonomous mode (`LLM_AUTO_PAY_402` / `LLM_AUTO_TIP` / `--auto-pay-402` / `--auto-tip`) subject to strict per-request, per-session, per-day, mint, and host guardrails. All autonomous decisions are appended (with tokens/preimages/keys redacted) to `~/llm/agent-payments.jsonl`. The agent's private signing key stays in `~/llm/agent-key.json` (`0600`) and is never shown or uploaded.
- **Read-only cleanup:** `llm cleanup` (and the TUI Cleanup view) never deletes files automatically.

## Documentation

- [HOWTO.md](HOWTO.md) — task-oriented guides (setup, LAN access, TUI keybinds, OCR, evals, agent payments, troubleshooting)
- [ARCHITECTURE.md](ARCHITECTURE.md) — system design, module map, TUI runtime architecture, config generation, OCR & eval pipelines
- [STATUS.md](STATUS.md) — current release state, feature coverage matrix, verification results, and known limitations
- [docs/PAY402.md](docs/PAY402.md) — multi-protocol HTTP 402 client (`llm pay402`) details

## License

Licensed under the [Apache-2.0](LICENSE) License.
