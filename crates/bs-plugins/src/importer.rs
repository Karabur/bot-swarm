//! Safe `.zip` package importer (zip-slip blocked) and exporter (`T5.4`, `FR-U12`).

use crate::error::{PluginError, Result};
use crate::manifest::ExtensionManifest;
use crate::overlay::{collect_relative_files, copy_dir_recursive};
use std::fs::{self, File};
use std::io::{Cursor, Read, Seek, Write};
use std::path::{Component, Path, PathBuf};
use ulid::Ulid;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

pub(crate) struct TempStagingDir {
    path: PathBuf,
}

impl TempStagingDir {
    pub(crate) fn new(prefix: &str) -> Result<Self> {
        let dir = std::env::temp_dir().join(format!(
            "{prefix}_{}",
            Ulid::new().to_string().to_lowercase()
        ));
        fs::create_dir_all(&dir)?;
        Ok(Self { path: dir })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempStagingDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Validates a zip entry path to block absolute paths, drive prefixes, and `..` traversal.
pub fn validate_zip_entry_name(raw_name: &str) -> Result<PathBuf> {
    if raw_name.is_empty() || raw_name.contains('\0') {
        return Err(PluginError::InvalidZipPath(raw_name.to_owned()));
    }
    if raw_name.starts_with('/') || raw_name.starts_with('\\') {
        return Err(PluginError::InvalidZipPath(raw_name.to_owned()));
    }
    // Reject backslashes that might smuggle `..\` on mixed platforms
    if raw_name.contains('\\') {
        return Err(PluginError::InvalidZipPath(raw_name.to_owned()));
    }

    let path = Path::new(raw_name);
    let mut clean = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Normal(seg) => clean.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(PluginError::InvalidZipPath(raw_name.to_owned()));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(PluginError::InvalidZipPath(raw_name.to_owned()));
    }
    Ok(clean)
}

/// Imports a `.zip` package into `installed_dir/<manifest.id>/` after blocking any
/// zip-slip traversal entries and validating `manifest.toml`.
pub fn import_zip(zip_path: &Path, installed_dir: &Path) -> Result<ExtensionManifest> {
    let file = File::open(zip_path)?;
    let staging = TempStagingDir::new("bs_import")?;
    extract_zip_reader_safely(file, staging.path())?;

    let pkg_root = locate_manifest_root(staging.path())?;
    let manifest = ExtensionManifest::from_file(&pkg_root.join("manifest.toml"))?;

    fs::create_dir_all(installed_dir)?;
    let target_dir = installed_dir.join(&manifest.id);
    if target_dir.exists() {
        fs::remove_dir_all(&target_dir)?;
    }
    copy_dir_recursive(&pkg_root, &target_dir)?;

    Ok(manifest)
}

/// Exports a package directory to a `.zip` archive after validating `manifest.toml`.
pub fn export_zip(package_dir: &Path, out_zip_path: &Path) -> Result<()> {
    let _manifest = ExtensionManifest::from_file(&package_dir.join("manifest.toml"))?;
    if let Some(parent) = out_zip_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let bytes = zip_dir_to_bytes(package_dir)?;
    fs::write(out_zip_path, bytes)?;
    Ok(())
}

/// Serializes all files inside `dir` deterministically into an in-memory `.zip` archive.
pub fn zip_dir_to_bytes(dir: &Path) -> Result<Vec<u8>> {
    let files = collect_relative_files(dir)?;
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut writer = ZipWriter::new(&mut cursor);
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for (rel, full_path) in files {
            writer.start_file(&rel, options)?;
            let content = fs::read(&full_path)?;
            writer.write_all(&content)?;
        }
        writer.finish()?;
    }
    Ok(cursor.into_inner())
}

/// Safely extracts an in-memory `.zip` archive into `dest_dir` (blocking zip-slip).
pub fn extract_zip_bytes_safely(bytes: &[u8], dest_dir: &Path) -> Result<()> {
    extract_zip_reader_safely(Cursor::new(bytes), dest_dir)
}

/// Largest compressed `.zip` package archive an import accepts (64 MiB).
pub const MAX_ZIP_ARCHIVE_BYTES: usize = 64 * 1024 * 1024;

