# Phase 1: Workspace Scaffold, Core Domain Types, SQLite Storage, Config Pinning, & `PolicyGate`

> **Pre-Read Required:** [`00-workspace-and-conventions.md`](./00-workspace-and-conventions.md)
> **Milestone:** `v1.0-mac` (Foundation)
> **Satisfies:** `FR-U2`, `FR-U9`, `FR-S3` (memory), `FR-S10` (HLC primitives), `NFR-U1`, `SEC-U4`, `SEC-S2` (config hash-pinning), `RES-1` (seam).

---

## Task `T1.1`: Initialize Cargo & Frontend Workspaces

- **Depends On:** None
- **Files to Create:**
  - `Cargo.toml` (workspace root with `[workspace.package]` and `[workspace.dependencies]`)
  - `.gitignore` (ignoring `/target`, `/node_modules`, `/dist`, `.DS_Store`, `*.db-wal`, `*.db-shm`)
  - `rust-toolchain.toml` (pinning stable Rust + `clippy` + `rustfmt`)
  - Stub `Cargo.toml` + `src/lib.rs` (or `src/main.rs`) for: `crates/bs-proto`, `crates/bs-storage`, `crates/bs-vault`, `crates/bs-sandbox`, `crates/bs-mcp`, `crates/bs-harnesses`, `crates/bs-plugins`, `crates/bs-core`, `crates/bs-federation`, `apps/bs-headless` (leave `apps/bs-desktop` and `apps/bs-mobile` out of default `members` or behind stubs until Phase 6/9 so `cargo test --workspace` compiles cleanly without WebView assets yet).
  - `package.json` + `tsconfig.base.json` at root declaring workspaces `["packages/*", "packages/bundled/*", "apps/*"]`.
- **Implementation Details:**
  - Pin shared `[workspace.dependencies]`: `serde` (with `derive`), `serde_json`, `toml`, `serde_yaml`, `tokio` (`rt-multi-thread`, `macros`, `sync`, `process`, `fs`, `time`, `net`), `thiserror`, `anyhow`, `tracing`, `tracing-subscriber`, `ulid`, `chrono`, `sha2`, `hex`, `rusqlite` (`bundled`), `tempfile`.
  - Add `[workspace.lints.clippy]` with `unwrap_used = "warn"`.
- **Verification:**
  - `cargo check --workspace`
  - `cargo test --workspace`
  - `cargo clippy --workspace -- -D warnings`

---

## Task `T1.2`: Canonical Domain, Config, & World Graph Types (`crates/bs-proto`)

- **Depends On:** `T1.1`
- **Files to Create / Modify:**
  - `crates/bs-proto/src/ids.rs`
  - `crates/bs-proto/src/hlc.rs`
  - `crates/bs-proto/src/config.rs`
  - `crates/bs-proto/src/world.rs`
  - `crates/bs-proto/src/policy.rs`
  - `crates/bs-proto/src/lib.rs`
