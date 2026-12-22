//! Vault-backed `SshDir` remote context connector over `SshTransport` (`T4.5`, `FR-U6`, `FR-S5`, `SEC-S1`).

use crate::context::{
    extract_search_snippet, ContextBoxFuture, ContextConnector, ContextError, ContextItemContent,
    ContextItemMeta, ContextMountSummary, ContextSearchHit, SyncStats, MAX_CONTEXT_ITEM_BYTES,
};
use bs_vault::SecretScrubber;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, RwLock};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

/// Target SSH endpoint configuration derived from `ContextMountSpec::SshDir`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshTarget {
    pub host: String,
    pub port: u16,
    pub user: Option<String>,
    pub base_path: String,
    pub credential: String,
    pub known_hosts_path: Option<PathBuf>,
    pub expected_host_key_sha256: Option<String>,
}

impl SshTarget {
    /// Creates an [`SshTarget`] with default SSH port `22`.
    pub fn new(
        host: impl Into<String>,
        base_path: impl Into<String>,
        credential: impl Into<String>,
    ) -> Self {
        Self {
            host: host.into(),
            port: 22,
            user: None,
            base_path: base_path.into(),
            credential: credential.into(),
            known_hosts_path: None,
            expected_host_key_sha256: None,
        }
    }

    fn destination(&self) -> String {
        match &self.user {
            Some(user) if !user.is_empty() => format!("{user}@{}", self.host),
            _ => self.host.clone(),
        }
    }
}

/// Async transport abstraction for SSH/SFTP operations so production uses `/usr/bin/ssh` +
/// `/usr/bin/sftp` (`BatchMode=yes`, `StrictHostKeyChecking=yes`) while tests use [`MockSshTransport`].
pub trait SshTransport: Send + Sync {
    /// Lists directory entries at `remote_dir`.
    fn list_dir<'a>(
        &'a self,
        target: &'a SshTarget,
        remote_dir: &'a str,
    ) -> ContextBoxFuture<'a, Result<Vec<ContextItemMeta>, ContextError>>;

    /// Reads at most `max_bytes` from `remote_file`.
    fn read_file<'a>(
        &'a self,
        target: &'a SshTarget,
        remote_file: &'a str,
        max_bytes: usize,
    ) -> ContextBoxFuture<'a, Result<Vec<u8>, ContextError>>;

    /// Writes `bytes` to `remote_file`.
    fn write_file<'a>(
        &'a self,
        target: &'a SshTarget,
        remote_file: &'a str,
        bytes: &'a [u8],
    ) -> ContextBoxFuture<'a, Result<(), ContextError>>;

    /// Searches `remote_dir` for `query`, returning matching lines (`path:line:snippet`).
    fn exec_search<'a>(
        &'a self,
        target: &'a SshTarget,
        remote_dir: &'a str,
        query: &'a str,
        limit: usize,
    ) -> ContextBoxFuture<'a, Result<String, ContextError>>;
}

/// Validates and joins a relative path onto `base_path`, strictly rejecting `..` traversals,
/// absolute escapes, and shell metacharacters.
pub fn resolve_contained_remote_path(base_path: &str, rel: &str) -> Result<String, ContextError> {
    validate_safe_remote_component(base_path, true)?;
    if rel.trim().is_empty() || rel == "/" || rel == "." {
        return Ok(base_path.trim_end_matches('/').to_owned());
    }
    validate_safe_remote_component(rel, false)?;

    let trimmed = rel.trim_start_matches('/');
    if rel.starts_with('/') {
        return Err(ContextError::PathTraversalDenied {
            path: rel.to_owned(),
        });
    }

    let mut clean_segments = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(ContextError::PathTraversalDenied {
                path: rel.to_owned(),
            });
        }
        clean_segments.push(seg);
    }

    if clean_segments.is_empty() {
        return Ok(base_path.trim_end_matches('/').to_owned());
    }

    let base = base_path.trim_end_matches('/');
    Ok(format!("{base}/{}", clean_segments.join("/")))
}