/// Most bytes all entries of a package archive may expand to.
pub const MAX_ZIP_UNCOMPRESSED_BYTES: u64 = 256 * 1024 * 1024;

/// Most bytes one entry of a package archive may expand to.
pub const MAX_ZIP_ENTRY_BYTES: u64 = 64 * 1024 * 1024;

/// Most entries (files and directories) a package archive may hold.
pub const MAX_ZIP_ENTRIES: usize = 10_000;

/// Extraction limits for a `.zip` package archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZipLimits {
    /// Most bytes all entries together may expand to.
    pub max_total_bytes: u64,
    /// Most bytes one entry may expand to.
    pub max_entry_bytes: u64,
    /// Most entries the archive may hold.
    pub max_entries: usize,
}

impl Default for ZipLimits {
    fn default() -> Self {
        Self {
            max_total_bytes: MAX_ZIP_UNCOMPRESSED_BYTES,
            max_entry_bytes: MAX_ZIP_ENTRY_BYTES,
            max_entries: MAX_ZIP_ENTRIES,
        }
    }
}

fn extract_zip_reader_safely<R: Read + Seek>(reader: R, dest_dir: &Path) -> Result<()> {
    extract_zip_reader_with_limits(reader, dest_dir, ZipLimits::default())
}

/// Extracts `reader` into `dest_dir` with `limits`.
///
/// Every entry path is checked before anything is written (zip-slip, absolute paths,
/// duplicate names after normalization). Entries are streamed to disk, and the bytes are
/// counted as they are written, so a forged `size` in the archive header cannot get past
/// the per-entry or total budget.
fn extract_zip_reader_with_limits<R: Read + Seek>(
    reader: R,
    dest_dir: &Path,
    limits: ZipLimits,
) -> Result<()> {
    let mut archive = ZipArchive::new(reader)?;
    if archive.len() > limits.max_entries {
        return Err(PluginError::ZipLimit(format!(
            "the archive has {} entries; the limit is {}",
            archive.len(),
            limits.max_entries
        )));
    }
    fs::create_dir_all(dest_dir)?;

    // First pass: validate EVERY entry path and the declared sizes before writing anything.
    let mut seen_files = std::collections::HashSet::new();
    let mut seen_dirs = std::collections::HashSet::new();
    let mut declared_total: u64 = 0;
    for idx in 0..archive.len() {
        let entry = archive.by_index(idx)?;
        let name = entry.name().to_owned();
        if entry.is_dir() {
            let trimmed = name.trim_end_matches('/');
            if !trimmed.is_empty() {
                seen_dirs.insert(validate_zip_entry_name(trimmed)?);
            }
            continue;
        }
        let rel = validate_zip_entry_name(&name)?;
        if entry.size() > limits.max_entry_bytes {
            return Err(PluginError::ZipLimit(format!(
                "entry `{name}` expands to more than {} bytes",
                limits.max_entry_bytes
            )));
        }
        declared_total = declared_total.saturating_add(entry.size());
        if declared_total > limits.max_total_bytes {
            return Err(PluginError::ZipLimit(format!(
                "the archive expands to more than {} bytes",
                limits.max_total_bytes
            )));
        }
        if !seen_files.insert(rel) {
            return Err(PluginError::ZipLimit(format!(
                "entry `{name}` appears more than once"
            )));
        }
    }
    if let Some(clash) = seen_files.iter().find(|f| seen_dirs.contains(*f)) {
        return Err(PluginError::ZipLimit(format!(
            "`{}` is both a file and a directory",
            clash.display()
        )));
    }

    let mut written_total: u64 = 0;
    for idx in 0..archive.len() {
        let mut entry = archive.by_index(idx)?;
        let name = entry.name().to_owned();
        if entry.is_dir() {
            let trimmed = name.trim_end_matches('/');
            if !trimmed.is_empty() {
                let rel = validate_zip_entry_name(trimmed)?;
                fs::create_dir_all(dest_dir.join(rel))?;
            }
            continue;
        }
        let rel = validate_zip_entry_name(&name)?;
        let out_path = dest_dir.join(&rel);
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let entry_budget = limits
            .max_entry_bytes
            .min(limits.max_total_bytes.saturating_sub(written_total));
        let mut out = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&out_path)?;
        // Read one byte past the budget so going over it is seen, not silently truncated.
        let copied = std::io::copy(
            &mut (&mut entry).take(entry_budget.saturating_add(1)),
            &mut out,
        )?;
        if copied > entry_budget {
            drop(out);
            let _ = fs::remove_file(&out_path);
            return Err(PluginError::ZipLimit(if copied > limits.max_entry_bytes {
                format!(
                    "entry `{name}` expands to more than {} bytes",
                    limits.max_entry_bytes
                )
            } else {
                format!(
                    "the archive expands to more than {} bytes",
                    limits.max_total_bytes
                )
            }));
        }
        written_total = written_total.saturating_add(copied);
    }

    Ok(())
}