- **Implementation Details:**
  1. **`ids.rs`:** Implement all newtypes from `00-workspace-and-conventions.md` Section 2 (`NodeId`, `ProjectId`, `BotId`, `SessionId`, `SubagentId`, `WorkflowRunId`, `ChangeReqId`, `SecretLeaseId`), with `Display`, `FromStr`, `Serialize`, `Deserialize`, and constructors (`SessionId::new_ulid()`, etc.).
  2. **`hlc.rs`:** Implement Hybrid Logical Clock (`HlcClock` + `HlcTimestamp { wall_ms: u64, logical: u16, node_id: NodeId }`) with `Ord` (lexicographical `(wall_ms, logical, node_id)`), `tick(&mut self, now_ms: u64) -> HlcTimestamp`, and `observe(&mut self, now_ms: u64, remote: &HlcTimestamp) -> Result<HlcTimestamp, ClockDriftError>` (rejecting drift > 60_000 ms).
  3. **`config.rs`:** Exact `serde` structs for TOML files:
     - `ProjectManifest`: `project_id: ProjectId`, `name: String`, `icon`, `bots`, `context: Vec<ContextMountSpec>`. On disk it is two files: `ProjectConfig` (`project.toml`: `project_id`, `context`; hash-pinned) and `ProjectSettings` (`project.settings.toml`: `name`, `icon`, `bots`; not pinned).
     - `ContextMountSpec` (`#[serde(tag = "kind", rename_all = "snake_case")]`):
       - `LocalDir { path: PathBuf, label: Option<String> }`
       - `SshDir { host: String, port: Option<u16>, user: Option<String>, path: String, credential: String }`
       - `GoogleDrive { folder_id: String, credential: String, cache_mirror: bool }`
       - `Linear { team: String, project: Option<String>, credential: String, cache_mirror: bool }`
       - `Plugin { connector_id: String, config: toml::Value, credential: Option<String> }`
     - `BotManifest` (`bot.toml`): `id: Option<BotId>`, `name: String`, `role: Option<String>`, `harness: String` (e.g. `"claude"`, `"codex"`, `"gemini"`, `"api:anthropic/claude-sonnet-4-5"`), `max_concurrent_sessions: usize` (default `4`), `triggers: Vec<TriggerSpec>`, `allowed_secrets: Vec<String>`.
     - `TriggerSpec` (`#[serde(tag = "kind", rename_all = "snake_case")]`):
       - `Timer { id: Option<String>, cron: Option<String>, interval_sec: Option<u64>, catch_up: CatchUpPolicy, action: TriggerAction }`
       - `Environment { id: Option<String>, event: EnvEventKind, cooldown_sec: Option<u64>, action: TriggerAction }`
       - `Integration { id: Option<String>, connector: String, event: String, filter: Option<serde_json::Value>, cooldown_sec: Option<u64>, action: TriggerAction }`
     - `TriggerAction`: `SessionPrompt { session_prompt: String }` or `Workflow { workflow: String, params: Option<serde_json::Value> }`.
  4. **`world.rs`:**
     - `SessionKind`: `Chat | Task | Automation`.
     - `SessionState`: `Queued | Thinking | Acting | WaitingInput | Completed | Failed | Cancelled`.
     - `BotState`: `Idle | Working | NeedsInput | Error | Paused | PendingConfigTrust`.
     - `ActivityKind`: `Idle | Thinking | Reading | Editing | RunningCli | Testing | Committing | Chatting | WaitingHuman`.
     - `WorldNode`, `WorldProject`, `WorldBot`, `WorldSession` (includes `kind: SessionKind`, `bot_id: Option<BotId>`, `origin_session_id: Option<SessionId>`, `worktree_branch: Option<String>`, `harness: Option<String>` (provider id of the agent that runs it: `claude`, `codex`, `agy`, `api:<provider>`), `progress: Option<f32>`, `complexity: Option<u8>`, `dag_steps: Vec<DagStepView>`), `WorldSubagent` (includes `parent_subagent_id: Option<SubagentId>`), `FlowEdge` (`id`, `timestamp_ms`, `from_id`, `to_id`, `kind`, `summary`).
     - `WorldSnapshot` + `WorldDelta` (`EntityUpserted`, `EntityRemoved`, `FlowEmitted`, `ApprovalRequested`, `ApprovalResolved`).
- **Verification:**
  - Write round-trip TOML/JSON unit tests in `crates/bs-proto` parsing the exact `bot.toml` and `project.toml` examples from `docs/architecture.md` Section 2.3 and testing `HlcClock` monotonicity across clock skews.
  - `cargo test -p bs-proto`

---

## Task `T1.3`: SQLite Storage Engine & Schema Migrations (`crates/bs-storage`)

- **Depends On:** `T1.2`
- **Files to Create:**
  - `crates/bs-storage/src/db.rs` (async-safe connection wrapper using a dedicated background thread or `spawn_blocking` + WAL mode + `PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;`)
  - `crates/bs-storage/src/migrations/001_initial.sql`
  - `crates/bs-storage/src/repos/{projects.rs, bots.rs, sessions.rs, group_chat.rs, workflows.rs, packages.rs, audit.rs}`
