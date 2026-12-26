# Agents & Integrations — `llama-cockpit`

This document describes the autonomous agent, MCP, and local-LLM assistant workflows in `llama-cockpit` (`llm`), along with contributor/agent conventions for modifying this repository.

## 1. Chat Agents & Mentions (`Tab::Chat`)

- **`@mercari` (`src/mercari.rs` + `crates/mercari-mcp`)**
  - Uses a local ~2B model on `llama-swap` (`select_mercari_model`) + the `mercari-mcp` stdio MCP server (`mercari_search`, `mercari_get_item`).
  - **Two-stage search with web-search fallback:**
    1. Converts the user's request into structured Mercari search parameters and runs `mercari_search`.
    2. If `mercari_search` returns 0 items (e.g. a descriptive sentence with specs/constraints), it summarizes the sentence into a web search query, fetches DuckDuckGo HTML snippets (`web_search_snippets`), extracts 3–5 concrete product/phone model names via the local LLM (`parse_model_candidates_json`), and runs `mercari_search` for each discovered model.
  - **Details / trace visibility:** Each step emits `StreamEvent::ReasoningDelta` into the chat's collapsible reasoning/details section (`R` toggles shown/hidden).
  - **Persistence & image refetching:** `SavedChatSession` persists `mercari_cards` metadata (and `extract_mercari_cards_from_history` recovers cards from older saved chats). Restoring a chat triggers `App::refetch_missing_mercari_images` to re-download product thumbnails in parallel.

- **`@doctor` (`src/doctor.rs`)**
  - Routes health/medicine questions to installed Ayurveda and Chinese medicine GGUF models on `llama-swap`.

- **Multi-chat & clickable links (`src/tui/tabs/chat.rs`, `src/tui/app.rs`, `src/tui/mod.rs`)**
  - `n` (or `/new`) saves the active session and starts a new chat; `[` / `]` switch between saved sessions; `H` (or `/history`) opens the session picker modal.
  - Mouse capture (`EnableMouseCapture`) enables left-clicking URLs in the chat transcript and Mercari overview cards to open them in the configured browser (`Settings -> 'b'`), plus mouse-wheel scrolling.

## 2. Hugging Face AI Advisor (`src/hf_advisor.rs`, `Tab::Models -> HuggingFace`)

- Translates user queries into 1–3 Hugging Face GGUF search terms while **always preserving the user's exact keywords** as the first query.
- Interleaves per-query results (`merge_hf_search_results`) so high-download generic models do not crowd out domain-specific keyword matches.
- Displays the executed `Searched HF:` terms and `★ Picked repo:` / `★ Picked file:` header alongside the streamed rationale explaining why the model fits the user's keywords and hardware.

## 3. MCP Client & Agent Payments (`Tab::Agent`, `src/agent.rs`, `src/pay402/`)

- **Protocols:** `mcp-open-access` `0.6.0` supporting x402 v2 (`exact` on `lnbtc`), L402, and Cashu NUT-24 (`X-Cashu`, `OptionalTip`).
- **Identity (`src/identity.rs`, `src/github.rs`):** Ed25519 HTTP Message Signatures (RFC 9421, `web-bot-auth`) with optional GitHub Gist publishing.
- **Guardrails (`src/agent/guardrails.rs`):** Enforces per-request, per-session, and UTC daily spend caps (`agent-spend.json`), mint/host allowlists, single-retry on `402`, and redacted audit logging (`agent-payments.jsonl`).

## 4. Build & Test Conventions

- When `~/.cargo/config.toml` specifies `sccache`, `clang`, or `mold` that are unavailable in a sandboxed environment, run:
  ```bash
  CARGO_ENCODED_RUSTFLAGS="" RUSTC_WRAPPER="" CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=cc cargo test --bin llm
  ```
- Never write directly to `stdout`/`stderr` from shared backend modules used by the TUI while in raw/alternate-screen mode; emit typed events via `mpsc` or callbacks instead.