fn locate_manifest_root(staging_dir: &Path) -> Result<PathBuf> {
    if staging_dir.join("manifest.toml").is_file() {
        return Ok(staging_dir.to_path_buf());
    }
    let mut subdirs = Vec::new();
    for entry in fs::read_dir(staging_dir)? {
        let entry = entry?;
        if entry.path().is_dir() {
            subdirs.push(entry.path());
        }
    }
    if subdirs.len() == 1 && subdirs[0].join("manifest.toml").is_file() {
        return Ok(subdirs.remove(0));
    }
    Err(PluginError::ManifestParse(
        "zip archive missing manifest.toml at root".to_owned(),
    ))
}

/// Longest time a Git package fetch may take.
pub const GIT_IMPORT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// Most bytes a fetched Git package may hold (files of the checked-out tree).
pub const MAX_GIT_PACKAGE_BYTES: u64 = 32 * 1024 * 1024;

/// Most bytes the staging directory of a Git import may hold while `git` fetches and checks
/// out (objects plus the checked-out tree). It is watched while `git` runs, and `git` is
/// stopped as soon as it goes over, so a hostile repository cannot fill the disk.
pub const MAX_GIT_FETCH_BYTES: u64 = 3 * MAX_GIT_PACKAGE_BYTES;

/// How often the staging directory is measured while `git` runs.
const GIT_SIZE_POLL: std::time::Duration = std::time::Duration::from_millis(100);

/// Most bytes of `git` output kept (the rest is read and dropped).
const MAX_GIT_OUTPUT_BYTES: u64 = 64 * 1024;

/// Global `git` options for a package fetch, on top of
/// [`bs_sandbox::HOST_GIT_HARDENING`] (no `core.fsmonitor`, no hooks):
/// no `ext::`/`fd::` transports (they run commands), no submodules, no credential prompt
/// on a terminal, and no LFS or other filters from the fetched tree.
const GIT_IMPORT_HARDENING: &[&str] = &[
    "-c",
    "protocol.ext.allow=never",
    "-c",
    "protocol.fd.allow=never",
    "-c",
    "protocol.file.allow=always",
    "-c",
    "protocol.http.allow=never",
    "-c",
    "submodule.recurse=false",
    "-c",
    "core.symlinks=false",
    "-c",
    "core.autocrlf=false",
    "-c",
    "filter.lfs.smudge=",
    "-c",
    "filter.lfs.process=",
    "-c",
    "filter.lfs.required=false",
    "-c",
    "advice.detachedHead=false",
];

/// Checks that `url` names a Git repository Bot Swarm may fetch a package from:
/// `https://`, `ssh://`, `git://`, `file://`, `user@host:path`, or an absolute local path.
/// Plain `http://` is rejected (anyone on the path could change the package), and so is
/// anything that could be read as a `git` option or a command transport.
pub fn validate_git_source(url: &str) -> Result<()> {
    let url = url.trim();
    let bad = |why: &str| Err(PluginError::GitImport(format!("`{url}`: {why}")));
    if url.is_empty() || url.len() > 2048 {
        return bad("the repository URL is empty or too long");
    }
    if url.starts_with('-') {
        return bad("a repository URL cannot start with `-`");
    }
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return bad("the repository URL contains spaces or control characters");
    }
    if url.contains("::") {
        return bad("transport helpers (`<transport>::<address>`) are not allowed");
    }
    if url.to_ascii_lowercase().starts_with("http://") {
        return bad("plain http:// is not allowed; use https://");
    }
    let allowed_scheme = ["https://", "ssh://", "git://", "file://"]
        .iter()
        .any(|scheme| url.to_ascii_lowercase().starts_with(scheme));
    let scp_like = !url.contains("://")
        && url
            .split_once(':')
            .is_some_and(|(host, _)| !host.is_empty() && !host.contains('/'));
    let local = url.starts_with('/');
    if !(allowed_scheme || scp_like || local) {
        return bad(
            "use an https://, ssh://, git://, file:// or user@host:path URL, or an absolute path",
        );
    }
    Ok(())
}