- **Exact SQL DDL (`001_initial.sql`):**
  Create tables:
  - `schema_migrations (version INTEGER PRIMARY KEY, applied_at_ms INTEGER NOT NULL)`
  - `projects (project_id TEXT PRIMARY KEY, name TEXT NOT NULL, anchor_path TEXT NOT NULL, repo_path TEXT, manifest_json TEXT NOT NULL, trust_status TEXT NOT NULL, updated_at_ms INTEGER NOT NULL)`
  - `bots (scope_project_id TEXT NOT NULL DEFAULT '', bot_id TEXT NOT NULL, workspace_path TEXT NOT NULL, manifest_json TEXT NOT NULL, trust_status TEXT NOT NULL, paused INTEGER NOT NULL DEFAULT 0, updated_at_ms INTEGER NOT NULL, PRIMARY KEY (scope_project_id, bot_id))`
  - `trusted_config_hashes (config_path TEXT PRIMARY KEY, sha256_hex TEXT NOT NULL, approved_at_ms INTEGER NOT NULL, approved_by TEXT NOT NULL)`
  - `sessions (session_id TEXT PRIMARY KEY, project_id TEXT, bot_id TEXT, kind TEXT NOT NULL, channel_key TEXT, origin_session_id TEXT, title TEXT NOT NULL, state TEXT NOT NULL, worktree_path TEXT, worktree_branch TEXT, trigger_provenance_json TEXT, created_at_ms INTEGER NOT NULL, updated_at_ms INTEGER NOT NULL)`
  - `session_events (id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL REFERENCES sessions(session_id) ON DELETE CASCADE, seq INTEGER NOT NULL, role TEXT NOT NULL, payload_json TEXT NOT NULL, created_at_ms INTEGER NOT NULL, UNIQUE(session_id, seq))`
  - `group_messages (msg_id TEXT PRIMARY KEY, channel_id TEXT NOT NULL, project_id TEXT, hlc TEXT NOT NULL, origin_node_id TEXT NOT NULL, sender_kind TEXT NOT NULL, sender_id TEXT NOT NULL, body TEXT NOT NULL, mentions_json TEXT NOT NULL, reply_to_msg_id TEXT, created_at_ms INTEGER NOT NULL)` + index on `(channel_id, hlc)`
  - `peer_sync_cursors (peer_node_id TEXT NOT NULL, channel_id TEXT NOT NULL, last_hlc TEXT NOT NULL, PRIMARY KEY (peer_node_id, channel_id))`
  - `timer_cursors (trigger_key TEXT PRIMARY KEY, last_fired_ms INTEGER NOT NULL, next_fire_ms INTEGER NOT NULL)`
  - `workflow_runs (run_id TEXT PRIMARY KEY, session_id TEXT NOT NULL, workflow_id TEXT NOT NULL, status TEXT NOT NULL, current_step_id TEXT, state_json TEXT NOT NULL, updated_at_ms INTEGER NOT NULL)`
  - `workflow_steps (run_id TEXT NOT NULL REFERENCES workflow_runs(run_id) ON DELETE CASCADE, step_id TEXT NOT NULL, iteration INTEGER NOT NULL DEFAULT 0, status TEXT NOT NULL, output_json TEXT, started_at_ms INTEGER, finished_at_ms INTEGER, PRIMARY KEY (run_id, step_id, iteration))`
  - `plugin_kv (plugin_id TEXT NOT NULL, key TEXT NOT NULL, value_json TEXT NOT NULL, updated_at_ms INTEGER NOT NULL, PRIMARY KEY (plugin_id, key))`
  - `package_snapshots (snapshot_id TEXT PRIMARY KEY, package_id TEXT NOT NULL, archive_blob BLOB NOT NULL, plugin_kv_json TEXT NOT NULL, base_upstream_rev TEXT, created_at_ms INTEGER NOT NULL)`
  - `change_requests (req_id TEXT PRIMARY KEY, session_id TEXT, bot_id TEXT, target_package_id TEXT NOT NULL, rationale TEXT NOT NULL, diff_text TEXT NOT NULL, permission_delta_json TEXT NOT NULL, status TEXT NOT NULL, reviewer_note TEXT, created_at_ms INTEGER NOT NULL, resolved_at_ms INTEGER)`
  - `audit_logs (id INTEGER PRIMARY KEY AUTOINCREMENT, timestamp_ms INTEGER NOT NULL, actor TEXT NOT NULL, action_kind TEXT NOT NULL, target TEXT NOT NULL, decision TEXT NOT NULL, details_json TEXT NOT NULL)`
