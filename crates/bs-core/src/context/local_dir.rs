//! Local filesystem directory context connector with strict canonical containment (`T4.4`, `FR-U5`, `FR-U6`).

use crate::context::{
    extract_search_snippet, ContextBoxFuture, ContextConnector, ContextError, ContextItemContent,
    ContextItemMeta, ContextMountSummary, ContextRawBytes, ContextSearchHit, SyncStats,
    MAX_CONTEXT_ITEM_BYTES,
};
use globset::{Glob, GlobSet, GlobSetBuilder};
use regex::Regex;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use ulid::Ulid;
use walkdir::WalkDir;

/// Local directory [`ContextConnector`] with symlink-safe canonical path containment.
#[derive(Debug, Clone)]
pub struct LocalDirConnector {
    mount_id: String,
    canonical_root: PathBuf,
    label: String,
    writable: bool,
    ignored_globs: GlobSet,
}

impl LocalDirConnector {
    /// Creates a [`LocalDirConnector`] rooted at `root`.
    pub fn new(
        mount_id: impl Into<String>,
        root: impl Into<PathBuf>,
        label: Option<String>,
        writable: bool,
    ) -> Result<Self, ContextError> {
        let mount_id = mount_id.into();
        let raw_root = root.into();
        let canonical_root = fs::canonicalize(&raw_root)?;
        if !canonical_root.is_dir() {
            return Err(ContextError::InvalidArgument(format!(
                "local_dir mount `{}` is not a directory",
                canonical_root.display()
            )));
        }

        let label = label.unwrap_or_else(|| mount_id.clone());
        let ignored_globs = build_default_ignored_globs()?;
        Ok(Self {
            mount_id,
            canonical_root,
            label,
            writable,
            ignored_globs,
        })
    }

    /// Returns the canonical root directory on disk.
    pub fn canonical_root(&self) -> &Path {
        &self.canonical_root
    }

