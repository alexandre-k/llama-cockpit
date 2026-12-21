# llm (`llm-rs`)

Single-binary Rust CLI and Ratatui TUI cockpit for managing local LLMs with `llama.cpp` (CUDA builds) and `llama-swap` on Linux. Replaces the original Bash wrapper and embedded Python scripts with one compiled binary.

## Documentation

- [HOWTO.md](HOWTO.md) — task-oriented guides (setup, LAN access, TUI keybinds, OCR, evals, troubleshooting).
- [ARCHITECTURE.md](ARCHITECTURE.md) — system design, module map, TUI runtime architecture, config generation, OCR & eval pipelines.
- [STATUS.md](STATUS.md) — current release state, feature coverage matrix, verification results, and known limitations.

## Key Features

- **22 CLI subcommands** covering install, update, serving, model management, chat, article analysis, image OCR, benchmarking, evaluations, live monitoring, logs/error explanations, conversation inspection, and read-only cleanup.
- **7-tab Ratatui TUI (`llm tui`)** exposing every CLI subcommand and option in a keyboard-first, responsive dashboard usable down to `80x24`.
- **32-model curated catalog** with resumable HTTP `Range` downloads, RAM requirement warnings, optional `--vision` (`mmproj`) pairing, and custom context windows.
- **Vision & OCR pipeline** with EXIF orientation correction, automatic column splitting, repeat-loop detection, and optional `.tex` document output.
- **Article analysis & streaming chat** with CJK-safe wrapping, reasoning toggling (`:fast` / thinking on), and saved Markdown analyses.
- **Benchmarking & quality evaluations** measuring prompt-reading/generation speed (`tok/s`) and running coding, chat, and translation (`chrF`) suites with self-contained HTML reports.
- **Diagnostics & safety** including live GPU/RAM/Disk gauges, `/api/events` request watching, human-readable error explanations with catalog-aware vision fixes, conversation capture inspection, and strictly read-only orphan/duplicate cleanup reports.

## Requirements

- **OS:** Linux (`x86_64`)
- **GPU:** NVIDIA GPU with driver (`nvidia-smi` / `nvidia_uvm`) for CUDA inference
- **Build:** Rust toolchain (`edition = "2021"`)
- **Runtime (optional):** `python3` for executing generated unit tests during `llm eval` coding suites (pass `--no-run` to skip code execution); `pdflatex` if compiling `.tex` OCR output

`llama.cpp` and `llama-swap` release binaries are downloaded automatically into `~/llm` by `llm install`.

## Build & Install

```bash
cargo build --release
cp target/release/llm ~/.local/bin/llm
```

## Quick Start

```bash
llm install            # download llama.cpp (CUDA), llama-swap, and default Qwen3.5-4B model
llm start              # start llama-swap + live request watcher (Ctrl+C stops both)
llm tui                # or open the full-screen interactive dashboard
```

## CLI Usage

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
llm tui [--tab TAB]          # full-screen interactive Ratatui dashboard covering all commands
```

## Interactive TUI (`llm tui`)

A keyboard-first, tabbed terminal UI exposing all CLI commands in one dashboard (accepts `--tab dashboard|models|chat|logs|analyze|bench|settings`):

- **1 Dashboard** — status card, warnings strip (ComfyUI `:8188`, firewall, API key, `nvidia_uvm`), live GPU/RAM/Disk gauges, loaded model details & VRAM headroom, Start/Start+update/Stop/Install/Update/Diag/Logs (`s`/`S`/`x`/`I`/`u`/`d`/`l`/`r`).
- **2 Models** — `Installed` (`d` default, `c` context window, `v` missing `mmproj`, `r` rescan), `Catalog` (`/` filter, `v` `--vision`, `Enter`/`a` download, `4` `add-4b`, `X` cancel), `Cleanup` (read-only report, `m` view suggested `mv` commands, `r` rescan).
- **3 Chat** — streaming chat with model picker (`m`), `:fast` toggle (`t`), collapsible reasoning (`R`), CJK-safe wrapping, `Ctrl+L` reset, `/fast` `/think` `/reset` `/stats` `exit`.
- **4 Logs** — `w` live Watch (`p` pause, `Enter` inspect `#ID`), `e` Errors (`W` watch, `+/-` limit, `r` refresh), `h` History/Show (`Space` pane focus, `F` follow, `H` history, `R` reasoning, `g`/`G`).
- **5 Analyze/OCR** — streaming `analyze` and `ocr` forms with column splitting, repeat-loop warnings, `.tex` wrapper support, and saved output paths.
- **6 Bench/Eval** — 2-run speed benchmark and full eval runner with multi-select models/pairs, `--judge` picker, `--fast`, `--no-run` safety toggle, `--step` pause bar, and graceful cancel that still writes `results.json` and `report.html`.
- **7 Settings** — API key status/reveal/on/off/rotate (with confirmation modals), effective environment/paths table, and config regeneration (`r`).

Global keys in `Normal` mode: `1`–`7` jump to tab, `Tab`/`Shift+Tab` cycle tabs, `?` help modal, `q`/`Ctrl+C` quit (confirms if a TUI-owned server or background job is running). Inside text fields and the Chat composer, `Editing` mode isolates all printable keys; press `Esc` to return to `Normal` mode (or cancel an active Chat stream). See [HOWTO.md](HOWTO.md#tui-keybind-cheat-sheet) for the complete keybind reference.

## Environment Variables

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

## Important Notes

- **Security:** `llm eval` executes model-generated Python locally via `python3 -I` with basic Unix `rlimit` bounds (10 s CPU, 1 GB address space, 1 MB file size) and a 15 s wall-clock timeout—not a full container or VM sandbox. Pass `--no-run` (or toggle `N` in the TUI) for untrusted outputs.
- **Hand-tuning:** Copy `~/llm/config.yaml` to `~/llm/config.custom.yaml` to override generated settings; `config.custom.yaml` is never overwritten.
- **Secrets:** Never commit `~/llm/api-key`, `~/llm/config.yaml`, or `~/llm/evals/`.
- **Read-only cleanup:** `llm cleanup` (and the TUI Cleanup view) never deletes files automatically.

## License

Apache-2.0
