//! Conflict-free concurrent Bot memory writer and search (`FR-S3`).

use crate::error::Result;
use bs_proto::SessionId;
use chrono::Utc;
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use ulid::Ulid;

/// A persisted Markdown memory entry read from `<bot_dir>/memory/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryEntry {
    pub path: PathBuf,
    pub file_name: String,
    pub content: String,
    pub modified_ms: Option<i64>,
}

/// Search match returned by [`search_memory`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryHit {
    pub path: PathBuf,
    pub file_name: String,
    pub score: usize,
    pub snippet: String,
}

/// Appends a new memory entry atomically to `<bot_dir>/memory/entries/<unix_ms>-<sess_short>-<slug>.md`.
///
/// Uses a unique temporary file + `hard_link` (with numeric collision suffix fallback) so
/// concurrent sessions writing to the same Bot workspace never overwrite or corrupt entries.
pub async fn append_memory_entry(
    bot_dir: &Path,
    session_id: &SessionId,
    title: &str,
    markdown_body: &str,
) -> Result<PathBuf> {
    let entries_dir = bot_dir.join("memory").join("entries");
    let sess_short = session_id_short(session_id);
    let slug = slugify_title(title);
    let now_ms = Utc::now().timestamp_millis().max(0);

    let mut content = String::new();
    let trimmed_title = title.trim();
    if !trimmed_title.is_empty() {
        content.push_str("# ");
        content.push_str(trimmed_title);
        content.push_str("\n\n");
    }
    content.push_str(markdown_body);
    if !content.ends_with('\n') {
        content.push('\n');
    }

    tokio::task::spawn_blocking(move || -> Result<PathBuf> {
        fs::create_dir_all(&entries_dir)?;

        let tmp_name = format!(".tmp-{}.md", Ulid::new().to_string().to_lowercase());
        let tmp_path = entries_dir.join(tmp_name);
        {
            let mut file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&tmp_path)?;
            file.write_all(content.as_bytes())?;
            file.sync_all()?;
        }

        let base_stem = format!("{now_ms:013}-{sess_short}-{slug}");
        let mut attempt: usize = 0;
        loop {
            let file_name = if attempt == 0 {
                format!("{base_stem}.md")
            } else {
                format!("{base_stem}-{attempt}.md")
            };
            let target_path = entries_dir.join(file_name);

            match fs::hard_link(&tmp_path, &target_path) {
                Ok(()) => {
                    let _ = fs::remove_file(&tmp_path);
                    return Ok(target_path);
                }
                Err(err) if err.kind() == ErrorKind::AlreadyExists => {
                    attempt += 1;
                }
                Err(_) => {
                    // Fallback for filesystems that disallow hard links.
                    fs::rename(&tmp_path, &target_path)?;
                    return Ok(target_path);
                }
            }
        }
    })
    .await?
}

/// Loads up to `limit` most recent entries from `<bot_dir>/memory/entries/` (newest first).
pub async fn load_recent_memory_entries(bot_dir: &Path, limit: usize) -> Result<Vec<MemoryEntry>> {
    let dir = bot_dir.to_path_buf();
    tokio::task::spawn_blocking(move || load_recent_memory_entries_sync(&dir, limit)).await?
}

pub(crate) fn load_recent_memory_entries_sync(
    bot_dir: &Path,
    limit: usize,
) -> Result<Vec<MemoryEntry>> {
    if limit == 0 {
        return Ok(Vec::new());
    }

    let entries_dir = bot_dir.join("memory").join("entries");
    if !entries_dir.exists() {
        return Ok(Vec::new());
    }

    let mut files = collect_markdown_files(&entries_dir)?;
    // Filenames begin with zero-padded unix_ms, so reverse filename order is newest first.
    files.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
    files.truncate(limit);

    let mut out = Vec::with_capacity(files.len());
    for path in files {
        out.push(read_memory_entry(&path)?);
    }
    Ok(out)
}

