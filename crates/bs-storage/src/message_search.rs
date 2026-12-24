//! Search in the text of chat messages: the direct chats of the Bots and the group chats.
//!
//! There is no index. The search reads the newest [`MESSAGE_SEARCH_MAX_ROWS`] messages of each
//! kind and compares them in Rust, because SQLite's `LIKE` and FTS ignore the case of ASCII
//! letters only, or need a second copy of each message. One search of a year of chats takes a
//! fraction of a second, and nothing has to be kept in step with `session_events`.

use crate::db::StorageDb;
use crate::error::Result;
use bs_proto::{BotId, ProjectId, SessionId};
use rusqlite::params;
use std::collections::HashSet;
use std::ops::ControlFlow;

/// Newest messages of each kind (direct, group) that one search reads.
pub const MESSAGE_SEARCH_MAX_ROWS: i64 = 100_000;

/// Characters of a snippet before the first word that was found, and in all.
const SNIPPET_BEFORE: usize = 32;
const SNIPPET_CHARS: usize = 140;

/// The newest message of one conversation that has every word of the search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageHit {
    /// The direct chat; `None` for a group chat.
    pub session_id: Option<SessionId>,
    /// The Bot of the direct chat.
    pub bot_id: Option<BotId>,
    pub project_id: Option<ProjectId>,
    /// The channel of the group chat; `None` for a direct chat.
    pub channel_id: Option<String>,
    /// The id that the chat history gives the message (`ev_<id>` in a direct chat).
    pub msg_id: String,
    /// `true` when the user wrote it.
    pub from_user: bool,
    /// The part of the text around the first word that was found, in one line.
    pub snippet: String,
    pub created_at_ms: i64,
}

/// The words of a search in lower case.
struct Words(Vec<Vec<char>>);

/// One lower-case letter for each letter, so a position in the result is a position in `text`.
fn fold(text: &str) -> Vec<char> {
    text.chars()
        .map(|c| c.to_lowercase().next().unwrap_or(c))
        .collect()
}

fn position(text: &[char], word: &[char]) -> Option<usize> {
    text.windows(word.len()).position(|part| part == word)
}

impl Words {
    fn new(query: &str) -> Self {
        Self(query.split_whitespace().map(fold).collect())
    }

    /// The snippet of `text` when it has every word.
    fn find(&self, text: &str) -> Option<String> {
        let folded = fold(text);
        let mut first = usize::MAX;
        for word in &self.0 {
            first = first.min(position(&folded, word)?);
        }
        let start = first.saturating_sub(SNIPPET_BEFORE);
        let part: String = text.chars().skip(start).take(SNIPPET_CHARS).collect();
        let line = part.split_whitespace().collect::<Vec<_>>().join(" ");
        let head = if start > 0 { "…" } else { "" };
        let tail = if start + SNIPPET_CHARS < folded.len() {
            "…"
        } else {
            ""
        };
        Some(format!("{head}{line}{tail}"))
    }
}

/// Collects one hit for each conversation, up to a limit.
struct Hits {
    found: Vec<MessageHit>,
    seen: HashSet<String>,
    limit: usize,
}

impl Hits {
    fn new(limit: usize) -> Self {
        Self {
            found: Vec::new(),
            seen: HashSet::new(),
            limit,
        }
    }