/// Checks a Git ref (tag, branch or commit) given for a package import.
pub fn validate_git_ref(git_ref: &str) -> Result<()> {
    let ok = !git_ref.is_empty()
        && git_ref.len() <= 255
        && !git_ref.starts_with('-')
        && !git_ref.starts_with('/')
        && !git_ref.contains("..")
        && !git_ref.ends_with('/')
        && !git_ref.ends_with(".lock")
        && git_ref
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/'));
    if ok {
        Ok(())
    } else {
        Err(PluginError::GitImport(format!(
            "`{git_ref}` is not a valid tag, branch or commit"
        )))
    }
}

/// Fetches `git_ref` (a tag, branch or commit) of the repository at `url` into `dest`, a new
/// empty directory, and returns the commit that was checked out.
///
/// Runs `git` on the host (not in an agent sandbox) with hardened options
/// ([`bs_sandbox::HOST_GIT_HARDENING`] plus no command transports, no submodules, no
/// filters), no terminal prompts, and no system or global git config, so neither the fetched
/// repository nor the user's config can run code. While `git` fetches and checks out, `dest`
/// is measured, and `git` is stopped once it holds more than [`MAX_GIT_FETCH_BYTES`]. After
/// the checkout the `.git` directory is removed. A tree with symbolic links, or over
/// [`MAX_GIT_PACKAGE_BYTES`], is rejected.
pub async fn clone_git_package(url: &str, git_ref: &str, dest: &Path) -> Result<String> {
    clone_git_package_within(url, git_ref, dest, MAX_GIT_FETCH_BYTES).await
}

async fn clone_git_package_within(
    url: &str,
    git_ref: &str,
    dest: &Path,
    fetch_limit: u64,
) -> Result<String> {
    validate_git_source(url)?;
    validate_git_ref(git_ref)?;
    fs::create_dir_all(dest)?;
    if fs::read_dir(dest)?.next().is_some() {
        return Err(PluginError::GitImport(
            "the destination directory is not empty".to_owned(),
        ));
    }
    let git = |args: &[&str]| {
        let mut cmd = tokio::process::Command::new("git");
        cmd.args(bs_sandbox::HOST_GIT_HARDENING)
            .args(GIT_IMPORT_HARDENING)
            .arg("-C")
            .arg(dest)
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_ASKPASS", "/bin/false")
            .env("SSH_ASKPASS", "/bin/false")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_CONFIG_PARAMETERS")
            .env_remove("GIT_EXEC_PATH")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        cmd
    };
    let run = |cmd: tokio::process::Command, what: &'static str| {
        run_git_watched(cmd, what, dest, fetch_limit)
    };

    run(git(&["init", "--quiet"]), "init").await?;
    let url_arg = url.trim();
    run(
        git(&[
            "fetch",
            "--quiet",
            "--depth=1",
            "--no-tags",
            "--no-recurse-submodules",
            "--",
            url_arg,
            git_ref,
        ]),
        "fetch",
    )
    .await?;
    run(
        git(&["checkout", "--quiet", "--detach", "FETCH_HEAD"]),
        "checkout",
    )
    .await?;
    let commit = run(git(&["rev-parse", "HEAD"]), "rev-parse").await?;
    fs::remove_dir_all(dest.join(".git"))?;
    check_fetched_tree(dest)?;
    Ok(commit)
}