/// Performs a case-insensitive substring/token search across `<bot_dir>/memory/`.
pub async fn search_memory(bot_dir: &Path, query: &str) -> Result<Vec<MemoryHit>> {
    let memory_dir = bot_dir.join("memory");
    let query_owned = query.to_owned();

    tokio::task::spawn_blocking(move || -> Result<Vec<MemoryHit>> {
        let normalized_query = query_owned.trim().to_lowercase();
        if normalized_query.is_empty() || !memory_dir.exists() {
            return Ok(Vec::new());
        }

        let tokens: Vec<&str> = normalized_query.split_whitespace().collect();
        let files = collect_markdown_files_recursive(&memory_dir)?;

        let mut hits = Vec::new();
        for path in files {
            let entry = read_memory_entry(&path)?;
            if let Some((score, snippet)) = score_entry(&entry.content, &normalized_query, &tokens)
            {
                hits.push(MemoryHit {
                    path: entry.path,
                    file_name: entry.file_name,
                    score,
                    snippet,
                });
            }
        }

        hits.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then_with(|| b.file_name.cmp(&a.file_name))
        });
        Ok(hits)
    })
    .await?
}

fn score_entry(content: &str, normalized_query: &str, tokens: &[&str]) -> Option<(usize, String)> {
    let lower = content.to_lowercase();
    let exact_matches = lower.matches(normalized_query).count();

    let mut matched_distinct = HashSet::new();
    let mut token_occurrences = 0usize;
    for &tok in tokens {
        let count = lower.matches(tok).count();
        if count > 0 {
            matched_distinct.insert(tok);
            token_occurrences += count;
        }
    }

    if exact_matches == 0 && matched_distinct.is_empty() {
        return None;
    }

    let all_tokens_bonus = if !tokens.is_empty() && matched_distinct.len() == tokens.len() {
        100
    } else {
        0
    };
    let score =
        exact_matches * 1000 + all_tokens_bonus + matched_distinct.len() * 10 + token_occurrences;
    let snippet = extract_snippet(content, normalized_query, tokens);
    Some((score, snippet))
}

fn extract_snippet(content: &str, normalized_query: &str, tokens: &[&str]) -> String {
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lower_line = trimmed.to_lowercase();
        if lower_line.contains(normalized_query)
            || tokens.iter().any(|tok| lower_line.contains(tok))
        {
            return truncate_chars(trimmed, 200);
        }
    }
    truncate_chars(content.trim(), 200)
}

fn truncate_chars(input: &str, max_chars: usize) -> String {
    let mut chars = input.chars();
    let taken: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{taken}...")
    } else {
        taken
    }
}

fn read_memory_entry(path: &Path) -> Result<MemoryEntry> {
    let content = fs::read_to_string(path)?;
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let modified_ms = fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64);

    Ok(MemoryEntry {
        path: path.to_path_buf(),
        file_name,
        content,
        modified_ms,
    })
}

fn collect_markdown_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if is_visible_markdown(&path) && entry.file_type()?.is_file() {
            out.push(path);
        }
    }
    Ok(out)
}

fn collect_markdown_files_recursive(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        for entry in fs::read_dir(&current)? {
            let entry = entry?;
            let path = entry.path();
            let ft = entry.file_type()?;
            if ft.is_dir() {
                let is_hidden = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with('.'));
                if !is_hidden {
                    stack.push(path);
                }
            } else if ft.is_file() && is_visible_markdown(&path) {
                out.push(path);
            }
        }
    }
    Ok(out)
}

fn is_visible_markdown(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    !name.starts_with('.') && name.ends_with(".md")
}

fn session_id_short(session_id: &SessionId) -> String {
    let raw = session_id.as_str();
    let trimmed = raw.strip_prefix("sess_").unwrap_or(raw);
    let sanitized: String = trimmed
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .map(|c| c.to_ascii_lowercase())
        .collect();

    if sanitized.is_empty() {
        return "session".to_owned();
    }

    // Take trailing characters so ULIDs generated in the same millisecond remain distinct.
    let len = sanitized.len();
    if len > 8 {
        sanitized[len - 8..].to_owned()
    } else {
        sanitized
    }
}

fn slugify_title(title: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
        if slug.len() >= 48 {
            break;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        "entry".to_owned()
    } else {
        slug
    }
}
