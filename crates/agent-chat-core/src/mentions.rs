//! `@agent` handle normalization, cursor-aware autocomplete matching, and prompt parsing.
//!
//! Semantics mirror `page-side-agent`'s `mentions.js` so web and CLI/TUI assistants
//! handle `@mentions` consistently.

use std::collections::{HashMap, HashSet};

/// A mentionable agent target (e.g., `@doctor`, `@mercari`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MentionTarget {
    pub handle: String,
    pub label: String,
    pub description: String,
    pub insert_space: bool,
}

impl MentionTarget {
    pub fn new(
        handle: impl Into<String>,
        label: impl Into<String>,
        description: impl Into<String>,
    ) -> Self {
        Self {
            handle: handle.into(),
            label: label.into(),
            description: description.into(),
            insert_space: true,
        }
    }
}

/// Active `@query` found immediately before the cursor in an input buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MentionQuery {
    /// Byte offset of `@` in the input string.
    pub start: usize,
    /// Byte offset of the cursor (end of the query).
    pub end: usize,
    /// Characters typed after `@`.
    pub query: String,
}

/// Result of parsing explicit `@handle` mentions out of a chat prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedMentions<'a> {
    /// Matched targets in order of first appearance.
    pub matched: Vec<&'a MentionTarget>,
    /// Prompt with matched `@handle` tokens removed and redundant spaces collapsed.
    /// Empty if the message contained only `@handle` tokens (and whitespace).
    pub stripped_text: String,
}

/// Normalize a display name into a lowercase `@handle` slug (mirrors `agentHandle`).
pub fn normalize_handle(label: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in label.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// Build mentionable agent entries with unique handles (mirrors `buildMentionAgents`).
pub fn build_mention_targets<'a, I>(entries: I) -> Vec<MentionTarget>
where
    I: IntoIterator<Item = (&'a str, &'a str, &'a str)>,
{
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut out = Vec::new();
    for (label, role, fallback_handle) in entries {
        let mut base = normalize_handle(if label.is_empty() {
            fallback_handle
        } else {
            label
        });
        if base.is_empty() {
            base = "agent".to_string();
        }
        let count = seen.entry(base.clone()).or_insert(0);
        *count += 1;
        let handle = if *count == 1 {
            base
        } else {
            format!("{base}-{}", *count)
        };
        let display_label = if label.is_empty() {
            handle.clone()
        } else {
            label.to_string()
        };
        out.push(MentionTarget::new(handle, display_label, role));
    }
    out
}

fn is_mention_prefix_boundary(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '(' | '[' | '{' | '"' | '\'')
}

fn is_handle_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_' || ch == '-'
}

/// Find an active `@query` immediately before `cursor_byte` in `value`.
///
/// Matches `@` at the start of input or preceded by whitespace or opening punctuation
/// (`(`, `[`, `{`, `"`, `'`), followed by `[a-z0-9_-]*`.
pub fn find_active_mention_query(value: &str, cursor_byte: usize) -> Option<MentionQuery> {
    let end = cursor_byte.min(value.len());
    // Ensure `end` lands on a UTF-8 char boundary.
    if !value.is_char_boundary(end) {
        return None;
    }
    let before = &value[..end];
    let at_pos = before.rfind('@')?;
    let query = &before[at_pos + 1..];
    if !query.chars().all(is_handle_char) {
        return None;
    }
    let boundary_ok = at_pos == 0
        || before[..at_pos]
            .chars()
            .next_back()
            .map(is_mention_prefix_boundary)
            .unwrap_or(true);
    if !boundary_ok {
        return None;
    }
    Some(MentionQuery {
        start: at_pos,
        end,
        query: query.to_string(),
    })
}

/// Filter targets for `@` autocomplete: prefix matches first, then substring matches.
pub fn filter_mention_candidates<'a>(
    targets: &'a [MentionTarget],
    query: &str,
) -> Vec<&'a MentionTarget> {
    let q = query.to_ascii_lowercase();
    if q.is_empty() {
        return targets.iter().collect();
    }
    let mut prefix = Vec::new();
    let mut contains = Vec::new();
    for target in targets {
        let handle = target.handle.to_ascii_lowercase();
        let label = target.label.to_ascii_lowercase();
        if handle.starts_with(&q) || label.starts_with(&q) {
            prefix.push(target);
        } else if handle.contains(&q) || label.contains(&q) {
            contains.push(target);
        }
    }
    prefix.extend(contains);
    prefix
}

