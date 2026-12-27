//! UI-independent chat assistant core: `@agent` mention parsing and autocomplete,
//! session persistence, date-bucketed history grouping, and Markdown export/import.

pub mod markdown;
pub mod mentions;
pub mod session;
pub mod text;

pub use markdown::{
    export_chat_markdown_messages, format_chat_markdown_lines, render_chat_markdown_from_messages,
    MarkdownSection,
};
pub use mentions::{
    build_mention_targets, filter_mention_candidates, find_active_mention_query, normalize_handle,
    parse_agent_mentions, MentionQuery, MentionTarget, ParsedMentions,
};
pub use session::{
    append_chat_history_markdown, group_sessions_by_date, list_saved_chat_sessions,
    load_latest_chat_session, parse_chat_markdown_session, save_chat_session_snapshot, ChatMessage,
    ChatRole, SavedChatSession, SessionBucket, SessionGroup,
};