    fn strip_uri_prefix<'a>(&self, item_uri: &'a str) -> &'a str {
        let expected_prefix = format!("local://{}/", self.mount_id);
        item_uri.strip_prefix(&expected_prefix).unwrap_or(item_uri)
    }

    fn format_uri(&self, rel: &Path) -> String {
        let rel_str = rel
            .components()
            .filter_map(|c| match c {
                Component::Normal(os) => Some(os.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("/");
        format!("local://{}/{rel_str}", self.mount_id)
    }

    fn is_ignored_rel(&self, rel: &Path) -> bool {
        if rel.as_os_str().is_empty() {
            return false;
        }
        self.ignored_globs.is_match(rel)
    }
}

impl ContextConnector for LocalDirConnector {
    fn mount_id(&self) -> &str {
        &self.mount_id
    }

    fn kind(&self) -> &str {
        "local_dir"
    }

    fn describe_for_preamble(&self) -> ContextMountSummary {
        ContextMountSummary {
            mount_id: self.mount_id.clone(),
            kind: "local_dir".to_owned(),
            label: self.label.clone(),
            writable: self.writable,
            details: format!("root={}", self.canonical_root.display()),
        }
    }

    fn list_items<'a>(
        &'a self,
        subpath: Option<&'a str>,
    ) -> ContextBoxFuture<'a, Result<Vec<ContextItemMeta>, ContextError>> {
        Box::pin(async move {
            let this = self.clone();
            let sub = subpath.map(ToOwned::to_owned);
            tokio::task::spawn_blocking(move || {
                let target_dir = match sub.as_deref() {
                    Some(rel) if !rel.trim().is_empty() && rel != "/" => {
                        resolve_existing_contained_path(&this.canonical_root, rel)?
                    }
                    _ => this.canonical_root.clone(),
                };

                if !target_dir.is_dir() {
                    return Err(ContextError::InvalidArgument(format!(
                        "`{}` is not a directory",
                        target_dir.display()
                    )));
                }

                let mut items = Vec::new();
                for entry in fs::read_dir(&target_dir)? {
                    let entry = entry?;
                    let raw_path = entry.path();
                    let Ok(canon_entry) = fs::canonicalize(&raw_path) else {
                        continue;
                    };
                    if !canon_entry.starts_with(&this.canonical_root) {
                        // Skip symlinks pointing outside the mount root.
                        continue;
                    }
                    let Ok(rel) = canon_entry.strip_prefix(&this.canonical_root) else {
                        continue;
                    };
                    if this.is_ignored_rel(rel) {
                        continue;
                    }
                    let meta = fs::metadata(&canon_entry)?;
                    let modified_ms = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_millis() as i64);
                    items.push(ContextItemMeta {
                        uri: this.format_uri(rel),
                        name: entry.file_name().to_string_lossy().into_owned(),
                        is_dir: meta.is_dir(),
                        size_bytes: meta.is_file().then_some(meta.len()),
                        modified_ms,
                    });
                }

                items.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(&b.name)));
                Ok(items)
            })
            .await?
        })
    }

    fn search<'a>(
        &'a self,
        query: &'a str,
        limit: usize,
    ) -> ContextBoxFuture<'a, Result<Vec<ContextSearchHit>, ContextError>> {
        Box::pin(async move {
            let this = self.clone();
            let query_owned = query.to_owned();
            tokio::task::spawn_blocking(move || {
                let trimmed = query_owned.trim();
                if trimmed.is_empty() || limit == 0 {
                    return Ok(Vec::new());
                }

                let regex = Regex::new(&format!("(?i){}", regex::escape(trimmed)))
                    .map_err(|err| ContextError::InvalidArgument(err.to_string()))?;

                let mut hits = Vec::new();
                for entry in WalkDir::new(&this.canonical_root)
                    .follow_links(false)
                    .into_iter()
                    .filter_map(std::result::Result::ok)
                {
                    if !entry.file_type().is_file() {
                        continue;
                    }
                    let Ok(canon) = fs::canonicalize(entry.path()) else {
                        continue;
                    };
                    if !canon.starts_with(&this.canonical_root) {
                        continue;
                    }
                    let Ok(rel) = canon.strip_prefix(&this.canonical_root) else {
                        continue;
                    };
                    if this.is_ignored_rel(rel) {
                        continue;
                    }

                    let rel_str = rel.to_string_lossy();
                    let name_bonus = if rel_str
                        .to_ascii_lowercase()
                        .contains(&trimmed.to_ascii_lowercase())
                    {
                        50
                    } else {
                        0
                    };

                    let Ok(bytes) = read_bounded_file(&canon, MAX_CONTEXT_ITEM_BYTES) else {
                        continue;
                    };
                    match std::str::from_utf8(&bytes) {
                        Ok(text) => {
                            let match_count = regex.find_iter(text).count();
                            if match_count > 0 || name_bonus > 0 {
                                hits.push(ContextSearchHit {
                                    uri: this.format_uri(rel),
                                    title: rel_str.into_owned(),
                                    snippet: extract_search_snippet(text, trimmed),
                                    score: match_count * 10 + name_bonus,
                                });
                            }
                        }
                        Err(_) if name_bonus > 0 => {
                            hits.push(ContextSearchHit {
                                uri: this.format_uri(rel),
                                title: rel_str.into_owned(),
                                snippet: String::new(),
                                score: name_bonus,
                            });
                        }
                        Err(_) => {}
                    }
                }

                hits.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.uri.cmp(&b.uri)));
                hits.truncate(limit);
                Ok(hits)
            })
            .await?
        })
    }

    fn read_item<'a>(
        &'a self,
        item_uri: &'a str,
    ) -> ContextBoxFuture<'a, Result<ContextItemContent, ContextError>> {
        Box::pin(async move {
            let this = self.clone();
            let rel_str = self.strip_uri_prefix(item_uri).to_owned();
            tokio::task::spawn_blocking(move || {
                let target = resolve_existing_contained_path(&this.canonical_root, &rel_str)?;
                if !target.is_file() {
                    return Err(ContextError::InvalidArgument(format!(
                        "`{}` is not a regular file",
                        target.display()
                    )));
                }
                let meta = fs::metadata(&target)?;
                let truncated = meta.len() as usize > MAX_CONTEXT_ITEM_BYTES;
                let bytes = read_bounded_file(&target, MAX_CONTEXT_ITEM_BYTES)?;
                let content = String::from_utf8_lossy(&bytes).into_owned();
                let rel = target.strip_prefix(&this.canonical_root).map_err(|_| {
                    ContextError::PathTraversalDenied {
                        path: rel_str.clone(),
                    }
                })?;

                Ok(ContextItemContent {
                    uri: this.format_uri(rel),
                    mime_type: guess_mime_type(&target).to_owned(),
                    content,
                    truncated,
                })
            })
            .await?
        })
    }

    fn read_raw_bytes<'a>(
        &'a self,
        item_uri: &'a str,
        max_bytes: usize,
    ) -> ContextBoxFuture<'a, Result<Option<ContextRawBytes>, ContextError>> {
        Box::pin(async move {
            let this = self.clone();
            let rel_str = self.strip_uri_prefix(item_uri).to_owned();
            tokio::task::spawn_blocking(move || {
                let target = resolve_existing_contained_path(&this.canonical_root, &rel_str)?;
                if !target.is_file() {
                    return Err(ContextError::InvalidArgument(format!(
                        "`{}` is not a regular file",
                        target.display()
                    )));
                }
                let meta = fs::metadata(&target)?;
                let bytes = read_bounded_file(&target, max_bytes)?;
                let rel = target.strip_prefix(&this.canonical_root).map_err(|_| {
                    ContextError::PathTraversalDenied {
                        path: rel_str.clone(),
                    }
                })?;
                Ok(Some(ContextRawBytes {
                    bytes,
                    total_size: meta.len(),
                    mime_type: guess_mime_type(&target).to_owned(),
                    uri: this.format_uri(rel),
                }))
            })
            .await?
        })
    }

    fn write_note<'a>(
        &'a self,
        rel_path: &'a str,
        markdown: &'a str,
    ) -> ContextBoxFuture<'a, Result<String, ContextError>> {
        Box::pin(async move {
            if !self.writable {
                return Err(ContextError::NotWritable(self.mount_id.clone()));
            }
            let this = self.clone();
            let rel_owned = rel_path.to_owned();
            let body_owned = markdown.to_owned();
            tokio::task::spawn_blocking(move || {
                let (target, rel) =
                    resolve_writable_contained_path(&this.canonical_root, &rel_owned)?;
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                    let canon_parent = fs::canonicalize(parent)?;
                    if !canon_parent.starts_with(&this.canonical_root) {
                        return Err(ContextError::PathTraversalDenied { path: rel_owned });
                    }
                }
                atomic_write_sync(&target, body_owned.as_bytes())?;
                Ok(this.format_uri(&rel))
            })
            .await?
        })
    }

    fn delete_note<'a>(
        &'a self,
        rel_path: &'a str,
    ) -> ContextBoxFuture<'a, Result<String, ContextError>> {
        Box::pin(async move {
            if !self.writable {
                return Err(ContextError::NotWritable(self.mount_id.clone()));
            }
            let this = self.clone();
            let rel_owned = self.strip_uri_prefix(rel_path).to_owned();
            tokio::task::spawn_blocking(move || {
                // Same containment checks as a write: no `..`, no absolute path, and every
                // existing ancestor resolves inside the mount (no symlinked folder).
                let (target, rel) =
                    resolve_writable_contained_path(&this.canonical_root, &rel_owned)?;
                let meta = fs::symlink_metadata(&target)?;
                if meta.is_dir() {
                    return Err(ContextError::InvalidArgument(format!(
                        "`{rel_owned}` is a folder; only note files can be deleted"
                    )));
                }
                if this.is_ignored_rel(&rel) {
                    return Err(ContextError::PathTraversalDenied { path: rel_owned });
                }
                // A symbolic link is removed itself; its target is never touched.
                fs::remove_file(&target)?;
                Ok(this.format_uri(&rel))
            })
            .await?
        })
    }

    fn sync_cache_mirror<'a>(
        &'a self,
        _cache_dir: &'a Path,
    ) -> ContextBoxFuture<'a, Result<SyncStats, ContextError>> {
        Box::pin(async move { Ok(SyncStats::default()) })
    }
}

