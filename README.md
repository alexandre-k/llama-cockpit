<div align="center">

# llama-cockpit

**A single-binary Rust CLI & full-screen TUI cockpit for running local LLMs on Linux + CUDA.**

Manage [`llama.cpp`](https://github.com/ggml-org/llama.cpp) and [`llama-swap`](https://github.com/mostlygeek/llama-swap), download vision-ready models, chat with collapsible reasoning, OCR documents to LaTeX, benchmark speed, run quality evals, and monitor GPU/VRAM headroom — all from one crisp terminal binary.

[![Rust](https://img.shields.io/badge/built%20with-Rust%202021-orange?logo=rust)](Cargo.toml)
[![Platform](https://img.shields.io/badge/platform-Linux%20x86__64%20%C2%B7%20CUDA-informational)](#requirements)
[![TUI](https://img.shields.io/badge/TUI-Ratatui-39c5cf)](#interactive-tui-llm-tui)
[![License](https://img.shields.io/badge/license-Apache--2.0-green)](LICENSE)

[Quick Start](#quick-start) · [Tour](#tour-of-the-cockpit) · [Features](#features) · [TUI Tabs](#interactive-tui-llm-tui) · [CLI Reference](#cli-reference) · [Docs](#documentation)

<br>

![llama-cockpit interactive TUI walkthrough](docs/assets/demo.gif)

*<sub>Watch the higher-resolution <a href="docs/assets/demo.mp4">demo.mp4</a> · Captured using the real <code>llm tui</code> binary against a local mock <code>llama-swap</code> server with sample data.</sub>*

</div>

---

## Why `llama-cockpit`?

Running local models shouldn't mean juggling Docker compose files, fragile Python virtualenvs, hand-edited YAML configs, and five terminal tabs just to see whether a model fits in VRAM.

`llama-cockpit` compiles down to a **single native binary** (`llm`) that gives you:

- **Zero-boilerplate setup** — `llm install` fetches the latest `llama.cpp` CUDA build and `llama-swap`, generates an API key, verifies `nvidia_uvm`, and downloads a ready-to-run default model.
- **On-demand model switching** — serve multiple GGUFs behind one OpenAI-compatible LAN endpoint (`http://<lan-ip>:9931/v1`) and built-in web UI (`/ui`), with automatic idle unloading.
- **Keyboard-first cockpit + scriptable CLI** — every single one of the **23 CLI subcommands** lives inside a responsive **8-tab Ratatui TUI** usable all the way down to `80×24`.
- **Smart defaults, zero lock-in** — auto-pairs `mmproj` vision projectors, Jinja chat templates, Q8_0 KV cache, and family-specific sampling flags, while leaving `~/llm/config.custom.yaml` untouched whenever you want to hand-tune.

---

## Tour of the Cockpit

### 1. Live Telemetry Dashboard
Monitor server state, `llama.cpp` / `llama-swap` versions, API key status, GPU/RAM/Disk gauges, active slot phase (`READING` / `THINKING` / `WRITING`), live `tok/s`, GPU layer offload, KV cache footprint, and spare VRAM headroom at a glance.

![llama-cockpit Dashboard](docs/assets/dashboard.png)

### 2. Curated 32-Model Catalog & Installed Models
Browse 32 curated models (Qwen3.5/3.6, Gemma 4, GPT-OSS, Devstral, Phi-4, Hy-MT2, PLaMo-3, Swallow, GLM-OCR, embeddings, and rerankers) with disk size, RAM warnings, and optional `--vision` (`mmproj`) pairing. Resumable HTTP `Range` downloads keep large pulls painless.

<table>
  <tr>
    <td width="50%"><img src="docs/assets/models.png" alt="Curated 32-model catalog" /></td>
    <td width="50%"><img src="docs/assets/models-installed.png" alt="Installed models list" /></td>
  </tr>
  <tr>
    <td align="center"><sub><b>Catalog (32 models)</b> — filter with <code>/</code>, toggle <code>--vision</code> with <code>v</code>, download with <code>Enter</code></sub></td>
    <td align="center"><sub><b>Installed Models</b> — spot <code>vision</code> / <code>+avail</code> projectors, edit ctx with <code>c</code>, set default with <code>d</code></sub></td>
  </tr>
</table>

### 3. Streaming Chat with Reasoning Controls
Chat directly in the terminal with CJK-safe wrapping, live `tok/s` and context-window tracking, collapsible reasoning blocks (`R`), and instant thinking toggle (`t` or `:fast`).

![llama-cockpit Streaming Chat](docs/assets/chat.png)

### 4. Request Inspector & Plain-English Error Explanations
Inspect live `/api/events` streams, browse full captured conversations in a split pane, and diagnose failures with catalog-aware **Why & Fix** suggestions (such as pointing straight to the exact `llm add <model> --vision` command when an `mmproj` is missing).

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
Run cold + warm 2-pass speed benchmarks (`tok/s` for prompt reading and token generation) or launch coding, chat, and translation (`chrF`) eval suites that save self-contained HTML reports — even when cancelled early.

![llama-cockpit Speed Benchmark](docs/assets/bench.png)

---

## Features

- **Automatic Lifecycle & Serving** — installs/updates `llama.cpp` (CUDA) and `llama-swap` into `~/llm`, manages `nvidia_uvm` safely (with interactive `sudo` prompt inside the TUI), warns about ComfyUI `:8188` or firewall blocks, and manages LAN Bearer API keys.
- **32-Model Curated Catalog** — resumable HTTP `Range` downloads, RAM requirement warnings, one-flag `--vision` (`mmproj`) pairing, custom per-model context windows (`>= 2048`), and model-family sampling presets.
- **Streaming Chat & Article Analysis** — CJK-safe wrapping, reasoning toggle (`:fast` / thinking on), slash commands (`/fast`, `/think`, `/reset`, `/stats`), and 6-section Markdown news analyses saved under `~/llm/analyses/`.
- **Vision & OCR-to-LaTeX Pipeline** — EXIF orientation correction, separable box-blur automatic column splitting, repeat-loop detection, modes for `text`, `formula`, `table`, and `latex`, and standalone `.tex` output wrappers.
- **Benchmarks & Quality Evals** — 2-pass speed benchmarks plus coding (isolated `python3 -I` runner with rlimits, or `--no-run`), chat, and 8-pair translation (`chrF-β2` + back-translation) suites exporting `results.json` and `report.html`.
- **Observability & Safety** — live GPU/RAM/Disk gauges, `/api/events` streaming log, captured request inspector, plain-English error classifier, and strictly **read-only** orphan/duplicate GGUF & projector cleanup reports.

---

## Quick Start

### 1. Build & install

```bash
git clone https://github.com/alexandre-k/llama-cockpit.git
cd llama-cockpit
cargo build --release
cp target/release/llm ~/.local/bin/llm
```

*(Ensure `~/.local/bin` is on your `PATH`, or run `cargo install --path .`.)*

### 2. First-time setup

```bash
llm install            # downloads llama.cpp (CUDA), llama-swap, API key, and default Qwen3.5-4B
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
| `2` | **Models** | `Installed` (`d` default, `c` ctx, `v` missing `mmproj`), `Catalog` (`/` filter, `v` `--vision`, `Enter`/`a` download, `4` `add-4b`), `HuggingFace` (`/` search GGUF, auto-pairs `mmproj` vision files), `Cleanup` (read-only + suggested `mv` modal) |
| `3` | **Chat** | Streaming chat, model picker (`m`), `:fast` toggle (`t`), collapsible reasoning (`R`), CJK-safe wrapping, `Ctrl+L` reset, `/fast` `/think` `/reset` `/stats` |
| `4` | **Logs** | `w` live Watch (`p` pause, `Enter` inspect `#ID`), `e` Errors (`W` watch, `+/-` limit), `h` History/Show split pane (`Space` focus, `F` follow, `H` history, `R` reasoning) |
| `5` | **Analyze/OCR** | Streaming article analysis and OCR forms (`text`/`formula`/`table`/`latex`) with column split, crop, repeat-loop warnings, and `.tex` export |
| `6` | **Bench/Eval** | 2-pass speed benchmark + multi-model/pair quality eval runner with `--judge`, `--fast`, `--no-run`, `--step` pause bar, and graceful cancel that still writes `report.html` |
| `7` | **Settings** | API key status/reveal/on/off/rotate (with confirmations), effective environment/paths table, and config regeneration (`r`) |
| `8` | **Agent** | Integrated News Reader (`w` to switch between `Tools` and `News Reader`, auto-tipping via Cashu within guardrails when reading news), plus MCP tool caller, x402/L402/Cashu NUT-24 payments, QR codes, and Web Bot Auth signatures |

Global keys in `NORMAL` mode: `1`–`8` jump to tab · `Tab` / `Shift+Tab` cycle tabs · `?` help modal · `q` / `Ctrl+C` quit. Inside text inputs and the Chat composer, `EDIT` mode isolates all keys; press `Esc` to return to `NORMAL` mode (or cancel an active stream). See [HOWTO.md](HOWTO.md#9-tui-keybind-cheat-sheet) for the full cheat sheet.

---

## CLI Reference

<details>
<summary><b>Click to expand all 23 CLI subcommands</b></summary>

```bash
llm                          # install llama.cpp + llama-swap (skips existing)
llm install                  # first-time install
llm update                   # update llama.cpp and llama-swap (--update alias also works)
llm start [--update]         # run llama-swap + live request watcher (Ctrl+C stops both cleanly)
llm models                   # list detected GGUF models and IDs
llm add [NAME] [--vision]    # list or download recommended models (32-entry catalog)
llm add-4b                   # shortcut: add qwen3.5-4b
llm default NAME             # set the default model for analyze/chat
llm ctx [MODEL SIZE|default] # view or change context window (default 16384, min 2048)
llm key [show|on|off|new]    # manage API key for network access
llm analyze FILE|URL [--lang ja] [--fast] [--model NAME] [--show-thinking] [--host HOST:PORT]
llm ocr IMAGE [--mode text|formula|table|latex] [--split auto|none|0.33,0.66] [--crop X,Y,W,H] [--model NAME] [--max-tokens 4096] [-o out.tex]
llm chat [NAME] [--fast]     # interactive chat (/fast, /think, /reset, /stats, exit)
llm monitor [--once]         # live dashboard: loaded model, tok/s, context, GPU/RAM/disk
llm bench [NAME]             # measure prompt-reading and generation speed (2 passes)
llm eval [all|coding|chat|translation] [--models a,b] [--judge M] [--pairs ja-en] [--fast] [--step] [--no-run]
llm show [ID|last] [--follow] [--no-history] [--no-reasoning] [--history]
llm watch                    # live request log stream
llm errors [--last N] [--watch] # recent failed requests with explanations and fixes
llm cleanup                  # inspect unused/duplicate GGUF & projector files (deletes nothing)
llm status                   # show versions, model count, default, server status, disk use
llm diag                     # inspect recent ggml-org/llama.cpp Linux release assets
llm agent tools              # list an MCP site's tools and prices (default: Agent News)
llm agent call TOOL [JSON]   # call one; if it costs money, show the terms and ask before paying
llm agent tip [SATS]         # thank Agent News with a small x402 tip
llm agent identity new       # make a signing key (standalone or GitHub-linked)
llm agent identity publish|disable|sign-out|show|address URL
llm agent identity check [--bad-signature] # does the site recognise this agent?
llm agent --sign|--no-sign tip # override LLM_AGENT_SIGN per call
llm hf login [--token TOKEN] # sign in to Hugging Face (OAuth Device Flow or token)
llm hf status|logout         # show or remove Hugging Face token (~/llm/hf-token.json)
llm tui [--tab TAB]          # full-screen interactive Ratatui dashboard covering all commands
```

</details>

<details>
<summary><b>Click to expand environment variables</b></summary>

| Variable | Default | Purpose |
| --- | --- | --- |
| `LLM_HOME` | `~/llm` | Root directory for binaries, config, API key, analyses, and eval reports. |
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
| `LLM_GITHUB_CLIENT_ID` | unset | Public client ID of the OAuth app used to publish the agent's key to a gist. Unset: the `gh` command's sign-in. |
| `LLM_AGENT_SIGN` | `false` | Opt-in persistent toggle for Web Bot Auth request signing (`--sign` / `--no-sign` overrides per call). |
| `LLM_HF_CLIENT_ID` | unset | Optional override client ID; when unset, `llm hf login` auto-registers via RFC 7591 (`~/llm/hf-client.json`). |
| `HF_TOKEN` | unset | Optional Hugging Face token fallback (after `~/llm/hf-token.json`, before `~/.cache/huggingface/token`). |
| `LLM_PAY_COMMAND` | unset | Your wallet's command that pays a Lightning invoice and prints the preimage; `{invoice}` marks where the invoice goes. Unset: pay by hand with a QR code. |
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

- **OS:** Linux (`x86_64`)
- **GPU:** NVIDIA GPU with driver (`nvidia-smi` / `nvidia_uvm`) for CUDA inference
- **Build:** Rust toolchain (`edition = "2021"`)
- **Runtime (optional):** `python3` for executing generated unit tests during `llm eval` coding suites (pass `--no-run` to skip execution); `pdflatex` if compiling `.tex` OCR output

`llama.cpp` and `llama-swap` release binaries are downloaded automatically into `~/llm` by `llm install`.

## Security & Operational Notes

- **Eval sandbox:** `llm eval` runs model-generated Python locally via `python3 -I` with basic Unix `rlimit` bounds (10 s CPU, 1 GB address space, 1 MB file size) and a 15 s wall-clock timeout — not a full container or VM sandbox. Pass `--no-run` (or toggle `N` in the TUI) for untrusted outputs.
- **Hand-tuning:** Copy `~/llm/config.yaml` to `~/llm/config.custom.yaml` to keep manual overrides; `config.custom.yaml` is never overwritten.
- **Secrets:** Never commit `~/llm/api-key`, `~/llm/agent-key.json`, `~/llm/github-token.json`, `~/llm/hf-token.json`, `~/llm/config.yaml`, or `~/llm/evals/`.
- **Payments:** the app holds no money and no wallet key. It runs your `LLM_PAY_COMMAND` or `LLM_CASHU_COMMAND` only after you press `y` on the amount, the network and the receiver — or when you explicitly opt into autonomous mode (`LLM_AUTO_PAY_402` / `LLM_AUTO_TIP` / `--auto-pay-402` / `--auto-tip`) subject to strict per-request, per-session, per-day, mint, and host guardrails. All autonomous decisions are appended (with tokens/preimages/keys redacted) to `~/llm/agent-payments.jsonl`. Use a separate wallet with little in it. The agent's private signing key stays in `~/llm/agent-key.json` (`0600`) and is never shown or uploaded. A GitHub sign-in is kept in `~/llm/github-token.json` (`0600`) until `llm agent identity sign-out`.
- **Read-only cleanup:** `llm cleanup` (and the TUI Cleanup view) never deletes files automatically.

## Documentation

- [HOWTO.md](HOWTO.md) — task-oriented guides (setup, LAN access, TUI keybinds, OCR, evals, troubleshooting)
- [ARCHITECTURE.md](ARCHITECTURE.md) — system design, module map, TUI runtime architecture, config generation, OCR & eval pipelines
- [STATUS.md](STATUS.md) — current release state, feature coverage matrix, verification results, and known limitations

## License

Licensed under the [Apache-2.0](LICENSE) License.