fn validate_safe_remote_component(
    input: &str,
    allow_leading_slash: bool,
) -> Result<(), ContextError> {
    if input.is_empty() || input.contains('\0') || input.contains('\\') {
        return Err(ContextError::PathTraversalDenied {
            path: input.to_owned(),
        });
    }
    if !allow_leading_slash && input.starts_with('/') {
        return Err(ContextError::PathTraversalDenied {
            path: input.to_owned(),
        });
    }
    if input.chars().any(is_shell_metachar) {
        return Err(ContextError::RemoteCommandRejected {
            reason: format!("disallowed shell metacharacter in remote path `{input}`"),
        });
    }
    Ok(())
}

fn is_shell_metachar(ch: char) -> bool {
    matches!(
        ch,
        '`' | '$'
            | ';'
            | '|'
            | '&'
            | '>'
            | '<'
            | '\n'
            | '\r'
            | '\''
            | '"'
            | '('
            | ')'
            | '{'
            | '}'
            | '*'
            | '?'
    )
}

fn validate_safe_search_query(query: &str) -> Result<(), ContextError> {
    if query.trim().is_empty() {
        return Err(ContextError::InvalidArgument(
            "search query cannot be empty".to_owned(),
        ));
    }
    if query.contains('\0') || query.chars().any(is_shell_metachar) {
        return Err(ContextError::RemoteCommandRejected {
            reason: "disallowed character in remote search query".to_owned(),
        });
    }
    Ok(())
}

/// Production [`SshTransport`] invoking `/usr/bin/ssh` and `/usr/bin/sftp` with
/// `BatchMode=yes` and `StrictHostKeyChecking=yes` (never passing raw secrets on argv).
#[derive(Debug, Clone)]
pub struct OpenSshCliTransport {
    ssh_bin: PathBuf,
    sftp_bin: PathBuf,
    scrubber: Arc<SecretScrubber>,
    identity_agent: Option<PathBuf>,
}

impl OpenSshCliTransport {
    /// Creates an [`OpenSshCliTransport`] invoking `/usr/bin/ssh` and `/usr/bin/sftp`.
    pub fn new(scrubber: Arc<SecretScrubber>) -> Self {
        Self {
            ssh_bin: PathBuf::from("/usr/bin/ssh"),
            sftp_bin: PathBuf::from("/usr/bin/sftp"),
            scrubber,
            identity_agent: None,
        }
    }

    /// Authenticates only with the keys of the `ssh-agent` at `socket` (a Bot Swarm-owned
    /// agent, see `bs_vault::SshAgentBroker`). The user's `ssh_config`, default key files and
    /// own agent are not used. The private keys never touch the disk or the argument list.
    pub fn with_identity_agent(mut self, socket: impl Into<PathBuf>) -> Self {
        self.identity_agent = Some(socket.into());
        self
    }

    fn base_ssh_args(&self, target: &SshTarget, for_sftp: bool) -> Vec<String> {
        let mut args = Vec::new();
        if let Some(socket) = &self.identity_agent {
            // No config files: no `IdentityFile`, `ProxyCommand` or agent of the user's.
            args.push("-F".to_owned());
            args.push("none".to_owned());
            args.push("-o".to_owned());
            args.push(format!("IdentityAgent={}", socket.display()));
            // A named identity file stops ssh from adding the default `~/.ssh/id_*` keys.
            // This one never exists, so only the agent's keys are offered.
            args.push("-o".to_owned());
            args.push(format!(
                "IdentityFile={}",
                socket.with_extension("no-identity").display()
            ));
        }
        args.extend([
            "-o".to_owned(),
            "BatchMode=yes".to_owned(),
            "-o".to_owned(),
            "StrictHostKeyChecking=yes".to_owned(),
        ]);
        if let Some(kh) = &target.known_hosts_path {
            args.push("-o".to_owned());
            args.push(format!("UserKnownHostsFile={}", kh.display()));
        }
        if for_sftp {
            args.push("-P".to_owned());
        } else {
            args.push("-p".to_owned());
        }
        args.push(target.port.to_string());
        args
    }

