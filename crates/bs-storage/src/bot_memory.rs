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
/// Writes a unique temporary file, syncs it, then gives it its final name without ever
/// replacing an existing entry: a hard link, else a no-replace rename, else an exclusive
/// create of the final name. A taken name gets a numeric suffix. The directory is synced at
/// the end, so concurrent sessions never overwrite each other and a crash keeps the entry.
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
        let result = publish_entry(&entries_dir, &tmp_path, &base_stem, content.as_bytes());
        let _ = fs::remove_file(&tmp_path);
        let target_path = result?;
        // The new name must survive a crash too, not only the file's bytes (review-3 R25).
        sync_dir(&entries_dir)?;
        Ok(target_path)
    })
    .await?
}

/// How many suffixed names [`append_memory_entry`] tries before it gives up.
const MAX_NAME_ATTEMPTS: usize = 10_000;

/// Gives the synced temporary file `tmp_path` a free final name `<base_stem>[-n].md` in
/// `dir` without replacing any existing file. Returns the final path.
fn publish_entry(dir: &Path, tmp_path: &Path, base_stem: &str, content: &[u8]) -> Result<PathBuf> {
    publish_entry_with(dir, tmp_path, base_stem, content, PublishMethods::ALL)
}

/// Which ways of naming an entry [`publish_entry_with`] may try (tests turn some off to reach
/// the fallbacks).
#[derive(Debug, Clone, Copy)]
struct PublishMethods {
    hard_link: bool,
    rename_noreplace: bool,
}

impl PublishMethods {
    const ALL: Self = Self {
        hard_link: true,
        rename_noreplace: true,
    };
}

fn publish_entry_with(
    dir: &Path,
    tmp_path: &Path,
    base_stem: &str,
    content: &[u8],
    methods: PublishMethods,
) -> Result<PathBuf> {
    // `true` once a method is known not to work on this filesystem.
    let mut no_hard_link = !methods.hard_link;
    let mut no_rename_noreplace = !methods.rename_noreplace;
    for attempt in 0..MAX_NAME_ATTEMPTS {
        let file_name = if attempt == 0 {
            format!("{base_stem}.md")
        } else {
            format!("{base_stem}-{attempt}.md")
        };
        let target_path = dir.join(file_name);

        if !no_hard_link {
            match fs::hard_link(tmp_path, &target_path) {
                Ok(()) => return Ok(target_path),
                Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
                // The filesystem does not allow hard links: try the next method.
                Err(_) => no_hard_link = true,
            }
        }
        if !no_rename_noreplace {
            match rename_noreplace(tmp_path, &target_path) {
                Ok(()) => return Ok(target_path),
                Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
                Err(_) => no_rename_noreplace = true,
            }
        }
        // Last resort: an exclusive create never replaces a file. It is not atomic, so the
        // bytes are written and synced before this returns.
        match OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&target_path)
        {
            Ok(mut file) => {
                let written = file.write_all(content).and_then(|()| file.sync_all());
                if let Err(err) = written {
                    let _ = fs::remove_file(&target_path);
                    return Err(err.into());
                }
                return Ok(target_path);
            }
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err.into()),
        }
    }
    Err(std::io::Error::new(
        ErrorKind::AlreadyExists,
        format!("no free memory entry name for `{base_stem}`"),
    )
    .into())
}