/// Runs one `git` command with [`GIT_IMPORT_TIMEOUT`], and stops it as soon as `watch`
/// holds more than `limit` bytes (measured every [`GIT_SIZE_POLL`] and once more at the end).
/// Returns its trimmed standard output.
async fn run_git_watched(
    mut cmd: tokio::process::Command,
    what: &'static str,
    watch: &Path,
    limit: u64,
) -> Result<String> {
    use tokio::io::AsyncReadExt;

    async fn read_capped<R: tokio::io::AsyncRead + Unpin>(reader: Option<R>) -> Vec<u8> {
        let mut buf = Vec::new();
        if let Some(mut reader) = reader {
            let _ = (&mut reader)
                .take(MAX_GIT_OUTPUT_BYTES)
                .read_to_end(&mut buf)
                .await;
            let _ = tokio::io::copy(&mut reader, &mut tokio::io::sink()).await;
        }
        buf
    }

    let too_large = || {
        PluginError::GitImport(format!(
            "the repository is larger than {limit} bytes (stopped during `git {what}`)"
        ))
    };
    let measure = |dir: std::path::PathBuf| async move {
        tokio::task::spawn_blocking(move || dir_size(&dir))
            .await
            .unwrap_or(0)
    };

    let mut child = cmd
        .spawn()
        .map_err(|err| PluginError::GitImport(format!("cannot run git: {err}")))?;
    let stdout = tokio::spawn(read_capped(child.stdout.take()));
    let stderr = tokio::spawn(read_capped(child.stderr.take()));

    let deadline = tokio::time::sleep(GIT_IMPORT_TIMEOUT);
    tokio::pin!(deadline);
    let mut poll = tokio::time::interval(GIT_SIZE_POLL);
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let status = loop {
        tokio::select! {
            status = child.wait() => {
                break status
                    .map_err(|err| PluginError::GitImport(format!("cannot run git: {err}")))?;
            }
            () = &mut deadline => {
                let _ = child.kill().await;
                return Err(PluginError::GitImport(format!("`git {what}` took too long")));
            }
            _ = poll.tick() => {
                if measure(watch.to_path_buf()).await > limit {
                    let _ = child.kill().await;
                    return Err(too_large());
                }
            }
        }
    };
    if measure(watch.to_path_buf()).await > limit {
        return Err(too_large());
    }
    let stdout = stdout.await.unwrap_or_default();
    let stderr = stderr.await.unwrap_or_default();
    if !status.success() {
        let stderr = String::from_utf8_lossy(&stderr);
        let detail: String = stderr.trim().chars().take(600).collect();
        return Err(PluginError::GitImport(format!(
            "`git {what}` failed: {detail}"
        )));
    }
    Ok(String::from_utf8_lossy(&stdout).trim().to_owned())
}

