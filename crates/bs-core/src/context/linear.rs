//! Vault-backed `Linear` GraphQL context connector, Markdown cache mirror, and delta poller
//! (`T4.6`, `FR-U6`, `FR-S5`, `SEC-S1`).

use crate::context::{
    extract_search_snippet, sanitize_cache_filename, ContextBoxFuture, ContextConnector,
    ContextError, ContextItemContent, ContextItemMeta, ContextMountSummary, ContextSearchHit,
    SyncStats,
};
use crate::triggers::IntegrationEvent;
use bs_proto::SessionId;
use bs_vault::{OutgoingHttpRequest, SecretScrubber, VaultHttpClient};
use chrono::DateTime;
use serde::Deserialize;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

const DEFAULT_LINEAR_GRAPHQL_URL: &str = "https://api.linear.app/graphql";

fn default_none<T>() -> Option<T> {
    None
}

#[derive(Debug, Deserialize)]
struct GraphQlResponse<T> {
    #[serde(default = "default_none")]
    data: Option<T>,
    #[serde(default)]
    errors: Vec<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct IssuesListData {
    issues: IssueNodes,
}

#[derive(Debug, Deserialize)]
struct IssueNodes {
    nodes: Vec<LinearIssue>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LinearIssue {
    identifier: String,
    title: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    updated_at: Option<String>,
    #[serde(default)]
    state: Option<LinearState>,
    #[serde(default)]
    comments: Option<CommentNodes>,
}

#[derive(Debug, Clone, Deserialize)]
struct LinearState {
    name: String,
}

#[derive(Debug, Clone, Deserialize)]
struct CommentNodes {
    #[serde(default)]
    nodes: Vec<LinearComment>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LinearComment {
    body: String,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    user: Option<LinearUser>,
}

#[derive(Debug, Clone, Deserialize)]
struct LinearUser {
    name: String,
}

/// Vault-backed Linear GraphQL [`ContextConnector`].
///
/// All HTTPS requests flow exclusively through [`VaultHttpClient`] using a `{{BS_SECRET:...}}`
/// lease bound to `api.linear.app`.
pub struct LinearConnector {
    mount_id: String,
    team: String,
    project: Option<String>,
    auth_placeholder: String,
    session_id: SessionId,
    cache_mirror: bool,
    http_client: Arc<VaultHttpClient>,
    scrubber: Arc<SecretScrubber>,
    endpoint_url: String,
}

impl std::fmt::Debug for LinearConnector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinearConnector")
            .field("mount_id", &self.mount_id)
            .field("team", &self.team)
            .field("project", &self.project)
            .field("cache_mirror", &self.cache_mirror)
            .finish_non_exhaustive()
    }
}

impl LinearConnector {
    /// Creates a [`LinearConnector`] targeting `https://api.linear.app/graphql`.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        mount_id: impl Into<String>,
        team: impl Into<String>,
        project: Option<String>,
        auth_placeholder: impl Into<String>,
        session_id: SessionId,
        cache_mirror: bool,
        http_client: Arc<VaultHttpClient>,
        scrubber: Arc<SecretScrubber>,
    ) -> Self {
        Self {
            mount_id: mount_id.into(),
            team: team.into(),
            project,
            auth_placeholder: auth_placeholder.into(),
            session_id,
            cache_mirror,
            http_client,
            scrubber,
            endpoint_url: DEFAULT_LINEAR_GRAPHQL_URL.to_owned(),
        }
    }

    async fn post_graphql<T: for<'de> Deserialize<'de>>(
        &self,
        query: &str,
        variables: serde_json::Value,
    ) -> Result<T, ContextError> {
        let body = serde_json::to_vec(&serde_json::json!({
            "query": query,
            "variables": variables,
        }))?;
        let req = OutgoingHttpRequest::new(http::Method::POST, &self.endpoint_url)
            .with_header("Authorization", &self.auth_placeholder)
            .with_header("Content-Type", "application/json")
            .with_body(body);

        let resp = self.http_client.send(&self.session_id, req).await?;
        let scrubbed_bytes = self.scrubber.scrub_bytes(&resp.body);
        if !resp.status.is_success() {
            return Err(ContextError::Http(format!(
                "Linear GraphQL returned {}: {}",
                resp.status,
                String::from_utf8_lossy(&scrubbed_bytes)
            )));
        }

        let gql: GraphQlResponse<T> = serde_json::from_slice(&scrubbed_bytes)?;
        if !gql.errors.is_empty() {
            return Err(ContextError::Http(format!(
                "Linear GraphQL errors: {:?}",
                gql.errors
            )));
        }
        gql.data
            .ok_or_else(|| ContextError::Http("Linear GraphQL response missing data".to_owned()))
    }

