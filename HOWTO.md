# How-To Guide — `llama-cockpit`

Task-oriented recipes for installing, running, tuning, and troubleshooting local LLMs with `llama-cockpit` (CLI binary: `llm`).

## 1. First-Time Install & GPU Setup

```bash
git clone https://github.com/alexandre-k/llama-cockpit.git
cd llama-cockpit
cargo build --release
cp target/release/llm ~/.local/bin/llm
llm install
```

`llm install` (or bare `llm`):
- Downloads the latest `ggml-org/llama.cpp` Ubuntu CUDA release (+ `cudart` archive if present) into `~/llm/llama.cpp`.
- Downloads the latest `mostlygeek/llama-swap` Linux x64 binary into `~/llm/bin`.
- Generates an API key in `~/llm/api-key` (`chmod 0600`).
- Downloads `Qwen3.5-4B-Q4_K_M.gguf` (2.7 GB) if no models exist yet.
- Verifies shared libraries (`ldd`), ensures `nvidia_uvm` is loaded, and runs `llama-server --list-devices`.

### Hybrid GPU / Sway / Wayland Setup

By default, `gpu_on()` only runs `sudo modprobe nvidia_uvm` and `sudo nvidia-modprobe -u -c=0`. If your setup needs `nvidia_drm` and `nvidia_modeset` unloaded, opt in explicitly:

```bash
LLM_UNLOAD_NVIDIA_DRM=1 llm start
```

## 2. Starting the Server & Connecting Apps

### CLI

```bash
llm start            # launches llama-swap + live request watcher (Ctrl+C stops both)
llm start --update   # checks for newer llama.cpp and llama-swap builds first
```

### TUI

```bash
llm tui              # opens Dashboard; press 's' to start, 'S' to start with --update, 'x' to stop
```

If `nvidia_uvm` is not loaded when starting from the TUI, a confirmation modal asks whether to temporarily suspend the TUI to run `sudo modprobe nvidia_uvm` interactively, start without `sudo`, or cancel.

### LAN Access & Firewall

By default `llama-swap` listens on `0.0.0.0:9931`. If `firewall-cmd` is active and blocks port `9931/tcp`, `llm start` (and the Dashboard warnings strip) prints the one-time command:

```bash
sudo firewall-cmd --permanent --add-port=9931/tcp && sudo firewall-cmd --reload
```

### API Key Management

```bash
llm key show         # display current status and key
llm key on           # enable auth (creates key if missing)
llm key off          # disable auth (open to your network)
llm key new          # rotate key (invalidates old key after restart)
```

Restart `llm start` after changing key state. In the TUI, open tab `7` (`Settings`).

### Using External OpenAI-Compatible Apps

- **Base URL:** `http://<lan-ip>:9931/v1` (or `http://127.0.0.1:9931/v1` locally)
- **Web UI:** `http://<lan-ip>:9931/ui`
- **Model:** any ID from `llm models` (append `:fast` on Qwen3.5/3.6 models to disable thinking)
- **API Key:** contents of `~/llm/api-key` (`Authorization: Bearer <key>`)

## 3. Managing Models

```bash
llm models                      # list installed model IDs, vision status, and default
llm add                         # list all 32 catalog models with disk/RAM notes
llm add qwen3.5-9b --vision     # download model + mmproj vision projector
llm add-4b                      # shortcut for qwen3.5-4b
llm default qwen3.5-9b-q4_k_m   # change default model for analyze/chat
llm ctx                         # show current context windows
llm ctx qwen3.5-4b-q4_k_m 32768 # set custom context window (>= 2048)
llm ctx qwen3.5-4b-q4_k_m default # reset to 16384
llm cleanup                     # read-only report of broken/duplicate/orphan files
```

Adding `--vision` to an already-installed catalog model downloads only the missing `mmproj` file.

### Hugging Face Authentication (Gated / Private Models)

For gated or rate-limited Hugging Face downloads, authenticate with **zero setup** (no client ID needed):