    async fn run_ssh_exec(
        &self,
        target: &SshTarget,
        remote_argv: &[String],
    ) -> Result<Vec<u8>, ContextError> {
        let mut cmd = Command::new(&self.ssh_bin);
        cmd.args(self.base_ssh_args(target, false))
            .arg(target.destination())
            .args(remote_argv)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let output = cmd.output().await?;
        if !output.status.success() {
            let stderr = self
                .scrubber
                .scrub_str(&String::from_utf8_lossy(&output.stderr));
            if stderr.contains("Host key verification failed")
                || stderr.contains("REMOTE HOST IDENTIFICATION HAS CHANGED")
            {
                return Err(ContextError::HostKeyMismatch {
                    host: target.host.clone(),
                    reason: stderr,
                });
            }
            return Err(ContextError::RemoteCommandRejected { reason: stderr });
        }
        Ok(self.scrubber.scrub_bytes(&output.stdout))
    }
}

impl SshTransport for OpenSshCliTransport {
    fn list_dir<'a>(
        &'a self,
        target: &'a SshTarget,
        remote_dir: &'a str,
    ) -> ContextBoxFuture<'a, Result<Vec<ContextItemMeta>, ContextError>> {
        Box::pin(async move {
            validate_safe_remote_component(remote_dir, true)?;
            let mut cmd = Command::new(&self.sftp_bin);
            cmd.args(self.base_ssh_args(target, true))
                .arg("-b")
                .arg("-")
                .arg(target.destination())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());

            let mut child = cmd.spawn()?;
            if let Some(mut stdin) = child.stdin.take() {
                let batch = format!("ls -la {remote_dir}\n");
                stdin.write_all(batch.as_bytes()).await?;
            }
            let output = child.wait_with_output().await?;
            if !output.status.success() {
                let stderr = self
                    .scrubber
                    .scrub_str(&String::from_utf8_lossy(&output.stderr));
                if stderr.contains("Host key verification failed") {
                    return Err(ContextError::HostKeyMismatch {
                        host: target.host.clone(),
                        reason: stderr,
                    });
                }
                return Err(ContextError::RemoteCommandRejected { reason: stderr });
            }

            let stdout = self
                .scrubber
                .scrub_str(&String::from_utf8_lossy(&output.stdout));
            let mut items = Vec::new();
            for line in stdout.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty()
                    || trimmed.starts_with("sftp>")
                    || trimmed.starts_with("total ")
                {
                    continue;
                }
                let parts: Vec<&str> = trimmed.split_whitespace().collect();
                if parts.len() < 9 {
                    continue;
                }
                let perms = parts[0];
                let name = parts[8..].join(" ");
                if name == "." || name == ".." {
                    continue;
                }
                let is_dir = perms.starts_with('d');
                let size_bytes = parts[4].parse::<u64>().ok();
                let item_path = format!("{}/{}", remote_dir.trim_end_matches('/'), name);
                items.push(ContextItemMeta {
                    uri: item_path,
                    name,
                    is_dir,
                    size_bytes,
                    modified_ms: None,
                });
            }
            Ok(items)
        })
    }

    fn read_file<'a>(
        &'a self,
        target: &'a SshTarget,
        remote_file: &'a str,
        max_bytes: usize,
    ) -> ContextBoxFuture<'a, Result<Vec<u8>, ContextError>> {
        Box::pin(async move {
            validate_safe_remote_component(remote_file, true)?;
            let argv = vec![
                "head".to_owned(),
                "-c".to_owned(),
                max_bytes.to_string(),
                remote_file.to_owned(),
            ];
            self.run_ssh_exec(target, &argv).await
        })
    }

    fn write_file<'a>(
        &'a self,
        target: &'a SshTarget,
        remote_file: &'a str,
        bytes: &'a [u8],
    ) -> ContextBoxFuture<'a, Result<(), ContextError>> {
        Box::pin(async move {
            validate_safe_remote_component(remote_file, true)?;
            let mut cmd = Command::new(&self.ssh_bin);
            cmd.args(self.base_ssh_args(target, false))
                .arg(target.destination())
                .arg("tee")
                .arg(remote_file)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped());

            let mut child = cmd.spawn()?;
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(bytes).await?;
            }
            let output = child.wait_with_output().await?;
            if !output.status.success() {
                let stderr = self
                    .scrubber
                    .scrub_str(&String::from_utf8_lossy(&output.stderr));
                return Err(ContextError::RemoteCommandRejected { reason: stderr });
            }
            Ok(())
        })
    }

    fn exec_search<'a>(
        &'a self,
        target: &'a SshTarget,
        remote_dir: &'a str,
        query: &'a str,
        limit: usize,
    ) -> ContextBoxFuture<'a, Result<String, ContextError>> {
        Box::pin(async move {
            validate_safe_remote_component(remote_dir, true)?;
            validate_safe_search_query(query)?;
            let argv = vec![
                "grep".to_owned(),
                "-rnFi".to_owned(),
                "-m".to_owned(),
                limit.max(1).to_string(),
                query.to_owned(),
                remote_dir.to_owned(),
            ];
            let bytes = self.run_ssh_exec(target, &argv).await?;
            Ok(String::from_utf8_lossy(&bytes).into_owned())
        })
    }
}