/// Match explicit `@handle` mentions inside `text`.
///
/// Emails such as `me@example.org` are ignored because `@` must be at the start of `text`
/// or preceded by a non-word character, and the handle must end at a non-handle character.
pub fn parse_agent_mentions<'a>(text: &str, targets: &'a [MentionTarget]) -> ParsedMentions<'a> {
    let by_handle: HashMap<String, &'a MentionTarget> = targets
        .iter()
        .map(|t| (t.handle.to_ascii_lowercase(), t))
        .collect();

    let mut matched = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut stripped = String::with_capacity(text.len());

    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        if let Some(rel_at) = rest.find('@') {
            let at_idx = i + rel_at;
            let pre_ok = at_idx == 0
                || text[..at_idx]
                    .chars()
                    .next_back()
                    .map(|c| !c.is_alphanumeric() && c != '_')
                    .unwrap_or(true);

            let after_at = &text[at_idx + 1..];
            let mut handle_end = 0;
            for (idx, ch) in after_at.char_indices() {
                if idx == 0 {
                    if !ch.is_ascii_alphanumeric() {
                        break;
                    }
                    handle_end = ch.len_utf8();
                } else if is_handle_char(ch) {
                    handle_end = idx + ch.len_utf8();
                } else {
                    break;
                }
            }

            if pre_ok && handle_end > 0 {
                let candidate = &after_at[..handle_end];
                if let Some(&target) = by_handle.get(&candidate.to_ascii_lowercase()) {
                    stripped.push_str(&text[i..at_idx]);
                    if seen.insert(target.handle.to_ascii_lowercase()) {
                        matched.push(target);
                    }
                    i = at_idx + 1 + handle_end;
                    continue;
                }
            }

            stripped.push_str(&text[i..=at_idx]);
            i = at_idx + 1;
        } else {
            stripped.push_str(rest);
            break;
        }
    }

    let collapsed = collapse_horizontal_spaces(&stripped);
    ParsedMentions {
        matched,
        stripped_text: collapsed,
    }
}

fn collapse_horizontal_spaces(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    for ch in s.chars() {
        if ch == ' ' || ch == '\t' {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_targets() -> Vec<MentionTarget> {
        vec![
            MentionTarget::new("doctor", "Doctor", "Ask Ayurveda & Chinese medicine models"),
            MentionTarget::new(
                "mercari",
                "Mercari",
                "Search jp.mercari.com via local mercari-mcp",
            ),
        ]
    }

    #[test]
    fn test_normalize_handle_and_dedup() {
        assert_eq!(normalize_handle("DeepWiki"), "deepwiki");
        assert_eq!(normalize_handle("Demo page!"), "demo-page");
        let built =
            build_mention_targets([("Demo Page", "First", "a"), ("Demo Page", "Second", "b")]);
        assert_eq!(built[0].handle, "demo-page");
        assert_eq!(built[1].handle, "demo-page-2");
    }

    #[test]
    fn test_find_active_mention_query_mid_sentence() {
        let q = find_active_mention_query("ask @do", 7).unwrap();
        assert_eq!(q.start, 4);
        assert_eq!(q.end, 7);
        assert_eq!(q.query, "do");

        assert!(find_active_mention_query("email@do", 8).is_none());
        assert!(find_active_mention_query("@mercari pixel", 14).is_none());
    }

    #[test]
    fn test_filter_mention_candidates_prefix_first() {
        let targets = vec![
            MentionTarget::new("fact-checker", "Fact Checker", ""),
            MentionTarget::new("checker", "Checker", ""),
        ];
        let hits = filter_mention_candidates(&targets, "ch");
        assert_eq!(hits[0].handle, "checker");
        assert_eq!(hits[1].handle, "fact-checker");
    }

    #[test]
    fn test_parse_agent_mentions_and_email_ignored() {
        let targets = sample_targets();
        let p = parse_agent_mentions("@doctor 頭痛に効く漢方は？", &targets);
        assert_eq!(p.matched.len(), 1);
        assert_eq!(p.matched[0].handle, "doctor");
        assert_eq!(p.stripped_text, "頭痛に効く漢方は？");

        let p2 = parse_agent_mentions("hey @Mercari   macbook air m2  ", &targets);
        assert_eq!(p2.matched.len(), 1);
        assert_eq!(p2.matched[0].handle, "mercari");
        assert_eq!(p2.stripped_text, "hey macbook air m2");

        let email = parse_agent_mentions("reach me@doctor.com please", &targets);
        assert!(email.matched.is_empty());
        assert_eq!(email.stripped_text, "reach me@doctor.com please");

        let only_mention = parse_agent_mentions("@doctor   ", &targets);
        assert_eq!(only_mention.matched.len(), 1);
        assert_eq!(only_mention.stripped_text, "");
    }
}