fn validate_relative_components(rel: &str) -> Result<PathBuf, ContextError> {
    if rel.trim().is_empty() || rel.contains('\0') || rel.contains('\\') {
        return Err(ContextError::PathTraversalDenied {
            path: rel.to_owned(),
        });
    }
    let path = Path::new(rel);
    if path.is_absolute() {
        return Err(ContextError::PathTraversalDenied {
            path: rel.to_owned(),
        });
    }
    let mut clean = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Normal(seg) => clean.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(ContextError::PathTraversalDenied {
                    path: rel.to_owned(),
                });
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(ContextError::PathTraversalDenied {
            path: rel.to_owned(),
        });
    }
    Ok(clean)
}

fn resolve_existing_contained_path(
    canonical_root: &Path,
    rel: &str,
) -> Result<PathBuf, ContextError> {
    let clean_rel = validate_relative_components(rel)?;
    let candidate = canonical_root.join(&clean_rel);
    let canonical_target = match fs::canonicalize(&candidate) {
        Ok(p) => p,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(ContextError::Io(err));
        }
        Err(err) => return Err(err.into()),
    };
    if !canonical_target.starts_with(canonical_root) {
        return Err(ContextError::PathTraversalDenied {
            path: rel.to_owned(),
        });
    }
    Ok(canonical_target)
}