/// Deterministic in-memory [`SshTransport`] for offline sandbox tests (`T4.5`).
#[derive(Debug)]
pub struct MockSshTransport {
    actual_host_key_sha256: String,
    files: RwLock<BTreeMap<String, Vec<u8>>>,
}

impl MockSshTransport {
    /// Creates a [`MockSshTransport`] presenting `actual_host_key_sha256`.
    pub fn new(actual_host_key_sha256: impl Into<String>) -> Self {
        Self {
            actual_host_key_sha256: actual_host_key_sha256.into(),
            files: RwLock::new(BTreeMap::new()),
        }
    }

    /// Inserts a virtual remote file at `abs_path`.
    pub fn insert_file(&self, abs_path: impl Into<String>, content: impl Into<Vec<u8>>) {
        let mut guard = self
            .files
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.insert(abs_path.into(), content.into());
    }

    fn verify_host_key(&self, target: &SshTarget) -> Result<(), ContextError> {
        if let Some(expected) = &target.expected_host_key_sha256 {
            if expected != &self.actual_host_key_sha256 {
                return Err(ContextError::HostKeyMismatch {
                    host: target.host.clone(),
                    reason: format!("expected {expected}, got {}", self.actual_host_key_sha256),
                });
            }
        }
        Ok(())
    }
}

