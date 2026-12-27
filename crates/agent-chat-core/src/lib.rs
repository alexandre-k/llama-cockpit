//! UI-independent chat assistant core: `@agent` mention parsing and autocomplete,
//! session persistence, date-bucketed history grouping, and Markdown export/import.

pub mod markdown;
pub mod mentions;
pub mod session;
pub mod text;

pub use markdown::{
    MarkdownSection, export_chat_markdown_messages, format_chat_markdown_lines,
    render_chat_markdown_from_messages,
};
pub use mentions::{
    MentionQuery, MentionTarget, ParsedMentions, build_mention_targets, filter_mention_candidates,
    find_active_mention_query, normalize_handle, parse_agent_mentions,
};
pub use session::{
    ChatMessage, ChatRole, SavedChatSession, SessionBucket, SessionGroup,
    append_chat_history_markdown, group_sessions_by_date, list_saved_chat_sessions,
    load_latest_chat_session, parse_chat_markdown_session, save_chat_session_snapshot,
};