1. Run `llm hf login` (or press `H` in **Tab 7: Settings**).
   - Locally with a browser: automatically registers a public client via RFC 7591 (`~/.well-known/openid-configuration` → `/oauth/register`, cached in `~/llm/hf-client.json`) and completes Authorization Code + PKCE on a loopback `127.0.0.1` callback.
   - Headless/SSH (or with `LLM_HF_CLIENT_ID` set): uses OAuth Device Code flow (`/oauth/device`).
2. Fallback order if `~/llm/hf-token.json` (`0600`) is absent: `HF_TOKEN` env var → `$HF_HOME/token` / `~/.cache/huggingface/token` → unauthenticated. Manual fallback: `llm hf login --token hf_...`.

`Authorization: Bearer` is sent only to `huggingface.co`, `*.huggingface.co`, and `hf.co`—never forwarded to CDN redirects (`xethub.hf.co`, S3 presigned URLs).

### Hand-Tuning `config.yaml`

`~/llm/config.yaml` is regenerated on every `llm start`, `llm models`, `llm ctx`, `llm key`, or TUI rescan. To keep manual edits:

```bash
cp ~/llm/config.yaml ~/llm/config.custom.yaml
# edit ~/llm/config.custom.yaml
```

`llm start` automatically uses `config.custom.yaml` when present and never overwrites it.

## 4. Chat, Article Analysis & OCR

### Chat

```bash
llm chat                         # default model, thinking on
llm chat qwen3.5-4b-q4_k_m --fast # thinking off (:fast)
```

In-chat slash commands (work identically in CLI and TUI Chat tab):
- `/fast` — disable thinking
- `/think` — enable thinking
- `/reset` — clear conversation context
- `/stats` — show full timing/context summary for the last reply
- `exit` / `quit` — leave chat (returns to `Normal` mode in TUI)

### News Article Analysis

```bash
llm analyze ~/news/article.txt
llm analyze https://example.com/article --lang ja --fast --show-thinking
llm analyze article.txt --model qwen3.5-9b-q4_k_m --host 192.168.1.10:9931
```

Outputs a 6-section analysis (Summary, Key claims, Fact vs opinion, Framing, Missing context, Reliability) and saves Markdown under `~/llm/analyses/analysis_YYYYMMDD_HHMMSS.md`. Long articles are truncated to 8,000 chars (CJK-heavy) or 30,000 chars (other scripts).

### Image OCR

```bash
llm ocr page.png --mode text
llm ocr equation.png --mode formula
llm ocr invoice.png --mode table
llm ocr notes.jpg --mode latex -o notes.tex && pdflatex notes.tex
llm ocr scan.png --crop 100,200,1200,900 --split none --max-tokens 4096
llm ocr two_col.png --split 0.5
```

- `--mode latex` auto-picks the best installed general vision model (excluding `glm-ocr`) and appends `:fast` for Qwen models.
- `text`, `formula`, and `table` default to `glm-ocr` (with vision projector).
- Passing `-o file.tex` wraps the recognized body in a standalone LaTeX `article` document.

## 5. Benchmarking & Quality Evaluation

### Speed Benchmark

```bash
llm bench                        # default model, 2 passes (cold + warm)
llm bench qwen3.5-4b-q4_k_m
```

Reports prompt-reading speed (`tok/s`), generation speed (`tok/s`), and time until first output on run 1.

### Quality Eval Suite

```bash
llm eval                                           # all suites on default model
llm eval coding --models qwen3.5-4b-q4_k_m,qwen3.5-9b-q4_k_m --no-run
llm eval translation --pairs ja-en,fr-vi --judge qwen3.5-9b-q4_k_m
llm eval chat --fast --step                        # pause after each test
```

Reports are written continuously to `~/llm/evals/YYYYMMDD_HHMMSS/results.json` and finalized into `report.html` (including when stopped early with `Ctrl+C` in CLI or `Esc` in TUI).

> **Security note:** Coding tests run model-generated Python locally with `python3 -I`, basic Unix `rlimit` bounds, and a 15 s timeout—not a full container/VM sandbox. Use `--no-run` (or press `N` in the TUI) when testing untrusted models.

## 6. Monitoring & Debugging