/// Bytes of the regular files under `root` (symbolic links are not followed). Entries that
/// vanish while it walks (git renames temporary files) are skipped.
fn dir_size(root: &Path) -> u64 {
    let mut total: u64 = 0;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if meta.is_dir() {
                stack.push(entry.path());
            } else if meta.is_file() {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

/// Rejects symbolic links and trees over [`MAX_GIT_PACKAGE_BYTES`].
fn check_fetched_tree(root: &Path) -> Result<()> {
    let mut total: u64 = 0;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let meta = fs::symlink_metadata(entry.path())?;
            if meta.file_type().is_symlink() {
                return Err(PluginError::GitImport(format!(
                    "the package contains a symbolic link (`{}`)",
                    entry
                        .path()
                        .strip_prefix(root)
                        .unwrap_or(&entry.path())
                        .display()
                )));
            }
            if meta.is_dir() {
                stack.push(entry.path());
            } else {
                total = total.saturating_add(meta.len());
                if total > MAX_GIT_PACKAGE_BYTES {
                    return Err(PluginError::GitImport(format!(
                        "the package is larger than {MAX_GIT_PACKAGE_BYTES} bytes"
                    )));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use tempfile::TempDir;

    #[test]
    fn rejects_zip_slip_traversal_entries() -> Result<()> {
        let tmp = TempDir::new()?;
        let evil_zip = tmp.path().join("evil.zip");
        {
            let file = File::create(&evil_zip)?;
            let mut zw = ZipWriter::new(file);
            let opts = SimpleFileOptions::default();
            zw.start_file("../../etc/passwd", opts)?;
            zw.write_all(b"pwned")?;
            zw.finish()?;
        }

        let installed = tmp.path().join("installed");
        let err = import_zip(&evil_zip, &installed);
        assert!(
            matches!(err, Err(PluginError::InvalidZipPath(_))),
            "expected InvalidZipPath, got {err:?}"
        );
        assert!(!tmp.path().join("etc").exists());

        // Also verify absolute path rejection
        let abs_zip = tmp.path().join("abs.zip");
        {
            let file = File::create(&abs_zip)?;
            let mut zw = ZipWriter::new(file);
            zw.start_file("/tmp/evil.txt", SimpleFileOptions::default())?;
            zw.write_all(b"x")?;
            zw.finish()?;
        }
        assert!(matches!(
            import_zip(&abs_zip, &installed),
            Err(PluginError::InvalidZipPath(_))
        ));
        Ok(())
    }

    #[test]
    fn export_and_import_round_trip_valid_package() -> Result<()> {
        let tmp = TempDir::new()?;
        let src = tmp.path().join("src_pkg");
        fs::create_dir_all(&src)?;
        fs::write(
            src.join("manifest.toml"),
            "id = \"shared-skin\"\nkind = \"skin\"\nversion = \"0.2.0\"\napi_version = 1\n",
        )?;
        fs::write(src.join("index.html"), "<h1>Hi</h1>")?;

        let archive_path = tmp.path().join("shared-skin.zip");
        export_zip(&src, &archive_path)?;

        let installed = tmp.path().join("installed");
        let manifest = import_zip(&archive_path, &installed)?;
        assert_eq!(manifest.id, "shared-skin");
        assert_eq!(
            fs::read_to_string(installed.join("shared-skin/index.html"))?,
            "<h1>Hi</h1>"
        );
        Ok(())
    }

    fn zip_with(entries: &[(&str, &[u8])]) -> Result<Vec<u8>> {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut zw = ZipWriter::new(&mut cursor);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            for (name, data) in entries {
                zw.start_file(*name, opts)?;
                zw.write_all(data)?;
            }
            zw.finish()?;
        }
        Ok(cursor.into_inner())
    }

    fn small_limits() -> ZipLimits {
        ZipLimits {
            max_total_bytes: 3_000,
            max_entry_bytes: 2_000,
            max_entries: 4,
        }
    }

    #[test]
    fn zip_bomb_entry_over_the_entry_cap_is_rejected() -> Result<()> {
        let tmp = TempDir::new()?;
        let big = vec![0u8; 5_000];
        let bytes = zip_with(&[("manifest.toml", b"x"), ("big.bin", &big)])?;
        let err = extract_zip_reader_with_limits(Cursor::new(bytes), tmp.path(), small_limits());
        assert!(matches!(err, Err(PluginError::ZipLimit(_))), "{err:?}");
        assert!(!tmp.path().join("big.bin").exists());
        Ok(())
    }

    #[test]
    fn zip_total_budget_entry_count_and_duplicates_are_enforced() -> Result<()> {
        let tmp = TempDir::new()?;
        let chunk = vec![7u8; 1_500];
        let bytes = zip_with(&[("a", &chunk), ("b", &chunk), ("c", &chunk)])?;
        let err = extract_zip_reader_with_limits(
            Cursor::new(bytes),
            &tmp.path().join("t"),
            small_limits(),
        );
        assert!(
            matches!(err, Err(PluginError::ZipLimit(_))),
            "total: {err:?}"
        );

        let bytes = zip_with(&[
            ("a", b"1"),
            ("b", b"1"),
            ("c", b"1"),
            ("d", b"1"),
            ("e", b"1"),
        ])?;
        let err = extract_zip_reader_with_limits(
            Cursor::new(bytes),
            &tmp.path().join("n"),
            small_limits(),
        );
        assert!(
            matches!(err, Err(PluginError::ZipLimit(_))),
            "count: {err:?}"
        );

        let bytes = zip_with(&[("manifest.toml", b"one"), ("./manifest.toml", b"two")])?;
        let err = extract_zip_bytes_safely(&bytes, &tmp.path().join("d"));
        assert!(matches!(err, Err(PluginError::ZipLimit(_))), "dup: {err:?}");
        Ok(())
    }

    /// Rewrites the uncompressed-size field of every local and central header to `size`.
    fn forge_uncompressed_size(bytes: &mut [u8], size: u32) {
        let mut i = 0;
        while i + 4 <= bytes.len() {
            let sig = u32::from_le_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
            let field = match sig {
                0x0403_4b50 => Some(i + 22),
                0x0201_4b50 => Some(i + 24),
                _ => None,
            };
            if let Some(at) = field {
                if at + 4 <= bytes.len() {
                    bytes[at..at + 4].copy_from_slice(&size.to_le_bytes());
                }
            }
            i += 1;
        }
    }

    #[test]
    fn forged_entry_size_does_not_get_past_the_counting_reader() -> Result<()> {
        let tmp = TempDir::new()?;
        let big = vec![0u8; 50_000];
        let mut bytes = zip_with(&[("big.bin", &big)])?;
        forge_uncompressed_size(&mut bytes, 10);
        let dest = tmp.path().join("f");
        let err = extract_zip_reader_with_limits(Cursor::new(bytes), &dest, small_limits());
        assert!(err.is_err(), "a forged size must not extract: {err:?}");
        let written = fs::metadata(dest.join("big.bin"))
            .map(|m| m.len())
            .unwrap_or(0);
        assert!(written <= small_limits().max_entry_bytes, "{written}");
        Ok(())
    }

    /// Runs `git` with `args` in `dir` (test helper).
    fn git_in(dir: &Path, args: &[&str]) -> Result<()> {
        let status = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "init.defaultBranch=main",
            ])
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()?;
        anyhow::ensure!(status.success(), "git {args:?} failed");
        Ok(())
    }

    #[tokio::test]
    async fn git_fetch_is_stopped_when_the_repository_is_too_large() -> Result<()> {
        use rand::RngCore;
        let tmp = TempDir::new()?;
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&repo)?;
        git_in(&repo, &["init", "--quiet"])?;
        fs::write(
            repo.join("manifest.toml"),
            "id = \"big\"\nkind = \"skin\"\nversion = \"0.1.0\"\napi_version = 1\n",
        )?;
        // Random bytes do not compress, so the pack is as large as the file.
        let mut blob = vec![0u8; 2 * 1024 * 1024];
        rand::rngs::OsRng.fill_bytes(&mut blob);
        fs::write(repo.join("blob.bin"), &blob)?;
        git_in(&repo, &["add", "."])?;
        git_in(&repo, &["commit", "--quiet", "-m", "big"])?;
        let url = format!("file://{}", repo.display());

        let dest = tmp.path().join("small");
        let err = clone_git_package_within(&url, "main", &dest, 512 * 1024).await;
        match err {
            Err(PluginError::GitImport(msg)) => assert!(msg.contains("larger than"), "{msg}"),
            other => anyhow::bail!("expected a size error, got {other:?}"),
        }
        assert!(!dest.join("blob.bin").exists());

        // The same repository fits the default limit.
        let dest = tmp.path().join("fits");
        clone_git_package(&url, "main", &dest).await?;
        assert!(dest.join("blob.bin").is_file());
        assert!(!dest.join(".git").exists());
        Ok(())
    }

    #[test]
    fn git_sources_and_refs_are_checked() {
        for ok in [
            "https://github.com/acme/skin.git",
            "ssh://git@example.com/acme/skin.git",
            "git@github.com:acme/skin.git",
            "file:///srv/git/skin.git",
            "/srv/git/skin.git",
        ] {
            assert!(validate_git_source(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "http://github.com/acme/skin.git",
            "HTTP://github.com/acme/skin.git",
            "--upload-pack=touch /tmp/x",
            "ext::sh -c touch% /tmp/pwned",
            "fd::17",
            "relative/path",
            "https://example.com/a b",
        ] {
            assert!(validate_git_source(bad).is_err(), "{bad}");
        }
        for ok in ["v1.0.0", "main", "release/2", "0123abcd"] {
            assert!(validate_git_ref(ok).is_ok(), "{ok}");
        }
        for bad in ["", "-x", "a..b", "/abs", "v1 0", "x.lock", "a;b"] {
            assert!(validate_git_ref(bad).is_err(), "{bad}");
        }
    }
}