impl SshTransport for MockSshTransport {
    fn list_dir<'a>(
        &'a self,
        target: &'a SshTarget,
        remote_dir: &'a str,
    ) -> ContextBoxFuture<'a, Result<Vec<ContextItemMeta>, ContextError>> {
        Box::pin(async move {
            self.verify_host_key(target)?;
            let prefix = format!("{}/", remote_dir.trim_end_matches('/'));
            let guard = self
                .files
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());

            let mut seen_dirs = std::collections::BTreeSet::new();
            let mut out = Vec::new();
            for (path, data) in guard.iter() {
                if let Some(rest) = path.strip_prefix(&prefix) {
                    if let Some((dir_name, _)) = rest.split_once('/') {
                        if seen_dirs.insert(dir_name.to_owned()) {
                            out.push(ContextItemMeta {
                                uri: format!("{prefix}{dir_name}"),
                                name: dir_name.to_owned(),
                                is_dir: true,
                                size_bytes: None,
                                modified_ms: None,
                            });
                        }
                    } else if !rest.is_empty() {
                        out.push(ContextItemMeta {
                            uri: path.clone(),
                            name: rest.to_owned(),
                            is_dir: false,
                            size_bytes: Some(data.len() as u64),
                            modified_ms: None,
                        });
                    }
                }
            }
            Ok(out)
        })
    }

    fn read_file<'a>(
        &'a self,
        target: &'a SshTarget,
        remote_file: &'a str,
        max_bytes: usize,
    ) -> ContextBoxFuture<'a, Result<Vec<u8>, ContextError>> {
        Box::pin(async move {
            self.verify_host_key(target)?;
            let guard = self
                .files
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let data = guard.get(remote_file).ok_or_else(|| {
                ContextError::Io(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("remote file not found: {remote_file}"),
                ))
            })?;
            let end = data.len().min(max_bytes);
            Ok(data[..end].to_vec())
        })
    }

    fn write_file<'a>(
        &'a self,
        target: &'a SshTarget,
        remote_file: &'a str,
        bytes: &'a [u8],
    ) -> ContextBoxFuture<'a, Result<(), ContextError>> {
        Box::pin(async move {
            self.verify_host_key(target)?;
            let mut guard = self
                .files
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.insert(remote_file.to_owned(), bytes.to_vec());
            Ok(())
        })
    }

    fn exec_search<'a>(
        &'a self,
        target: &'a SshTarget,
        remote_dir: &'a str,
        query: &'a str,
        limit: usize,
    ) -> ContextBoxFuture<'a, Result<String, ContextError>> {
        Box::pin(async move {
            self.verify_host_key(target)?;
            validate_safe_search_query(query)?;
            let prefix = format!("{}/", remote_dir.trim_end_matches('/'));
            let needle = query.to_ascii_lowercase();
            let guard = self
                .files
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut lines = Vec::new();
            for (path, data) in guard.iter() {
                if !path.starts_with(&prefix) {
                    continue;
                }
                let text = String::from_utf8_lossy(data);
                for (idx, line) in text.lines().enumerate() {
                    if line.to_ascii_lowercase().contains(&needle) {
                        lines.push(format!("{path}:{}:{line}", idx + 1));
                        if lines.len() >= limit {
                            return Ok(lines.join("\n"));
                        }
                    }
                }
            }
            Ok(lines.join("\n"))
        })
    }
}

/// Vault-backed `SshDir` [`ContextConnector`] enforcing remote path containment, host-key
/// verification, `2 MB` read limits, and [`SecretScrubber`] redaction.
pub struct SshDirConnector {
    mount_id: String,
    target: SshTarget,
    transport: Arc<dyn SshTransport>,
    scrubber: Arc<SecretScrubber>,
    writable: bool,
}

impl std::fmt::Debug for SshDirConnector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SshDirConnector")
            .field("mount_id", &self.mount_id)
            .field("host", &self.target.host)
            .field("base_path", &self.target.base_path)
            .finish_non_exhaustive()
    }
}

impl SshDirConnector {
    /// Creates a new [`SshDirConnector`].
    pub fn new(
        mount_id: impl Into<String>,
        target: SshTarget,
        transport: Arc<dyn SshTransport>,
        scrubber: Arc<SecretScrubber>,
        writable: bool,
    ) -> Self {
        Self {
            mount_id: mount_id.into(),
            target,
            transport,
            scrubber,
            writable,
        }
    }

    fn format_uri(&self, abs_remote_path: &str) -> String {
        let base = self.target.base_path.trim_end_matches('/');
        let rel = abs_remote_path
            .strip_prefix(base)
            .unwrap_or(abs_remote_path)
            .trim_start_matches('/');
        format!("ssh://{}/{rel}", self.mount_id)
    }

    fn strip_uri_to_rel<'a>(&self, item_uri: &'a str) -> &'a str {
        let prefix = format!("ssh://{}/", self.mount_id);
        item_uri.strip_prefix(&prefix).unwrap_or(item_uri)
    }
}

impl ContextConnector for SshDirConnector {
    fn mount_id(&self) -> &str {
        &self.mount_id
    }

    fn kind(&self) -> &str {
        "ssh_dir"
    }