    fn add(&mut self, conversation: String, hit: MessageHit) -> ControlFlow<()> {
        if self.seen.insert(conversation) {
            self.found.push(hit);
        }
        if self.found.len() >= self.limit {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    }
}

impl StorageDb {
    /// The newest message with every word of `query` in each conversation, newest first, at most
    /// `limit`. Upper and lower case are the same in every language. Only what the user and the
    /// Bots said counts, not their tool calls. An empty `query` finds nothing.
    pub async fn search_messages(&self, query: &str, limit: usize) -> Result<Vec<MessageHit>> {
        let words = Words::new(query);
        if words.0.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        self.read(move |conn| {
            let mut direct = Hits::new(limit);
            let mut stmt = conn.prepare(
                "SELECT e.id, e.session_id, s.bot_id, s.project_id, e.role, e.created_at_ms,
                        json_extract(e.payload_json, '$.text')
                 FROM session_events e
                 CROSS JOIN sessions s ON s.session_id = e.session_id
                 WHERE e.role IN ('user', 'assistant')
                   AND s.kind = 'chat' AND s.channel_key IS NULL AND s.bot_id IS NOT NULL
                 ORDER BY e.id DESC
                 LIMIT ?1",
            )?;
            let mut rows = stmt.query(params![MESSAGE_SEARCH_MAX_ROWS])?;
            while let Some(row) = rows.next()? {
                let text: Option<String> = row.get(6)?;
                let Some(snippet) = text.and_then(|text| words.find(&text)) else {
                    continue;
                };
                let session_id: String = row.get(1)?;
                let hit = MessageHit {
                    session_id: Some(SessionId::new(session_id.clone())),
                    bot_id: row.get::<_, Option<String>>(2)?.map(BotId::new),
                    project_id: row.get::<_, Option<String>>(3)?.map(ProjectId::new),
                    channel_id: None,
                    msg_id: format!("ev_{}", row.get::<_, i64>(0)?),
                    from_user: row.get::<_, String>(4)? == "user",
                    snippet,
                    created_at_ms: row.get(5)?,
                };
                if direct.add(session_id, hit).is_break() {
                    break;
                }
            }

            let mut group = Hits::new(limit);
            let mut stmt = conn.prepare(
                "SELECT msg_id, channel_id, project_id, sender_kind, created_at_ms, body
                 FROM group_messages
                 ORDER BY created_at_ms DESC
                 LIMIT ?1",
            )?;
            let mut rows = stmt.query(params![MESSAGE_SEARCH_MAX_ROWS])?;
            while let Some(row) = rows.next()? {
                let Some(snippet) = words.find(&row.get::<_, String>(5)?) else {
                    continue;
                };
                let channel_id: String = row.get(1)?;
                let project_id: Option<String> = row.get(2)?;
                let hit = MessageHit {
                    session_id: None,
                    bot_id: None,
                    project_id: project_id.clone().map(ProjectId::new),
                    channel_id: Some(channel_id.clone()),
                    msg_id: row.get(0)?,
                    from_user: row.get::<_, String>(3)? == "user",
                    snippet,
                    created_at_ms: row.get(4)?,
                };
                let conversation = format!("{channel_id}|{}", project_id.unwrap_or_default());
                if group.add(conversation, hit).is_break() {
                    break;
                }
            }

            let mut found = direct.found;
            found.append(&mut group.found);
            found.sort_by_key(|hit| std::cmp::Reverse(hit.created_at_ms));
            found.truncate(limit);
            Ok(found)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(query: &str, text: &str) -> Option<String> {
        Words::new(query).find(text)
    }

    #[test]
    fn every_word_must_be_there_in_any_order_and_case() {
        assert_eq!(
            find("ROUNDING tax", "Fix the tax\nrounding").as_deref(),
            Some("Fix the tax rounding")
        );
        assert_eq!(find("tax missing", "Fix the tax rounding"), None);
        assert_eq!(
            find("счёт", "Проверь СЧЁТ за май").as_deref(),
            Some("Проверь СЧЁТ за май")
        );
    }

    #[test]
    fn the_snippet_is_the_part_around_the_first_word() {
        let text = format!("{}needle{}", "a ".repeat(100), " b".repeat(200));
        let snippet = find("needle", &text).unwrap_or_default();
        assert!(snippet.starts_with("…a"), "{snippet}");
        assert!(snippet.contains("needle b"), "{snippet}");
        assert!(snippet.ends_with('…'), "{snippet}");
        assert!(snippet.chars().count() <= SNIPPET_CHARS + 2, "{snippet}");
    }
}