```bash
llm status                  # versions, model count, default, server state, disk use
llm monitor                 # live GPU/RAM/Disk, active slot phase, tok/s, VRAM headroom
llm monitor --once          # single snapshot
llm watch                   # live /api/events request stream
llm errors --last 20        # recent failed requests with Why & Fix explanations
llm errors --watch          # stream new failures as they occur
llm show                    # list recent captured requests
llm show last               # inspect the most recent request in full
llm show 42 --no-reasoning  # inspect request #42 without reasoning text
llm show --follow           # print new conversations as they arrive
llm diag                    # list recent ggml-org/llama.cpp Linux release assets
```

## 7. Testing Agent Payments

`llm agent` and tab `8` call an MCP site the way an agent does, and pay when it asks. They start with [Agent News](https://news.packetwraith.site); `LLM_AGENT_SITE` or `--site` names another one.

```bash
llm agent tools                              # tools and prices
llm agent call front_page                    # a free call
llm agent tip 100                            # x402: shows the terms, asks, pays, calls again with the proof
llm agent call donate '{"amount_sats": 500}' # a plain Lightning invoice, with a QR code
```

**Test money first.** Payments are in testnet3 bitcoin, which is worth nothing, unless you set `LLM_PAY_NETWORK=mainnet` (or `--network mainnet`, or `n` in the tab). A site that asks for the other network is refused.

**Two ways to pay.** The app never holds a wallet key:

- *From here:* set the command of a wallet you run. It gets the invoice, pays it, and has to print the preimage (the proof of payment); other output is ignored. No shell reads it.

  ```bash
  export LLM_PAY_COMMAND='phoenix-cli payinvoice --invoice {invoice}'
  export LLM_PAY_COMMAND='lncli --network testnet payinvoice --json --force {invoice}'
  ```

- *By hand:* leave it unset, scan the QR code (`Q`) with a wallet that shows the preimage, and paste that (`i`).

Use a wallet of its own with little in it. If the wallet says nothing, look there before you pay again: the payment may have gone. If the site can't be reached after you paid, `p` sends the same proof again; it is kept until you quit.

**What is checked before you are asked:** the invoice's signature, amount, network, receiver and expiry, and that it was made for this very call at this address.

**Autonomous Cashu NUT-24 & 402 Guardrails (Opt-In):**
Set `LLM_CASHU_COMMAND` to delegate Cashu token creation without storing keys in `llama-cockpit` (supports `{mint}`, `{amount}`, `{unit}`, `{request}`):

```bash
export LLM_CASHU_COMMAND='cdk-cli send --mint {mint} --amount {amount} --unit {unit}'
export LLM_CASHU_BALANCE_COMMAND='cdk-cli balance'
export LLM_ALLOWED_MINTS='https://mint.minibits.cash/Bitcoin'
export LLM_AUTO_TIP=true
export LLM_AUTO_PAY_402=true
llm agent call front_page --auto-tip
```

Guardrail defaults: `LLM_MAX_SATS_PER_REQUEST=5`, `LLM_MAX_SATS_PER_SESSION=100`, `LLM_MAX_SATS_PER_DAY=500` (persisted in `~/llm/agent-spend.json` by UTC date), and `LLM_ALLOWED_HOSTS` (defaults to `LLM_AGENT_SITE`'s host). Decisions are logged (with tokens/preimages redacted) to `~/llm/agent-payments.jsonl`, and setting `LLM_AGENT_METRICS_ADDR=127.0.0.1:9932` exposes Prometheus `/metrics`.

**Plain Lightning invoices** (from `donate`, or past Agent News' daily limits) are only shown. Pay with any wallet. For a limit, make the same call again: the answer then says that the payment was found. A site doesn't report back on a donation.

## 8. Testing Agent Identification

An agent can sign its calls so that a site knows who it is ([Web Bot Auth](https://datatracker.ietf.org/doc/draft-ietf-webbotauth-httpsig-protocol/)): the site reads the agent's public key at an https address and checks the signature with it.

1. `llm agent identity new` (or `g` in tab `8`) makes a key pair and shows the public file it wants to publish. Press `y`, and it goes to a GitHub gist that becomes this agent's address. The first time, you approve a code on GitHub's page.
2. Try it:

```bash
llm agent identity check                 # signs a harmless call: "The site recognised this agent: https://…"
llm agent identity check --bad-signature # a wrong signature: refused, and the call is answered as anyone's
llm agent --sign tip                     # signed and paid in one call
```

In the tab, `s` signs the next calls, signs them wrongly on purpose, or stops.

`check` also reads your address the way a site does and says if the key isn't there. A site keeps what it read: up to an hour for a key it found, and five minutes for one it didn't. After publishing a new key, wait that long.

**A new key** goes to the same gist: run `llm agent identity new` again. GitHub can show the old file for some minutes, so give sites about ten minutes. A site can go on taking the old key for up to an hour.

**What is public:** one file with the public key. The gist isn't listed on your profile, but anyone with its address can read it. The address has your GitHub user name in it, and every site you sign a call to gets it.

**Signing in to GitHub** works in one of two ways:

- *With an OAuth app of your own*, which can write gists and nothing else. Register it once at GitHub > Settings > Developer settings > OAuth apps > New OAuth App:

  | Field | Value |
  | --- | --- |
  | Application name | `llama-cockpit` |
  | Homepage URL | `https://github.com/alexandre-k/llama-cockpit` |
  | Authorization callback URL | `https://github.com/alexandre-k/llama-cockpit` (not used by this sign-in) |
  | Enable Device Flow | ticked |
  | Expire user access tokens | either way works |

  Then `export LLM_GITHUB_CLIENT_ID=…` with its client ID, which is public. No client secret is needed: don't make one.
- *With the `gh` command*, when no client ID is set and you are signed in there. Its sign-in can do more than gists, so it is used for this one task and never stored.

`llm agent identity sign-out` forgets the sign-in here. The gist stays.

**Publishing it yourself:** put `~/llm/agent-keys-public.json` at any https address that answers without a redirect, then `llm agent identity address https://…` (or `a`).

The private key is `~/llm/agent-key.json`, readable by you only. It is never uploaded. If it leaks, make a new key.

## 9. TUI Keybind Cheat Sheet

Jump straight to any tab with `llm tui --tab dashboard|models|chat|logs|analyze|bench|settings|agent`.

### Global (`Normal` mode)

| Key | Action |
| --- | --- |
| `1`–`8` | Jump directly to tab |
| `Tab` / `Shift+Tab` | Next / previous tab |
| `?` | Toggle Help modal |
| `q` | Quit (confirms if TUI-owned server or job is running) |
| `Ctrl+C` | Immediate clean shutdown |
| `Esc` | Exit `Editing` mode, close modal, or cancel active task |

### Per-Tab Keys (`Normal` mode)

- **1 Dashboard:** `s` Start · `S` Start `--update` · `x` Stop owned server · `I` Install · `u` Update · `d` Diag modal · `l` Toggle log drawer · `r` Refresh · `j`/`k` Scroll.
- **2 Models:** `h`/`l` or `←`/`→` switch Installed / Catalog / HuggingFace / Cleanup · `X` Cancel download.
  - *Installed:* `j`/`k` Select · `d` Set default · `c` Edit ctx modal · `v` Download missing `mmproj` · `r` Rescan & regen `config.yaml`.
  - *Catalog:* `j`/`k` Select · `/` Filter (`Editing`) · `v` Toggle `--vision` · `Enter`/`a` Download · `4` Shortcut `add-4b`.
  - *HuggingFace:* `/` Search GGUF repos (`Editing`, `Enter` searches) · `Space` Switch Repos/Files · `Enter` Load repo files or download selected GGUF (auto-downloads best `mmproj` vision file if present).
  - *Cleanup:* `j`/`k` Scroll · `m` View suggested `mv` commands · `r` Rescan.
- **3 Chat:** `i`/`Enter` Edit composer · `m` Model picker · `t` Toggle `:fast` · `R` Toggle reasoning display · `Ctrl+L` Reset · `j`/`k` Scroll · `Esc` Cancel stream.
  - *In composer (`Editing`):* `Enter` Send · `Shift+Enter`/`Alt+Enter` Newline · `Esc` Normal mode (or cancel stream).
- **4 Logs:** `w` Watch · `e` Errors · `h` History/Show.
  - *Watch:* `p` Pause/resume · `j`/`k` Move · `Enter` Jump to `#ID` in History/Show.
  - *Errors:* `+`/`-` Limit (`--last N`) · `W` Toggle live watch · `r` Refresh · `j`/`k` Scroll.
  - *History/Show:* `Space` Switch list/detail focus · `F` Follow · `H` History toggle · `R` Reasoning toggle · `g`/`G` Top/last · `r` Refresh · `j`/`k` Move/scroll.
- **5 Analyze/OCR:** `a` Analyze · `o` OCR · `j`/`k` Select field · `Enter`/`i` Edit field (`Editing`) · `Space` Cycle/toggle · `m` Model picker · `R` Run · `J`/`K` Scroll output · `Esc` Cancel.
- **6 Bench/Eval:** `b` Bench · `e` Eval.
  - *Bench:* `m` Model picker · `r`/`Enter` Run · `Esc` Cancel.
  - *Eval:* `s` Cycle suite · `J` Judge picker · `f` Toggle `--fast` · `N` Toggle `--no-run` · `S` Toggle `--step` · `v` Switch config section · `h`/`l` Move cursor · `Space` Toggle model/pair · `r` Run · `j`/`k` Scroll items · `Esc` Stop & write report. *(During `--step` pause: `Enter` next test, `Esc` stop & write report.)*
- **7 Settings:** `v` Reveal/mask API key · `o` Turn on · `f` Turn off (confirm) · `n` Rotate key (confirm) · `r` Regenerate `config.yaml` & `models.txt`.
- **8 Agent:** `w` Switch `Tools` / `News Reader (auto-tip)` · `r` Load tools or refresh news · `j`/`k` Select · `Enter` Call tool or read & auto-tip story · `e` Edit arguments · `p` Pay with your wallet command (then only `y` pays), or send a proof again · `Q` QR code · `i` Paste a preimage · `n` Switch testnet3/mainnet · `u` Edit the site · `s` Sign the calls (off / on / wrong on purpose) · `g` Make a signing key · `P` Publish it to a GitHub gist (then only `y` does) · `a` Its address, if you publish it yourself · `Home`/`End` First/last tool · `J`/`K` Scroll · `Esc` Stop (not while a payment is on its way).

## 10. Troubleshooting

| Symptom | Cause / Fix |
| --- | --- |
| `nvidia-smi not available` / CUDA device missing | `nvidia_uvm` module not loaded. Run `llm start` (or TUI Start and accept the suspend prompt for `sudo modprobe nvidia_uvm`). |
| OOM / very slow loading | Another GPU process (e.g., ComfyUI on `:8188`) is using VRAM. Close it, choose a smaller model, or lower context size with `llm ctx MODEL 8192`. |
| `image input is not supported` / `mmproj` error | Model lacks its vision projector. Run `llm add NAME --vision` (or press `v` on the model in TUI `Models -> Installed`), then restart `llm start`. |
| `context size has been exceeded` | Prompt + reasoning + answer hit `n_ctx`. Raise with `llm ctx MODEL 32768`, switch to `MODEL:fast`, or `/reset` chat. |
| OCR repeats the same tokens forever | Loop detected. Crop to a single block (`--crop X,Y,W,H`), use `--mode formula` for equations, or switch to a general vision model (`--model qwen3.5-4b-q4_k_m`). |
| `401 Unauthorized` from another app | Missing/stale API key. Check `llm key show`, or run `llm key off` if on a trusted LAN. |
| `llm models` fails on read-only filesystem | `llm models` regenerates `$LLM_HOME/config.yaml`. Ensure `LLM_HOME` is writable. |
| `llama.cpp` GitHub download fails | Offline or hit GitHub's 60 req/hr unauthenticated rate limit. Wait and retry, or inspect releases with `llm diag`. |
