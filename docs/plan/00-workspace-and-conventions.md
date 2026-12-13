# Workspace Layout, Shared Contracts, & Coding Rules for Agents

> **MANDATORY PRE-READ FOR IMPLEMENTING AGENTS**
> Read this file completely before implementing **any** task in `docs/plan/01-*.md` through `09-*.md`. Do **not** invent alternative crate names, directory structures, ID prefixes, or database engines.

---

## 1. Repository & Cargo Workspace Layout

All Rust crates share one workspace `Cargo.toml` at the repository root. Frontend packages (`skin-sdk`, bundled skins, mobile UI) use a single workspace (`pnpm-workspace.yaml` or `npm` workspaces) under `packages/` and `apps/`.

```text
bot-swarm/
├── Cargo.toml                         # Rust workspace root (resolver = "2", edition = "2021" or "2024")
├── package.json                       # JS/TS workspace root (TypeScript + Vite for skins/SDK, zero runtime bloat)
├── docs/                              # Architecture, requirements, vision, and this plan
├── crates/
│   ├── bs-proto/                      # Pure data types, IDs, TOML/JSON schemas, WorldGraph types, PolicyGate trait (zero IO)
│   ├── bs-storage/                    # rusqlite pool, migrations, CRUD repos, HLC causal log, config hash-pinning
│   ├── bs-vault/                      # SecretStore trait, macOS Keychain, Linux encrypted vault, Aho-Corasick scrubber, HTTP credential proxy, SUDO_ASKPASS helper
│   ├── bs-sandbox/                    # SandboxRunner trait, nono Seatbelt/Landlock wrapper, fallback POSIX user runner, git worktree manager
│   ├── bs-mcp/                        # Embedded local Core MCP server (JSON-RPC 2.0 over Unix domain socket / stdio)
│   ├── bs-harnesses/                  # AgentRunner trait, Native API loop (Anthropic/OpenAI/Gemini/Ollama), CLI adapters (claude, codex, gemini)
│   ├── bs-plugins/                    # rquickjs sandbox, TS stripper, WinterCG shim, Workflows engine, 3-layer overlay, diffy merge, GitHub PR client
│   ├── bs-core/                       # Orchestrator: BotManager, SessionScheduler (chat/task/automation), GroupChatRouter, TriggerBus, ContextManager, ApprovalGate
│   ├── bs-runtime/                    # Shared app composition root: production SessionExecutor (AgentRunner adapter), Core MCP backend + UDS server, restart recovery
│   └── bs-federation/                 # Phase 8: mTLS/Noise pairing, mDNS + Tailscale discovery, HLC log gossip, remote WorldGraph & Ed25519 signed approvals
├── apps/
│   ├── bs-desktop/                    # Phase 6: Tauri v2 desktop app (macOS first, Linux Phase 8) — skin:// protocol, polygon hit-testing, tray, core-approval:// window
│   ├── bs-headless/                   # Phase 8: WebView-free daemon binary — journald/syslog, CLI admin (`pair`, `status`, `unseal`), systemd unit generator
│   └── bs-mobile/                     # Phase 9: Straightforward fixed-UI mobile remote client (no custom skins)
└── packages/
    ├── skin-sdk/                      # Phase 6: Shared TypeScript WorldStore + CSS-variable-themeable React components
    └── bundled/                       # Official Priority-3 bundled packages (copied/embedded into app bundle)
        ├── plugin-workflows/          # Phase 5: Built-in deterministic workflows package + test.js
        ├── skin-classic-dashboard/    # Phase 7: Default skin composed 100% from @bot-swarm/skin-sdk
        ├── skin-iron-hud/             # Phase 7: Transparent frameless polygon-hit-tested floating HUD skin
        └── skin-rpg-islands/          # Phase 7: 2D Canvas/Pixi spatial RPG Islands showcase skin + SDK drawers
```

---

## 2. Canonical Identifier & Timestamp Formats (`crates/bs-proto`)

Use newtype wrappers (`#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]`) around `String` across all Rust & JSON boundaries:

| Type | Prefix / Format | Example | Notes |
| :--- | :--- | :--- | :--- |
| `NodeId` | `node_<ulid_or_slug>` | `node_01j9x8k2m4...` | Generated once on first daemon boot; persisted in `~/.bot-swarm/node.json`. |
| `ProjectId` | `proj_<slug_or_ulid>` | `proj_acme_billing` | Shared across federated nodes in `project.toml` (`FR-U7`). |
| `BotId` | `bot_<slug>` | `bot_main`, `bot_reviewer` | Scoped by `(Option<ProjectId>, BotId)`. |
| `SessionId` | `sess_<ulid>` | `sess_01j9x9a1b2...` | Sortable ULID (`ulid` crate). |
| `SubagentId` | `sub_<ulid>` | `sub_01j9x9c3d4...` | Forms a tree via `parent_subagent_id: Option<SubagentId>`. |
| `WorkflowRunId` | `wfr_<ulid>` | `wfr_01j9x9f5g6...` | Bound 1:1 to a `task` or `automation` `SessionId`. |
| `ChangeReqId` | `chg_<ulid>` | `chg_01j9x9h7j8...` | Tracks deterministic `SEC-U1` self-update requests. |
| `SecretLeaseId` | `{{BS_SECRET:<name>:<token>}}` | `{{BS_SECRET:linear:8f2a1c}}` | Ephemeral random suffix per session so agents cannot guess tokens across sessions. |
| `HlcTimestamp` | `<wall_ms>:<logical_u16>:<node_id>` | `1764470000123:0001:node_abc` | Used on `group_messages` and causal sync records (`FR-S10`). |