- **Verification:**
  - Unit tests using `TempDir` verifying migrations are idempotent, CRUD round-trips work for every repo, and concurrent reads + writes from 8 `tokio::spawn` tasks succeed without `SQLITE_BUSY`.
  - `cargo test -p bs-storage`

---

## Task `T1.4`: Hybrid Disk Workspace Loader, Bot Workspace Files, & Safe Memory Writer (`crates/bs-storage`)

- **Depends On:** `T1.3`
- **Files to Create:**
  - `crates/bs-storage/src/workspace_layout.rs`
  - `crates/bs-storage/src/bot_memory.rs`
- **Implementation Details:**
  1. **`AppPaths` (`workspace_layout.rs`):** Parameterized by root `home_dir: PathBuf` (defaults to `~/.bot-swarm` in prod, `TempDir` in tests):
     - `bots/<bot-slug>/{bot.toml, SOUL.md, AGENTS.md, memory/entries/}` for Global Bots.
       *(Status: every Bot is global now. A Project attaches Bots with `bots = [...]` in `project.settings.toml`. Bot Swarm does not move Bots of older layouts: a Bot still in `projects/<id>/bots/` stays Project-scoped until it is moved by hand.)*
     - `projects/<project-id>/{project.toml, project.settings.toml, context/, context-cache/, worktrees/}` for non-local/cloud Projects (`FR-U9`).
     - `<repo>/.bot-swarm/{project.toml, project.settings.toml, context/, workflows/, bots/<bot-slug>/{bot.toml, SOUL.md, AGENTS.md, memory/entries/}}` for repo-backed Projects (`FR-U9`).
  2. **Bot Scaffolding Helper:** `init_bot_workspace(dir, manifest, soul_md, agents_md)` creates `bot.toml`, `SOUL.md`, `AGENTS.md`, and `memory/entries/`. Reading a Bot's system context concatenates `SOUL.md` + `AGENTS.md` + latest `N` entries from `memory/` (without holding file locks).
  3. **Conflict-Free Concurrent Memory Writer (`bot_memory.rs` — `FR-S3`):**
     - `append_memory_entry(bot_dir, session_id, title, markdown_body) -> Result<PathBuf>`: writes atomically (write `.tmp` + `fs::rename`) to `memory/entries/<unix_ms>-<session_id_short>-<slug>.md` so 10 concurrent sessions on the same Bot never overwrite each other.
     - `search_memory(bot_dir, query) -> Result<Vec<MemoryHit>>`: case-insensitive substring/token search across `memory/`.
- **Verification:**
  - Test spawning 10 concurrent async tasks calling `append_memory_entry` on the same Bot workspace; assert all 10 entries exist intact with zero data loss.
  - Test initializing both a local-repo Project (`.bot-swarm/`) and a cloud-only Project (`~/.bot-swarm/projects/<id>/`).
  - `cargo test -p bs-storage`

---

## Task `T1.5`: `direnv`-Style Config Hash-Pinning & File Watcher (`crates/bs-storage`)

