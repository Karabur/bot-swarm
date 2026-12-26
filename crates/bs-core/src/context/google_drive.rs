//! Vault-backed `GoogleDrive` context connector with Markdown export and incremental
//! `context-cache/gdrive/` mirroring (`T4.6`, `FR-U6`, `FR-S5`, `SEC-S1`).

use crate::context::{
    extract_search_snippet, sanitize_cache_filename, ContextBoxFuture, ContextConnector,
    ContextError, ContextItemContent, ContextItemMeta, ContextMountSummary, ContextSearchHit,
    SyncStats, MAX_CONTEXT_ITEM_BYTES,
};
use bs_proto::SessionId;
use bs_vault::{OutgoingHttpRequest, SecretScrubber, VaultHttpClient};
use chrono::DateTime;
use serde::Deserialize;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

const GOOGLE_DOC_MIME: &str = "application/vnd.google-apps.document";
const GOOGLE_FOLDER_MIME: &str = "application/vnd.google-apps.folder";
const DEFAULT_DRIVE_BASE_URL: &str = "https://www.googleapis.com";

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DriveFilesListResponse {
    #[serde(default)]
    files: Vec<DriveFileResource>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DriveFileResource {
    id: String,
    name: String,
    #[serde(default)]
    mime_type: String,
    #[serde(default)]
    size: Option<String>,
    #[serde(default)]
    modified_time: Option<String>,
}

/// Vault-backed Google Drive REST v3 [`ContextConnector`].
///
/// All HTTPS requests flow exclusively through [`VaultHttpClient`] using a `{{BS_SECRET:...}}`
/// lease bound to `www.googleapis.com`.
pub struct GoogleDriveConnector {
    mount_id: String,
    folder_id: String,
    auth_placeholder: String,
    session_id: SessionId,
    cache_mirror: bool,
    http_client: Arc<VaultHttpClient>,
    scrubber: Arc<SecretScrubber>,
    base_url: String,
}

impl std::fmt::Debug for GoogleDriveConnector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GoogleDriveConnector")
            .field("mount_id", &self.mount_id)
            .field("folder_id", &self.folder_id)
            .field("cache_mirror", &self.cache_mirror)
            .finish_non_exhaustive()
    }
}

impl GoogleDriveConnector {
    /// Creates a [`GoogleDriveConnector`] targeting `https://www.googleapis.com`.
    pub fn new(
        mount_id: impl Into<String>,
        folder_id: impl Into<String>,
        auth_placeholder: impl Into<String>,
        session_id: SessionId,
        cache_mirror: bool,
        http_client: Arc<VaultHttpClient>,
        scrubber: Arc<SecretScrubber>,
    ) -> Self {
        Self {
            mount_id: mount_id.into(),
            folder_id: folder_id.into(),
            auth_placeholder: auth_placeholder.into(),
            session_id,
            cache_mirror,
            http_client,
            scrubber,
            base_url: DEFAULT_DRIVE_BASE_URL.to_owned(),
        }
    }

    async fn send_authed_get(&self, url: &str) -> Result<Vec<u8>, ContextError> {
        let req = OutgoingHttpRequest::new(http::Method::GET, url)
            .with_header("Authorization", format!("Bearer {}", self.auth_placeholder));
        let resp = self.http_client.send(&self.session_id, req).await?;
        if !resp.status.is_success() {
            let body = self
                .scrubber
                .scrub_str(&String::from_utf8_lossy(&resp.body));
            return Err(ContextError::Http(format!(
                "Google Drive API {} returned {}: {body}",
                url, resp.status
            )));
        }
        Ok(self.scrubber.scrub_bytes(&resp.body))
    }

    async fn list_folder_files(
        &self,
        parent_folder_id: &str,
        query_filter: Option<&str>,
    ) -> Result<Vec<DriveFileResource>, ContextError> {
        let mut q = format!("'{parent_folder_id}' in parents and trashed = false");
        if let Some(search_q) = query_filter {
            let escaped = search_q.replace('\'', "\\'");
            q.push_str(&format!(" and fullText contains '{escaped}'"));
        }
        let encoded_q = url::form_urlencoded::byte_serialize(q.as_bytes()).collect::<String>();
        let url = format!(
            "{}/drive/v3/files?q={encoded_q}&fields=files(id,name,mimeType,size,modifiedTime)",
            self.base_url.trim_end_matches('/')
        );
        let bytes = self.send_authed_get(&url).await?;
        let parsed: DriveFilesListResponse = serde_json::from_slice(&bytes)?;
        Ok(parsed.files)
    }