---

## 3. Non-Negotiable Security & Architectural Invariants

Every task implementation **MUST** obey these invariants (automated tests in Phase 7 assert all of them):

1. **No Bot-Spawning-Bot (`FR-U2`):** Do **not** add any MCP tool, Host API, or RPC allowing an agent/bot to create or start a new `Bot`. Agents may only:
   - Spawn `task` sessions on **their own** `BotId` (`session.spawn_task` from `chat`),
   - Spawn ephemeral `Subagent`s inside their active `SessionId`, or
   - Message existing Bots via Group Chat.
2. **No AI Control Over Self-Updates (`SEC-U1`):** Agents and plugins **never** write directly to `~/.bot-swarm/packages/local/`, `manifest.toml` permissions, `bot.toml`, or `project.toml` (the sandbox write-denies a repository Project's `project.toml`). `project.settings.toml` (a Project's name, icon and Bots) is not protected: Bots of the Project may edit it. All mutations to extensions go through `ApprovalGate::submit_change_request` and require a deterministic user action from the Core-owned approval UI (`core-approval://`) or a verified Ed25519 signature from a paired client.
3. **Config Hash-Pinning (`SEC-S2`):** Before activating any `project.toml` or `bot.toml` on disk, `bs-storage` computes `sha256(canonical_bytes)` and checks `trusted_config_hashes` in `state.db`. If untrusted/changed outside Bot Swarm's UI, mark the Bot/Project `PendingConfigTrust` and do **not** register its `[[triggers]]` or `[[context]]` mounts until the user approves in `core-approval://`.
4. **Zero Plaintext Secrets in Agent Space (`SEC-U3`, `SEC-S1`):**
   - Never pass a raw secret in `std::process::Command::args` (`ps aux` leak) or in LLM prompts/tool results.
   - Always wrap child `stdout` and `stderr` readers in `bs_vault::SecretScrubber` **before** persisting to SQLite, emitting to World Graph, or returning to an LLM/CLI.
5. **Unblocked `chat` Priority (`FR-S3`):** `SessionKind::Chat` uses a dedicated execution semaphore separate from `bot.max_concurrent_sessions` (which caps `SessionKind::Task` + `SessionKind::Automation`). Within a *single* `SessionId`, turns execute strictly one at a time in FIFO order (with live steer/cancel support).
6. **Mandatory `PolicyGate` Interception (`SEC-U4`):** Every trigger fire, session start, subagent spawn, MCP tool call, context access, subprocess `exec`, group-chat post, and secret lease request **must** call `policy_gate.check(...)` before executing. In v1, `AllowAllPolicyGate` logs to `audit_logs` and returns `Allow`, keeping the seam 100% wired for `RES-1`.
7. **Dogfooded Skin SDK (`FR-U11`):** `packages/bundled/skin-classic-dashboard` must not contain bespoke state/IPC/business logic—every widget it renders must live in `packages/skin-sdk` and be exported as a documented React component (see `packages/skin-sdk/README.md`).

---

## 4. Rust & TypeScript Engineering Standards for Smaller Models

- **Error Handling:** Use `thiserror` in library crates (`crates/bs-*`) with explicit enum variants; use `anyhow::Context` only at binary entrypoints (`apps/*`) and test harnesses. Never `.unwrap()` or `.expect()` on runtime user input, network IO, SQLite queries, or child process output.
- **Async & Blocking Boundaries:** Never run synchronous `rusqlite` queries or blocking filesystem/Git operations directly on `tokio` async worker threads—wrap SQLite access in a dedicated single-writer/multi-reader helper using `tokio::task::spawn_blocking` (or a dedicated actor thread over `tokio::sync::mpsc` + `oneshot`).
- **Testing Discipline:** Every task specifies exact unit/integration tests. Use `tempfile::TempDir` for isolated filesystem/SQLite/Git tests—**never** touch the developer's real `~/.bot-swarm` or macOS Keychain during automated `cargo test` (use `InMemorySecretStore` in unit tests; gate real Keychain tests behind `#[ignore = "requires interactive macOS keychain"]`).
- **Task Execution Protocol:**
  1. Read this file (`00-workspace-and-conventions.md`) and the target phase file (`0X-*.md`).
  2. Implement **one task ID at a time** in dependency order.
  3. Run the task's **Verification Commands** and ensure `cargo test` + `cargo clippy --workspace -- -D warnings` pass with zero warnings before moving to the next task.