fn resolve_writable_contained_path(
    canonical_root: &Path,
    rel: &str,
) -> Result<(PathBuf, PathBuf), ContextError> {
    let clean_rel = validate_relative_components(rel)?;
    let candidate = canonical_root.join(&clean_rel);

    // Check existing target symlink if present.
    if candidate.exists() {
        let canon_existing = fs::canonicalize(&candidate)?;
        if !canon_existing.starts_with(canonical_root) {
            return Err(ContextError::PathTraversalDenied {
                path: rel.to_owned(),
            });
        }
    }

    // Check nearest existing ancestor directory is inside canonical_root (blocks symlinked subdirs).
    let mut ancestor = candidate.parent();
    while let Some(dir) = ancestor {
        if dir.exists() {
            let canon_dir = fs::canonicalize(dir)?;
            if !canon_dir.starts_with(canonical_root) {
                return Err(ContextError::PathTraversalDenied {
                    path: rel.to_owned(),
                });
            }
            break;
        }
        ancestor = dir.parent();
    }

    Ok((candidate, clean_rel))
}

fn read_bounded_file(path: &Path, max_bytes: usize) -> Result<Vec<u8>, ContextError> {
    use std::io::Read;
    let file = fs::File::open(path)?;
    let mut out = Vec::new();
    file.take(max_bytes as u64).read_to_end(&mut out)?;
    Ok(out)
}

fn atomic_write_sync(path: &Path, bytes: &[u8]) -> Result<(), ContextError> {
    let parent = path
        .parent()
        .ok_or_else(|| ContextError::InvalidArgument("path has no parent".to_owned()))?;
    let tmp_name = format!(".{}.tmp", Ulid::new().to_string().to_lowercase());
    let tmp_path = parent.join(tmp_name);

    let res = (|| -> Result<(), ContextError> {
        let mut f = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&tmp_path)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    })();

    if let Err(err) = res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }
    Ok(())
}

fn build_default_ignored_globs() -> Result<GlobSet, ContextError> {
    let mut builder = GlobSetBuilder::new();
    for pat in [
        ".git",
        ".git/**",
        "target",
        "target/**",
        "node_modules",
        "node_modules/**",
        ".DS_Store",
        "**/.DS_Store",
    ] {
        let glob = Glob::new(pat).map_err(|e| ContextError::InvalidArgument(e.to_string()))?;
        builder.add(glob);
    }
    builder
        .build()
        .map_err(|e| ContextError::InvalidArgument(e.to_string()))
}