/// Renames `from` to `to` only if `to` does not exist (an `AlreadyExists` error otherwise).
/// Returns `Unsupported` where the system has no such rename.
fn rename_noreplace(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(any(
        target_os = "macos",
        all(target_os = "linux", any(target_env = "gnu", target_env = "musl"))
    ))]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let c_path = |p: &Path| {
            CString::new(p.as_os_str().as_bytes())
                .map_err(|e| std::io::Error::new(ErrorKind::InvalidInput, e))
        };
        let (from_c, to_c) = (c_path(from)?, c_path(to)?);
        // SAFETY: both pointers are valid NUL-terminated strings that live across the call.
        #[cfg(target_os = "macos")]
        let rc = unsafe { libc::renamex_np(from_c.as_ptr(), to_c.as_ptr(), libc::RENAME_EXCL) };
        // SAFETY: as above; `AT_FDCWD` resolves the absolute or relative paths as `rename` does.
        #[cfg(target_os = "linux")]
        let rc = unsafe {
            libc::renameat2(
                libc::AT_FDCWD,
                from_c.as_ptr(),
                libc::AT_FDCWD,
                to_c.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if rc == 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EEXIST) {
            return Err(std::io::Error::new(ErrorKind::AlreadyExists, err));
        }
        Err(err)
    }
    #[cfg(not(any(
        target_os = "macos",
        all(target_os = "linux", any(target_env = "gnu", target_env = "musl"))
    )))]
    {
        let _ = (from, to);
        Err(std::io::Error::new(
            ErrorKind::Unsupported,
            "no-replace rename is not available",
        ))
    }
}