    async fn fetch_file_metadata(&self, file_id: &str) -> Result<DriveFileResource, ContextError> {
        let url = format!(
            "{}/drive/v3/files/{file_id}?fields=id,name,mimeType,size,modifiedTime",
            self.base_url.trim_end_matches('/')
        );
        let bytes = self.send_authed_get(&url).await?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    async fn fetch_file_content(
        &self,
        file: &DriveFileResource,
    ) -> Result<(String, String), ContextError> {
        let base = self.base_url.trim_end_matches('/');
        let (url, mime) = if file.mime_type == GOOGLE_DOC_MIME {
            (
                format!(
                    "{base}/drive/v3/files/{}/export?mimeType=text/markdown",
                    file.id
                ),
                "text/markdown".to_owned(),
            )
        } else {
            (
                format!("{base}/drive/v3/files/{}?alt=media", file.id),
                if file.mime_type.is_empty() {
                    "text/plain".to_owned()
                } else {
                    file.mime_type.clone()
                },
            )
        };
        let bytes = self.send_authed_get(&url).await?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        Ok((mime, text))
    }
}

impl ContextConnector for GoogleDriveConnector {
    fn mount_id(&self) -> &str {
        &self.mount_id
    }

    fn kind(&self) -> &str {
        "google_drive"
    }

    fn describe_for_preamble(&self) -> ContextMountSummary {
        ContextMountSummary {
            mount_id: self.mount_id.clone(),
            kind: "google_drive".to_owned(),
            label: format!("Google Drive ({})", self.folder_id),
            writable: false,
            details: format!(
                "folder_id={}, cache_mirror={}",
                self.folder_id, self.cache_mirror
            ),
        }
    }