pub(crate) fn guess_mime_type(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    match ext.as_deref() {
        Some("md" | "markdown" | "mdx") => "text/markdown",
        Some("json" | "jsonl") => "application/json",
        Some("toml") => "application/toml",
        Some("yaml" | "yml") => "text/yaml",
        Some("xml" | "plist") => "application/xml",
        Some("html" | "htm") => "text/html",
        Some("css") => "text/css",
        Some("js" | "mjs" | "cjs" | "jsx") => "text/javascript",
        Some("ts" | "mts" | "cts" | "tsx") => "text/typescript",
        Some("rs") => "text/x-rust",
        Some("py") => "text/x-python",
        Some("go") => "text/x-go",
        Some("sh" | "bash" | "zsh") => "text/x-shellscript",
        Some("sql") => "application/sql",
        Some("csv") => "text/csv",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        Some("pdf") => "application/pdf",
        _ => "text/plain",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use tempfile::TempDir;

    #[tokio::test]
    async fn local_dir_list_search_read_write_and_traversal_denial() -> Result<()> {
        let root_dir = TempDir::new()?;
        let outside_dir = TempDir::new()?;

        tokio::fs::write(outside_dir.path().join("secret.txt"), "top secret").await?;
        tokio::fs::create_dir_all(root_dir.path().join("docs")).await?;
        tokio::fs::write(
            root_dir.path().join("docs/architecture.md"),
            "# Architecture\nBot Swarm uses SQLite WAL and nono sandbox.\n",
        )
        .await?;

        // Create a symlink inside root pointing outside root.
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            outside_dir.path().join("secret.txt"),
            root_dir.path().join("escape_link.txt"),
        )?;

        let conn = LocalDirConnector::new("repo", root_dir.path(), Some("Repo".to_owned()), true)?;

        // List root items (symlink escape should not leak).
        let items = conn.list_items(None).await?;
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "docs");
        assert!(items[0].is_dir);

        // Search finds match inside docs/architecture.md.
        let hits = conn.search("SQLite WAL", 10).await?;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].uri, "local://repo/docs/architecture.md");

        // Read item works.
        let content = conn.read_item("local://repo/docs/architecture.md").await?;
        assert!(content.content.contains("nono sandbox"));
        assert!(!content.truncated);

        // Write note works.
        let note_uri = conn
            .write_note("notes/summary.md", "# Summary\nAll green.\n")
            .await?;
        assert_eq!(note_uri, "local://repo/notes/summary.md");
        assert!(root_dir.path().join("notes/summary.md").exists());

        // `../` traversal returns PathTraversalDenied.
        let err_parent = conn
            .read_item("../outside/secret.txt")
            .await
            .expect_err(".. traversal must be denied");
        assert!(matches!(
            err_parent,
            ContextError::PathTraversalDenied { .. }
        ));

        let err_write = conn
            .write_note("../../pwn.md", "bad")
            .await
            .expect_err("write traversal must be denied");
        assert!(matches!(
            err_write,
            ContextError::PathTraversalDenied { .. }
        ));

        // Symlink escape outside mount root returns PathTraversalDenied.
        #[cfg(unix)]
        {
            let err_symlink = conn
                .read_item("escape_link.txt")
                .await
                .expect_err("symlink escape must be denied");
            assert!(matches!(
                err_symlink,
                ContextError::PathTraversalDenied { .. }
            ));
        }

        Ok(())
    }

    #[tokio::test]
    async fn delete_note_stays_inside_a_writable_mount() -> Result<()> {
        let root_dir = TempDir::new()?;
        let outside_dir = TempDir::new()?;
        let outside = outside_dir.path().join("keep.md");
        std::fs::write(&outside, "keep")?;
        let conn = LocalDirConnector::new("notes", root_dir.path(), None, true)?;
        conn.write_note("a/b.md", "x").await?;
        assert_eq!(conn.delete_note("a/b.md").await?, "local://notes/a/b.md");
        assert!(!root_dir.path().join("a/b.md").exists());
        conn.write_note("c.md", "x").await?;
        conn.delete_note("local://notes/c.md").await?;
        assert!(!root_dir.path().join("c.md").exists());

        // Missing files, folders and paths that leave the mount are refused.
        assert!(matches!(
            conn.delete_note("a/b.md").await,
            Err(ContextError::Io(_))
        ));
        assert!(matches!(
            conn.delete_note("a").await,
            Err(ContextError::InvalidArgument(_))
        ));
        for bad in ["../keep.md", "/etc/hosts", ""] {
            assert!(conn.delete_note(bad).await.is_err(), "{bad}");
        }
        #[cfg(unix)]
        {
            // A symlinked folder is not entered, and a link to a file outside is refused.
            std::os::unix::fs::symlink(outside_dir.path(), root_dir.path().join("out"))?;
            assert!(matches!(
                conn.delete_note("out/keep.md").await,
                Err(ContextError::PathTraversalDenied { .. })
            ));
            std::os::unix::fs::symlink(&outside, root_dir.path().join("link.md"))?;
            assert!(matches!(
                conn.delete_note("link.md").await,
                Err(ContextError::PathTraversalDenied { .. })
            ));
            assert!(outside.exists());
        }

        // A read-only mount refuses deletes.
        let read_only = LocalDirConnector::new("repo", root_dir.path(), None, false)?;
        std::fs::write(root_dir.path().join("r.md"), "x")?;
        assert!(matches!(
            read_only.delete_note("r.md").await,
            Err(ContextError::NotWritable(_))
        ));
        assert!(root_dir.path().join("r.md").exists());
        Ok(())
    }
}