/// Syncs a directory, so names created in it survive a crash. A no-op where directories
/// cannot be opened as files.
fn sync_dir(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        fs::File::open(dir)?.sync_all()?;
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
    Ok(())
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

/// Deletes the memory entry named `entry` (a file name as [`append_memory_entry`] and
/// [`search_memory`] return it) from `<bot_dir>/memory/`. Returns the deleted path.
///
/// `entry` must be a plain `.md` file name. The entry is looked up in `memory/entries/` first,
/// then in the rest of `memory/` (the same files [`search_memory`] reads: no hidden folders,
/// no symbolic links). A name found in more than one folder is refused as ambiguous.
pub async fn delete_memory_entry(bot_dir: &Path, entry: &str) -> Result<PathBuf> {
    let memory_dir = bot_dir.join("memory");
    let name = entry.trim().to_owned();
    tokio::task::spawn_blocking(move || -> Result<PathBuf> {
        let invalid = |why: &str| -> crate::error::StorageError {
            std::io::Error::new(
                ErrorKind::InvalidInput,
                format!("invalid memory entry `{name}`: {why}"),
            )
            .into()
        };
        if name.is_empty()
            || name.contains('/')
            || name.contains('\\')
            || name.contains('\0')
            || name == ".."
        {
            return Err(invalid("give the file name of one entry"));
        }
        if !is_visible_markdown(Path::new(&name)) {
            return Err(invalid("entries are visible `.md` files"));
        }
        let not_found = || -> crate::error::StorageError {
            std::io::Error::new(ErrorKind::NotFound, format!("no memory entry `{name}`")).into()
        };
        if !memory_dir.is_dir() {
            return Err(not_found());
        }
        let direct = memory_dir.join("entries").join(&name);
        let target = if fs::symlink_metadata(&direct).is_ok_and(|m| m.file_type().is_file()) {
            direct
        } else {
            let mut found: Vec<PathBuf> = collect_markdown_files_recursive(&memory_dir)?
                .into_iter()
                .filter(|p| p.file_name().and_then(|n| n.to_str()) == Some(name.as_str()))
                .collect();
            match found.len() {
                0 => return Err(not_found()),
                1 => found.remove(0),
                _ => {
                    return Err(std::io::Error::new(
                        ErrorKind::InvalidInput,
                        format!("more than one memory file is named `{name}`"),
                    )
                    .into())
                }
            }
        };
        fs::remove_file(&target)?;
        if let Some(parent) = target.parent() {
            sync_dir(parent)?;
        }
        Ok(target)
    })
    .await?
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

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;

    fn temp_entry(dir: &Path, content: &str) -> Result<PathBuf> {
        let tmp = dir.join(format!(
            ".tmp-{}.md",
            Ulid::new().to_string().to_lowercase()
        ));
        fs::write(&tmp, content)?;
        Ok(tmp)
    }

    /// Every way of naming an entry keeps existing entries and picks a suffix (review-3 R25).
    #[test]
    fn publishing_never_replaces_an_existing_entry() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let all_ways = [
            PublishMethods::ALL,
            PublishMethods {
                hard_link: false,
                rename_noreplace: true,
            },
            PublishMethods {
                hard_link: false,
                rename_noreplace: false,
            },
        ];
        fs::write(dir.path().join("stem.md"), "first")?;
        for (i, methods) in all_ways.into_iter().enumerate() {
            let body = format!("entry {i}");
            let tmp = temp_entry(dir.path(), &body)?;
            let path = publish_entry_with(dir.path(), &tmp, "stem", body.as_bytes(), methods)?;
            let _ = fs::remove_file(&tmp);
            assert_eq!(
                path.file_name().and_then(|n| n.to_str()),
                Some(format!("stem-{}.md", i + 1).as_str())
            );
            assert_eq!(fs::read_to_string(&path)?, body);
        }
        assert_eq!(fs::read_to_string(dir.path().join("stem.md"))?, "first");
        Ok(())
    }

    #[cfg(any(
        target_os = "macos",
        all(target_os = "linux", any(target_env = "gnu", target_env = "musl"))
    ))]
    #[test]
    fn rename_noreplace_refuses_a_taken_name() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (from, to) = (dir.path().join("a"), dir.path().join("b"));
        fs::write(&from, "new")?;
        fs::write(&to, "old")?;
        let err = rename_noreplace(&from, &to).err().map(|e| e.kind());
        assert_eq!(err, Some(ErrorKind::AlreadyExists));
        assert_eq!(fs::read_to_string(&to)?, "old");
        fs::remove_file(&to)?;
        rename_noreplace(&from, &to)?;
        assert_eq!(fs::read_to_string(&to)?, "new");
        assert!(!from.exists());
        Ok(())
    }

    #[tokio::test]
    async fn append_leaves_no_temporary_file() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let session = SessionId::new_ulid();
        let a = append_memory_entry(dir.path(), &session, "Note", "one").await?;
        let b = append_memory_entry(dir.path(), &session, "Note", "two").await?;
        assert_ne!(a, b);
        let names: Vec<String> = fs::read_dir(dir.path().join("memory").join("entries"))?
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names.len(), 2);
        assert!(names.iter().all(|n| !n.starts_with(".tmp-")));
        Ok(())
    }

    #[tokio::test]
    async fn delete_removes_only_a_named_entry_inside_memory() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let session = SessionId::new_ulid();
        let a = append_memory_entry(dir.path(), &session, "Keep", "one").await?;
        let b = append_memory_entry(dir.path(), &session, "Drop", "two").await?;
        let b_name = b
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_owned();
        assert_eq!(delete_memory_entry(dir.path(), &b_name).await?, b);
        assert!(a.exists() && !b.exists());
        assert!(delete_memory_entry(dir.path(), &b_name).await.is_err());

        // A file elsewhere in `memory/` is found by name.
        std::fs::create_dir_all(dir.path().join("memory/topics"))?;
        std::fs::write(dir.path().join("memory/topics/db.md"), "# DB\n")?;
        delete_memory_entry(dir.path(), "db.md").await?;
        assert!(!dir.path().join("memory/topics/db.md").exists());

        // Names that leave the memory folder, hidden files and other files are refused.
        std::fs::write(dir.path().join("SOUL.md"), "soul")?;
        for bad in [
            "../SOUL.md",
            "/etc/hosts",
            "entries/../../SOUL.md",
            ".hidden.md",
            "notes.txt",
            "",
        ] {
            assert!(delete_memory_entry(dir.path(), bad).await.is_err(), "{bad}");
        }
        assert!(dir.path().join("SOUL.md").exists());

        // A symbolic link in `memory/` is never followed.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(
                dir.path().join("SOUL.md"),
                dir.path().join("memory/entries/link.md"),
            )?;
            assert!(delete_memory_entry(dir.path(), "link.md").await.is_err());
            assert!(dir.path().join("SOUL.md").exists());
        }
        Ok(())
    }
}