    async fn query_issues(
        &self,
        search_query: Option<&str>,
        updated_after_iso: Option<&str>,
        limit: usize,
    ) -> Result<Vec<LinearIssue>, ContextError> {
        let gql_query = r#"
query Issues($filter: IssueFilter, $first: Int) {
  issues(filter: $filter, first: $first) {
    nodes {
      identifier
      title
      description
      updatedAt
      state { name }
      comments {
        nodes {
          body
          createdAt
          user { name }
        }
      }
    }
  }
}"#;
        let mut filter = serde_json::json!({
            "team": { "key": { "eq": self.team } }
        });
        if let Some(proj) = &self.project {
            filter["project"] = serde_json::json!({ "name": { "eq": proj } });
        }
        if let Some(q) = search_query {
            filter["searchableContent"] = serde_json::json!({ "containsIgnoreCase": q });
        }
        if let Some(since) = updated_after_iso {
            filter["updatedAt"] = serde_json::json!({ "gt": since });
        }

        let data: IssuesListData = self
            .post_graphql(
                gql_query,
                serde_json::json!({
                    "filter": filter,
                    "first": limit.max(1),
                }),
            )
            .await?;
        Ok(data.issues.nodes)
    }

    /// Polls updated Linear issues since `since_iso` and returns normalized `linear.issue_updated`
    /// [`IntegrationEvent`]s along with the latest `updatedAt` cursor.
    pub async fn poll_updated_issues_since(
        &self,
        since_iso: Option<&str>,
    ) -> Result<(Vec<IntegrationEvent>, Option<String>), ContextError> {
        let issues = self.query_issues(None, since_iso, 50).await?;
        let mut max_updated: Option<String> = since_iso.map(ToOwned::to_owned);
        let mut events = Vec::with_capacity(issues.len());

        for issue in issues {
            if let Some(ref ts) = issue.updated_at {
                if max_updated.as_ref().is_none_or(|prev| ts > prev) {
                    max_updated = Some(ts.clone());
                }
            }
            events.push(IntegrationEvent {
                connector: "linear".to_owned(),
                event: "linear.issue_updated".to_owned(),
                payload: serde_json::json!({
                    "identifier": issue.identifier,
                    "title": issue.title,
                    "state": issue.state.as_ref().map(|s| s.name.as_str()),
                    "updatedAt": issue.updated_at,
                }),
                verified_signature: true,
                delivery_id: Some(format!(
                    "linear:{}:{}",
                    issue.identifier,
                    issue.updated_at.as_deref().unwrap_or("unknown")
                )),
            });
        }
        Ok((events, max_updated))
    }
}

fn render_issue_markdown(issue: &LinearIssue) -> String {
    let state_name = issue
        .state
        .as_ref()
        .map(|s| s.name.as_str())
        .unwrap_or("Unknown");
    let mut out = format!(
        "# {}: {}\n\n- **State:** {}\n- **Updated:** {}\n\n",
        issue.identifier,
        issue.title,
        state_name,
        issue.updated_at.as_deref().unwrap_or("unknown"),
    );

    if let Some(desc) = &issue.description {
        out.push_str("## Description\n\n");
        out.push_str(desc.trim());
        out.push_str("\n\n");
    }

    if let Some(comments) = &issue.comments {
        if !comments.nodes.is_empty() {
            out.push_str("## Comments\n\n");
            for c in &comments.nodes {
                let author = c
                    .user
                    .as_ref()
                    .map(|u| u.name.as_str())
                    .unwrap_or("Unknown");
                let at = c.created_at.as_deref().unwrap_or("");
                out.push_str(&format!("- **{author}** ({at}): {}\n", c.body.trim()));
            }
        }
    }

    out
}