    fn describe_for_preamble(&self) -> ContextMountSummary {
        ContextMountSummary {
            mount_id: self.mount_id.clone(),
            kind: "ssh_dir".to_owned(),
            label: format!("{}:{}", self.target.host, self.target.base_path),
            writable: self.writable,
            details: format!("host={}, port={}", self.target.host, self.target.port),
        }
    }

    fn list_items<'a>(
        &'a self,
        subpath: Option<&'a str>,
    ) -> ContextBoxFuture<'a, Result<Vec<ContextItemMeta>, ContextError>> {
        Box::pin(async move {
            let remote_dir =
                resolve_contained_remote_path(&self.target.base_path, subpath.unwrap_or(""))?;
            let mut items = self.transport.list_dir(&self.target, &remote_dir).await?;
            for item in &mut items {
                item.uri = self.format_uri(&item.uri);
            }
            items.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(&b.name)));
            Ok(items)
        })
    }

    fn search<'a>(
        &'a self,
        query: &'a str,
        limit: usize,
    ) -> ContextBoxFuture<'a, Result<Vec<ContextSearchHit>, ContextError>> {
        Box::pin(async move {
            if limit == 0 {
                return Ok(Vec::new());
            }
            validate_safe_search_query(query)?;
            let remote_dir = resolve_contained_remote_path(&self.target.base_path, "")?;
            let raw = self
                .transport
                .exec_search(&self.target, &remote_dir, query, limit)
                .await?;
            let scrubbed = self.scrubber.scrub_str(&raw);

            let mut hits = Vec::new();
            for line in scrubbed.lines() {
                let mut parts = line.splitn(3, ':');
                let Some(path) = parts.next() else {
                    continue;
                };
                let _line_no = parts.next();
                let snippet_src = parts.next().unwrap_or(line);
                hits.push(ContextSearchHit {
                    uri: self.format_uri(path),
                    title: Path::new(path)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path.to_owned()),
                    snippet: extract_search_snippet(snippet_src, query),
                    score: 10,
                });
                if hits.len() >= limit {
                    break;
                }
            }
            Ok(hits)
        })
    }

    fn read_item<'a>(
        &'a self,
        item_uri: &'a str,
    ) -> ContextBoxFuture<'a, Result<ContextItemContent, ContextError>> {
        Box::pin(async move {
            let rel = self.strip_uri_to_rel(item_uri);
            let remote_file = resolve_contained_remote_path(&self.target.base_path, rel)?;
            let raw = self
                .transport
                .read_file(&self.target, &remote_file, MAX_CONTEXT_ITEM_BYTES + 1)
                .await?;
            let truncated = raw.len() > MAX_CONTEXT_ITEM_BYTES;
            let bounded = if truncated {
                &raw[..MAX_CONTEXT_ITEM_BYTES]
            } else {
                &raw
            };
            let scrubbed = self.scrubber.scrub_bytes(bounded);
            Ok(ContextItemContent {
                uri: self.format_uri(&remote_file),
                mime_type: crate::context::local_dir::guess_mime_type(Path::new(&remote_file))
                    .to_owned(),
                content: String::from_utf8_lossy(&scrubbed).into_owned(),
                truncated,
            })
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
            let remote_file = resolve_contained_remote_path(&self.target.base_path, rel_path)?;
            self.transport
                .write_file(&self.target, &remote_file, markdown.as_bytes())
                .await?;
            Ok(self.format_uri(&remote_file))
        })
    }

    fn sync_cache_mirror<'a>(
        &'a self,
        _cache_dir: &'a Path,
    ) -> ContextBoxFuture<'a, Result<SyncStats, ContextError>> {
        Box::pin(async move { Ok(SyncStats::default()) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use bs_vault::{InMemorySecretStore, SecretStore};

    #[test]
    fn identity_agent_replaces_the_users_ssh_config_and_keys() {
        let target = SshTarget::new("staging.internal", "/srv", "ssh-key");
        let plain = OpenSshCliTransport::new(Arc::new(SecretScrubber::empty()));
        assert!(!plain
            .base_ssh_args(&target, false)
            .contains(&"-F".to_owned()));

        let brokered = plain.with_identity_agent("/tmp/ctx-x/a.sock");
        let args = brokered.base_ssh_args(&target, true);
        let joined = args.join(" ");
        assert!(joined.starts_with("-F none "), "{joined}");
        assert!(
            joined.contains("-o IdentityAgent=/tmp/ctx-x/a.sock"),
            "{joined}"
        );
        assert!(
            joined.contains("-o IdentityFile=/tmp/ctx-x/a.no-identity"),
            "{joined}"
        );
        assert!(joined.contains("StrictHostKeyChecking=yes"), "{joined}");
        assert!(joined.ends_with("-P 22"), "{joined}");
    }

    #[tokio::test]
    async fn ssh_dir_list_read_search_scrubs_secrets_and_blocks_traversal_and_bad_host_keys(
    ) -> Result<()> {
        let store = InMemorySecretStore::new();
        store.put_secret("db_pass", "super_secret_pg_999".to_owned().into())?;
        let scrubber = Arc::new(SecretScrubber::from_store(&store)?);

        let transport = Arc::new(MockSshTransport::new("SHA256:trusted_host_key"));
        transport.insert_file(
            "/srv/billing/README.md",
            b"# Billing Service\nDB_PASS=super_secret_pg_999\nPort=5432\n".to_vec(),
        );
        transport.insert_file(
            "/srv/billing/logs/app.log",
            b"started billing worker cleanly\n".to_vec(),
        );
        transport.insert_file("/etc/passwd", b"root:x:0:0:root\n".to_vec());

        let mut target = SshTarget::new("staging.internal", "/srv/billing", "{{BS_SECRET:ssh}}");
        target.expected_host_key_sha256 = Some("SHA256:trusted_host_key".to_owned());

        let conn = SshDirConnector::new(
            "staging",
            target.clone(),
            transport.clone(),
            scrubber.clone(),
            true,
        );

        // List items inside /srv/billing.
        let items = conn.list_items(None).await?;
        assert_eq!(items.len(), 2);
        assert!(items.iter().any(|i| i.uri == "ssh://staging/README.md"));
        assert!(items
            .iter()
            .any(|i| i.uri == "ssh://staging/logs" && i.is_dir));

        // Read item scrubs secret cleanly.
        let readme = conn.read_item("ssh://staging/README.md").await?;
        assert!(!readme.content.contains("super_secret_pg_999"));
        assert!(readme.content.contains("<REDACTED:db_pass>"));

        // Search finds match and scrubs any secret on matching lines.
        let hits = conn.search("Billing", 10).await?;
        assert_eq!(hits.len(), 2);

        // Write note inside base_path succeeds.
        let written_uri = conn.write_note("notes/deploy.md", "# Deploy OK\n").await?;
        assert_eq!(written_uri, "ssh://staging/notes/deploy.md");

        // Path traversal & shell injection rejected before hitting transport.
        let err_trav = conn
            .read_item("../../etc/passwd")
            .await
            .expect_err(".. traversal must be denied");
        assert!(matches!(err_trav, ContextError::PathTraversalDenied { .. }));

        let err_shell = conn
            .read_item("README.md;cat /etc/passwd")
            .await
            .expect_err("shell metacharacter must be rejected");
        assert!(matches!(
            err_shell,
            ContextError::RemoteCommandRejected { .. }
        ));

        // Host key mismatch rejected cleanly.
        let mut bad_target = target;
        bad_target.expected_host_key_sha256 = Some("SHA256:evil_mitm_key".to_owned());
        let bad_conn = SshDirConnector::new("staging", bad_target, transport, scrubber, false);
        let err_key = bad_conn
            .list_items(None)
            .await
            .expect_err("host key mismatch must fail");
        assert!(matches!(err_key, ContextError::HostKeyMismatch { .. }));

        Ok(())
    }
}