> **Status (2026-12-02).** Wired in both apps by `ConfigTrustMonitor` (`crates/bs-runtime/src/config_watch.rs`). It checks every Bot and Project at startup and watches their directories (not recursively). A changed `bot.toml` or `project.toml` moves the Bot or Project to `PendingConfigTrust` and unregisters it; the trusted hash restores it. The executor also checks `bot.toml` on disk before each turn. `SOUL.md` and `AGENTS.md` are not hash-pinned. *(2026-12-13)* `project.settings.toml` (name, icon, Bots) is not pinned either: the monitor applies a valid change at once (also at startup) and ignores an invalid one with a `project.settings_invalid` audit row. `T1.6`: secret leases now call the policy gate (`SecretLeaseRequest`).

- **Depends On:** `T1.4`
- **Files to Create:**
  - `crates/bs-storage/src/config_trust.rs`
- **Implementation Details (`SEC-S2`):**
  - Implement `ConfigTrustVerifier`:
    - `verify_file(db, path: &Path) -> Result<TrustStatus>`: reads file bytes, normalizes CRLF -> LF, computes SHA-256 hex, compares against `trusted_config_hashes`. Returns `Trusted` if matching, `UntrustedNew { sha256 }` if never approved, or `UntrustedModified { prev_sha256, new_sha256 }` if changed externally (e.g., via `git pull` or rogue script).
    - `trust_file(db, path: &Path, approved_by: &str) -> Result<String>`: records SHA-256 in `trusted_config_hashes` AND logs an entry in `audit_logs`. (Called automatically when the user saves `bot.toml` or `project.toml` through Bot Swarm's trusted Core IPC, or approves an external change in `core-approval://`.)
  - Integrate `notify` crate file watcher (debounced 250ms) watching registered `.bot-swarm/` directories to emit `ConfigChangedOnDisk` events when `SOUL.md`, `AGENTS.md`, `bot.toml`, or `project.toml` change.
- **Verification:**
  - Unit test: create `bot.toml` -> `UntrustedNew` -> `trust_file` -> `Trusted` -> externally append a `[[triggers]]` block -> immediately becomes `UntrustedModified` until re-trusted.
  - `cargo test -p bs-storage`

---

## Task `T1.6`: Pre-Wired `PolicyGate` Trait & Audit Interceptor (`crates/bs-proto`, `crates/bs-core`)

- **Depends On:** `T1.3`
- **Files to Create:**
  - `crates/bs-proto/src/policy.rs` (finalize action variants)
  - `crates/bs-core/src/policy_gate.rs`
- **Implementation Details (`SEC-U4`, `RES-1`):**
  - Define `PolicyCheckContext`:
    - `node_id: NodeId`, `project_id: Option<ProjectId>`, `bot_id: Option<BotId>`, `session_id: Option<SessionId>`, `session_kind: Option<SessionKind>`, `trigger_provenance: Option<TriggerProvenance>` (`UserInteractive` | `Timer` | `LocalEnvironment` | `ExternalIntegration { connector, verified_signature }`).
  - Define `PolicyAction`:
    - `TriggerFire { trigger_summary: String }`
    - `SessionStart { kind: SessionKind }`
    - `SubagentSpawn { depth: u8, role: String }`
    - `ToolCall { tool_name: String }`
    - `ContextAccess { mount_kind: String, write: bool, target: String }`
    - `ExecSpawn { binary: String, cwd: PathBuf }`
    - `GroupChatRoute { channel_id: String, consecutive_bot_turns: u32 }`
    - `SecretLeaseRequest { secret_name: String, sink_kind: String }`
  - Define `PolicyDecision`: `Allow` | `Deny { reason: String }` | `RequireUserApproval { prompt: String }`.
  - Implement `AllowAllV1PolicyGate` in `crates/bs-core/src/policy_gate.rs` which records structured audit entries into `bs-storage` (`audit_logs`) and returns `PolicyDecision::Allow` (plus a `RuleMockPolicyGate` for testing denials!).
- **Verification:**
  - Unit tests verifying both `Allow` logging to `audit_logs` and `Deny` short-circuiting via `RuleMockPolicyGate`.
  - `cargo test -p bs-core`