    fn list_items<'a>(
        &'a self,
        subpath: Option<&'a str>,
    ) -> ContextBoxFuture<'a, Result<Vec<ContextItemMeta>, ContextError>> {
        Box::pin(async move {
            let folder_id = match subpath.map(str::trim) {
                None | Some("") | Some("/") => self.folder_id.clone(),
                Some(raw) => {
                    let id = raw.strip_prefix("gdrive://").unwrap_or(raw).trim();
                    if id.is_empty()
                        || id.contains('/')
                        || id.contains("..")
                        || id.contains('\'')
                        || id.contains('\\')
                        || id.chars().any(char::is_control)
                    {
                        return Err(ContextError::InvalidArgument(format!(
                            "invalid Google Drive folder ID `{raw}`"
                        )));
                    }
                    id.to_owned()
                }
            };
            let files = self.list_folder_files(&folder_id, None).await?;
            let mut items: Vec<ContextItemMeta> = files
                .into_iter()
                .map(|f| {
                    let is_dir = f.mime_type == GOOGLE_FOLDER_MIME;
                    let size_bytes = f.size.as_deref().and_then(|s| s.parse::<u64>().ok());
                    let modified_ms = f
                        .modified_time
                        .as_deref()
                        .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
                        .map(|dt| dt.timestamp_millis());
                    ContextItemMeta {
                        uri: format!("gdrive://{}", f.id),
                        name: f.name,
                        is_dir,
                        size_bytes,
                        modified_ms,
                    }
                })
                .collect();
            items.sort_by(|a, b| {
                b.is_dir.cmp(&a.is_dir).then_with(|| {
                    a.name
                        .to_ascii_lowercase()
                        .cmp(&b.name.to_ascii_lowercase())
                })
            });
            Ok(items)
        })
    }

    fn search<'a>(
        &'a self,
        query: &'a str,
        limit: usize,
    ) -> ContextBoxFuture<'a, Result<Vec<ContextSearchHit>, ContextError>> {
        Box::pin(async move {
            let trimmed = query.trim();
            if trimmed.is_empty() || limit == 0 {
                return Ok(Vec::new());
            }
            let files = self
                .list_folder_files(&self.folder_id, Some(trimmed))
                .await?;
            let mut hits = Vec::new();
            for file in files.into_iter().take(limit) {
                let snippet = match self.fetch_file_content(&file).await {
                    Ok((_, text)) => extract_search_snippet(&text, trimmed),
                    Err(_) => file.name.clone(),
                };
                hits.push(ContextSearchHit {
                    uri: format!("gdrive://{}", file.id),
                    title: file.name,
                    snippet,
                    score: 10,
                });
            }
            Ok(hits)
        })
    }

    fn read_item<'a>(
        &'a self,
        item_uri: &'a str,
    ) -> ContextBoxFuture<'a, Result<ContextItemContent, ContextError>> {
        Box::pin(async move {
            let file_id = item_uri
                .strip_prefix("gdrive://")
                .unwrap_or(item_uri)
                .trim();
            if file_id.is_empty() || file_id.contains('/') || file_id.contains("..") {
                return Err(ContextError::InvalidArgument(format!(
                    "invalid Google Drive file URI `{item_uri}`"
                )));
            }
            let file = self.fetch_file_metadata(file_id).await?;
            let (mime_type, mut content) = self.fetch_file_content(&file).await?;
            let truncated = content.len() > MAX_CONTEXT_ITEM_BYTES;
            if truncated {
                content.truncate(MAX_CONTEXT_ITEM_BYTES);
            }
            Ok(ContextItemContent {
                uri: format!("gdrive://{file_id}"),
                mime_type,
                content,
                truncated,
            })
        })
    }

    fn write_note<'a>(
        &'a self,
        _rel_path: &'a str,
        _markdown: &'a str,
    ) -> ContextBoxFuture<'a, Result<String, ContextError>> {
        Box::pin(async move { Err(ContextError::NotWritable(self.mount_id.clone())) })
    }

    fn sync_cache_mirror<'a>(
        &'a self,
        cache_dir: &'a Path,
    ) -> ContextBoxFuture<'a, Result<SyncStats, ContextError>> {
        Box::pin(async move {
            if !self.cache_mirror {
                return Ok(SyncStats::default());
            }

            let mirror_dir = cache_dir.join("gdrive");
            tokio::fs::create_dir_all(&mirror_dir).await?;
            let state_path = mirror_dir.join(".sync_state.json");

            let mut state_map: HashMap<String, String> = if state_path.exists() {
                let raw = tokio::fs::read_to_string(&state_path).await?;
                serde_json::from_str(&raw).unwrap_or_default()
            } else {
                HashMap::new()
            };

            let files = self.list_folder_files(&self.folder_id, None).await?;
            let mut stats = SyncStats::default();

            for file in files {
                if file.mime_type == GOOGLE_FOLDER_MIME {
                    continue;
                }
                let mod_stamp = file.modified_time.clone().unwrap_or_default();
                let safe_name = sanitize_cache_filename(&file.name);
                let out_path = mirror_dir.join(format!(
                    "{safe_name}-{}.md",
                    sanitize_cache_filename(&file.id)
                ));

                if !mod_stamp.is_empty()
                    && state_map.get(&file.id) == Some(&mod_stamp)
                    && out_path.exists()
                {
                    stats.skipped_files += 1;
                    continue;
                }

                let (_, content) = self.fetch_file_content(&file).await?;
                let rendered = format!(
                    "<!-- source: gdrive://{} modified: {} -->\n# {}\n\n{}\n",
                    file.id,
                    mod_stamp,
                    file.name,
                    content.trim_end()
                );
                tokio::fs::write(&out_path, rendered.as_bytes()).await?;
                state_map.insert(file.id, mod_stamp);
                stats.synced_files += 1;
            }

            let state_json = serde_json::to_string_pretty(&state_map)?;
            tokio::fs::write(&state_path, state_json.as_bytes()).await?;
            Ok(stats)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use bs_vault::{
        HttpBoxFuture, HttpExchangeTransport, InMemorySecretStore, RawHttpResponse,
        ResolvedHttpRequest, SecretLeaseManager, SecretSinkPolicy, SecretStore, VaultError,
    };
    use http::StatusCode;
    use std::sync::Mutex;
    use std::time::Duration;
    use tempfile::TempDir;

    struct MockGoogleDriveTransport {
        expected_token: String,
        requests: Mutex<Vec<String>>,
        doc_modified_time: Mutex<String>,
    }

    impl MockGoogleDriveTransport {
        fn new(expected_token: impl Into<String>) -> Self {
            Self {
                expected_token: expected_token.into(),
                requests: Mutex::new(Vec::new()),
                doc_modified_time: Mutex::new("2026-11-29T10:00:00Z".to_owned()),
            }
        }
    }

    impl HttpExchangeTransport for MockGoogleDriveTransport {
        fn execute<'a>(
            &'a self,
            req: ResolvedHttpRequest,
        ) -> HttpBoxFuture<'a, Result<RawHttpResponse, VaultError>> {
            Box::pin(async move {
                let auth = req
                    .headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
                    .map(|(_, v)| v.as_str().to_owned())
                    .unwrap_or_default();
                assert_eq!(auth, format!("Bearer {}", self.expected_token));

                let url_str = req.url.as_str().to_owned();
                self.requests
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push(url_str.clone());

                let mod_time = self
                    .doc_modified_time
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .clone();

                let body = if url_str.contains("/drive/v3/files/doc_1/export") {
                    format!(
                        "# Billing Spec\nAlways verify OAuth token {} is never leaked.\n",
                        self.expected_token
                    )
                    .into_bytes()
                } else if url_str.contains("/drive/v3/files/doc_1?") {
                    serde_json::to_vec(&serde_json::json!({
                        "id": "doc_1",
                        "name": "Billing Spec",
                        "mimeType": GOOGLE_DOC_MIME,
                        "modifiedTime": mod_time,
                    }))
                    .expect("json")
                } else if url_str.contains("/drive/v3/files?") {
                    serde_json::to_vec(&serde_json::json!({
                        "files": [{
                            "id": "doc_1",
                            "name": "Billing Spec",
                            "mimeType": GOOGLE_DOC_MIME,
                            "modifiedTime": mod_time,
                        }]
                    }))
                    .expect("json")
                } else {
                    b"{}".to_vec()
                };

                Ok(RawHttpResponse {
                    status: StatusCode::OK,
                    headers: vec![("content-type".to_owned(), "application/json".to_owned())],
                    body,
                })
            })
        }
    }

    #[tokio::test]
    async fn google_drive_exports_markdown_mirrors_incrementally_and_scrubs_oauth_token(
    ) -> Result<()> {
        let store = Arc::new(InMemorySecretStore::new());
        let raw_oauth = "ya29.super_secret_oauth_token_987654";
        store.put_secret("gdrive_oauth", raw_oauth.to_owned().into())?;
        let leases = Arc::new(SecretLeaseManager::new(store.clone()));
        let scrubber = Arc::new(SecretScrubber::from_store(store.as_ref())?);

        let session_id = SessionId::new_ulid();
        let lease = leases.mint_lease(
            &session_id,
            "gdrive_oauth",
            SecretSinkPolicy {
                allowed_domains: vec!["www.googleapis.com".to_owned()],
                ..Default::default()
            },
            Duration::from_secs(60),
        )?;

        let transport = Arc::new(MockGoogleDriveTransport::new(raw_oauth));
        let client = Arc::new(VaultHttpClient::new(
            leases,
            scrubber.clone(),
            transport.clone(),
        ));

        let conn = GoogleDriveConnector::new(
            "gdrive_specs",
            "folder_abc",
            lease.as_str(),
            session_id,
            true,
            client,
            scrubber,
        );

        let items = conn.list_items(None).await?;
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].uri, "gdrive://doc_1");

        let hits = conn.search("Billing", 5).await?;
        assert_eq!(hits.len(), 1);
        assert!(!hits[0].snippet.contains(raw_oauth));

        let content = conn.read_item("gdrive://doc_1").await?;
        assert_eq!(content.mime_type, "text/markdown");
        assert!(content.content.contains("# Billing Spec"));
        assert!(!content.content.contains(raw_oauth));
        assert!(content.content.contains("<REDACTED:gdrive_oauth>"));

        // Incremental cache mirror sync: 1st sync writes file, 2nd sync skips unchanged file.
        let cache_dir = TempDir::new()?;
        let stats1 = conn.sync_cache_mirror(cache_dir.path()).await?;
        assert_eq!(stats1.synced_files, 1);
        assert_eq!(stats1.skipped_files, 0);

        let stats2 = conn.sync_cache_mirror(cache_dir.path()).await?;
        assert_eq!(stats2.synced_files, 0);
        assert_eq!(stats2.skipped_files, 1);

        // Bump modifiedTime -> 3rd sync updates the cached file.
        *transport
            .doc_modified_time
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = "2026-11-29T11:00:00Z".to_owned();
        let stats3 = conn.sync_cache_mirror(cache_dir.path()).await?;
        assert_eq!(stats3.synced_files, 1);

        let mirrored =
            tokio::fs::read_to_string(cache_dir.path().join("gdrive/Billing-Spec-doc_1.md"))
                .await?;
        assert!(!mirrored.contains(raw_oauth));
        Ok(())
    }
}