impl ContextConnector for LinearConnector {
    fn mount_id(&self) -> &str {
        &self.mount_id
    }

    fn kind(&self) -> &str {
        "linear"
    }

    fn describe_for_preamble(&self) -> ContextMountSummary {
        ContextMountSummary {
            mount_id: self.mount_id.clone(),
            kind: "linear".to_owned(),
            label: format!("Linear ({})", self.team),
            writable: false,
            details: format!(
                "team={}, project={:?}, cache_mirror={}",
                self.team, self.project, self.cache_mirror
            ),
        }
    }

    fn list_items<'a>(
        &'a self,
        _subpath: Option<&'a str>,
    ) -> ContextBoxFuture<'a, Result<Vec<ContextItemMeta>, ContextError>> {
        Box::pin(async move {
            let issues = self.query_issues(None, None, 50).await?;
            Ok(issues
                .into_iter()
                .map(|issue| {
                    let modified_ms = issue
                        .updated_at
                        .as_deref()
                        .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
                        .map(|dt| dt.timestamp_millis());
                    ContextItemMeta {
                        uri: format!("linear://issue/{}", issue.identifier),
                        name: format!("{}: {}", issue.identifier, issue.title),
                        is_dir: false,
                        size_bytes: issue.description.as_ref().map(|d| d.len() as u64),
                        modified_ms,
                    }
                })
                .collect())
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
            let issues = self.query_issues(Some(trimmed), None, limit).await?;
            Ok(issues
                .into_iter()
                .take(limit)
                .map(|issue| {
                    let rendered = render_issue_markdown(&issue);
                    ContextSearchHit {
                        uri: format!("linear://issue/{}", issue.identifier),
                        title: format!("{}: {}", issue.identifier, issue.title),
                        snippet: extract_search_snippet(&rendered, trimmed),
                        score: 10,
                    }
                })
                .collect())
        })
    }

    fn read_item<'a>(
        &'a self,
        item_uri: &'a str,
    ) -> ContextBoxFuture<'a, Result<ContextItemContent, ContextError>> {
        Box::pin(async move {
            let identifier = item_uri
                .strip_prefix("linear://issue/")
                .unwrap_or(item_uri)
                .trim();
            if identifier.is_empty() || identifier.contains('/') || identifier.contains("..") {
                return Err(ContextError::InvalidArgument(format!(
                    "invalid Linear issue URI `{item_uri}`"
                )));
            }

            let gql_query = r#"
query IssueByIdentifier($id: String!) {
  issues(filter: { number: { eq: 0 } }) { nodes { identifier } }
}"#;
            let _ = gql_query;
            // Query via `issues(filter: { team: ..., title/identifier })` or search & match identifier.
            let issues = self.query_issues(None, None, 100).await?;
            let issue = issues
                .into_iter()
                .find(|i| i.identifier.eq_ignore_ascii_case(identifier))
                .ok_or_else(|| {
                    ContextError::MountNotFound(format!("Linear issue `{identifier}` not found"))
                })?;

            let rendered = self.scrubber.scrub_str(&render_issue_markdown(&issue));
            Ok(ContextItemContent {
                uri: format!("linear://issue/{}", issue.identifier),
                mime_type: "text/markdown".to_owned(),
                content: rendered,
                truncated: false,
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

            let mirror_dir = cache_dir.join("linear");
            tokio::fs::create_dir_all(&mirror_dir).await?;
            let state_path = mirror_dir.join(".sync_state.json");

            let mut state_map: HashMap<String, String> = if state_path.exists() {
                let raw = tokio::fs::read_to_string(&state_path).await?;
                serde_json::from_str(&raw).unwrap_or_default()
            } else {
                HashMap::new()
            };

            let issues = self.query_issues(None, None, 100).await?;
            let mut stats = SyncStats::default();

            for issue in issues {
                let stamp = issue.updated_at.clone().unwrap_or_default();
                let filename = format!("{}.md", sanitize_cache_filename(&issue.identifier));
                let out_path = mirror_dir.join(filename);

                if !stamp.is_empty()
                    && state_map.get(&issue.identifier) == Some(&stamp)
                    && out_path.exists()
                {
                    stats.skipped_files += 1;
                    continue;
                }

                let rendered = self.scrubber.scrub_str(&render_issue_markdown(&issue));
                tokio::fs::write(&out_path, rendered.as_bytes()).await?;
                state_map.insert(issue.identifier, stamp);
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
    use std::time::Duration;
    use tempfile::TempDir;

    struct MockLinearTransport {
        expected_key: String,
    }

    impl HttpExchangeTransport for MockLinearTransport {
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
                assert_eq!(auth, self.expected_key);

                let body = serde_json::to_vec(&serde_json::json!({
                    "data": {
                        "issues": {
                            "nodes": [{
                                "identifier": "ACME-123",
                                "title": "Fix tax rounding",
                                "description": format!("Use half-even rounding. Secret check: {}", self.expected_key),
                                "updatedAt": "2026-11-29T12:00:00Z",
                                "state": { "name": "In Progress" },
                                "comments": {
                                    "nodes": [{
                                        "body": "Confirmed failing test case.",
                                        "createdAt": "2026-11-29T12:05:00Z",
                                        "user": { "name": "Alice" }
                                    }]
                                }
                            }]
                        }
                    }
                }))
                .expect("json");

                Ok(RawHttpResponse {
                    status: StatusCode::OK,
                    headers: vec![("content-type".to_owned(), "application/json".to_owned())],
                    body,
                })
            })
        }
    }

    #[tokio::test]
    async fn linear_connector_searches_renders_markdown_mirrors_cache_and_scrubs_api_key(
    ) -> Result<()> {
        let store = Arc::new(InMemorySecretStore::new());
        let raw_api_key = "lin_api_secret_token_xyz123";
        store.put_secret("linear_token", raw_api_key.to_owned().into())?;
        let leases = Arc::new(SecretLeaseManager::new(store.clone()));
        let scrubber = Arc::new(SecretScrubber::from_store(store.as_ref())?);

        let session_id = SessionId::new_ulid();
        let lease = leases.mint_lease(
            &session_id,
            "linear_token",
            SecretSinkPolicy {
                allowed_domains: vec!["api.linear.app".to_owned()],
                ..Default::default()
            },
            Duration::from_secs(60),
        )?;

        let client = Arc::new(VaultHttpClient::new(
            leases,
            Arc::clone(&scrubber),
            Arc::new(MockLinearTransport {
                expected_key: raw_api_key.to_owned(),
            }),
        ));

        let conn = LinearConnector::new(
            "linear_acme",
            "ACME",
            None,
            lease.as_str(),
            session_id,
            true,
            client,
            scrubber,
        );

        let items = conn.list_items(None).await?;
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].uri, "linear://issue/ACME-123");

        let hits = conn.search("rounding", 5).await?;
        assert_eq!(hits.len(), 1);
        assert!(!hits[0].snippet.contains(raw_api_key));

        let content = conn.read_item("linear://issue/ACME-123").await?;
        assert!(content.content.contains("# ACME-123: Fix tax rounding"));
        assert!(content.content.contains("Confirmed failing test case."));
        assert!(!content.content.contains(raw_api_key));
        assert!(content.content.contains("<REDACTED:linear_token>"));

        let cache_dir = TempDir::new()?;
        let stats1 = conn.sync_cache_mirror(cache_dir.path()).await?;
        assert_eq!(stats1.synced_files, 1);
        let stats2 = conn.sync_cache_mirror(cache_dir.path()).await?;
        assert_eq!(stats2.skipped_files, 1);

        let cached =
            tokio::fs::read_to_string(cache_dir.path().join("linear/ACME-123.md")).await?;
        assert!(cached.contains("# ACME-123: Fix tax rounding"));
        assert!(!cached.contains(raw_api_key));

        let (events, cursor) = conn.poll_updated_issues_since(None).await?;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event, "linear.issue_updated");
        assert_eq!(cursor.as_deref(), Some("2026-11-29T12:00:00Z"));
        Ok(())
    }
}
