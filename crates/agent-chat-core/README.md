# agent-chat-core

UI-independent Rust chat assistant core for CLI, TUI, and backend applications:

- **`mentions`**: `@agent` handle normalization, cursor-aware autocomplete (`find_active_mention_query`, `filter_mention_candidates`), and word-boundary-safe prompt parsing (`parse_agent_mentions`). Semantics align with [`page-side-agent`](https://www.npmjs.com/package/page-side-agent).
- **`session`**: `ChatRole`, `ChatMessage`, extensible `SavedChatSession<M>` (via `#[serde(flatten)]`), Markdown log append/recovery, and date-bucketed session grouping (`Today`, `Yesterday`, `Previous 7 days`, `Older`).
- **`markdown`**: 88-column prose wrapping that preserves URLs, `<details>` reasoning blocks, and custom trailing sections.
- **`text`**: Display-width-aware CJK/ASCII wrapping and truncation helpers.
