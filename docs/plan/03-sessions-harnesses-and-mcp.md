# Phase 3: Semantic World Graph, Typed Concurrent Sessions, Group Chat, Core MCP, & Dual Harnesses

> **Pre-Read Required:** [`00-workspace-and-conventions.md`](./00-workspace-and-conventions.md)
> **Milestone:** `v1.0-mac` (Swarm Execution Engine)
> **Satisfies:** `FR-U2`, `FR-U3`, `FR-U5`, `FR-S1`, `FR-S2`, `FR-S3`, `FR-S7`, `FR-S9`, `SEC-U4`.

---

## Task `T3.1`: Live Semantic World Graph Store & Delta Broadcaster (`crates/bs-core`)

- **Depends On:** `T1.2`, `T1.3`
- **Files to Create:**
  - `crates/bs-core/src/world_hub.rs`
- **Implementation Details (`FR-S1`):**
  - Maintain an in-memory `RwLock<WorldState>` hydrated on daemon startup from `bs-storage` (`projects`, `bots`, active `sessions`) + a bounded ring buffer (`VecDeque`, cap `500`) of recent `FlowEdge` events.
  - Expose:
    - `snapshot(&self) -> WorldSnapshot`: returns full current state for newly opened/switched skins (`NFR-S2`). For any standalone session with `bot_id == None`, synthesize a transient contractor `WorldBot` (`kind = "ephemeral_contractor"`) in the snapshot so spatial skins never encounter dangling sessions.
    - `subscribe(&self) -> broadcast::Receiver<WorldDelta>` (`tokio::sync::broadcast` capacity `2048`).
    - Mutation helpers (`upsert_bot`, `upsert_session`, `upsert_subagent`, `remove_subagent`, `emit_flow`) that atomically update `WorldState` and broadcast the corresponding `WorldDelta`.
    - Rollup helper `compute_bot_aggregate_state(bot_id)` (`NeedsInput` > `Error` > `Working` > `Idle`) so single-avatar HUD skins (`skin-iron-hud`) get deterministic priority eye colors even when 5 sessions run concurrently.
- **Verification:**
  - Unit test: hydrate from DB -> subscribe -> run parallel session/subagent state transitions -> assert subscriber receives ordered `WorldDelta`s and a fresh `snapshot()` matches accumulated deltas identically.
  - `cargo test -p bs-core`

---

## Task `T3.2`: Typed Session Scheduler (`chat` / `task` / `automation`), Priority Lanes, & `spawn_task` (`crates/bs-core`)

- **Depends On:** `T1.6`, `T2.6`, `T3.1`
- **Files to Create:**
  - `crates/bs-core/src/scheduler.rs`
- **Implementation Details (`FR-U2`, `FR-U3`, `FR-S2`, `FR-S3`):**
  1. **Two Separate Concurrency Lanes per Bot:**
     - **Interactive `chat` Lane:** Unbounded by background tasks! Each `chat` `SessionId` (e.g., `dm:<bot_id>` or `group:<channel_id>:<bot_id>`) owns its own per-session FIFO turn `mpsc::Receiver<ChatTurn>` + `CancellationToken` / steer channel—ensuring `chat` replies start **immediately** even when all background worker slots are busy, while rapid back-to-back messages *within the same `chat` session* execute strictly sequentially in order.
     - **Background Worker Pool (`task` + `automation`):** Guarded per Bot by `Arc<tokio::sync::Semaphore>` initialized to `bot_manifest.max_concurrent_sessions` (default `4`). Excess `task` or `automation` launches enter `SessionState::Queued` in SQLite & `WorldGraph` and acquire a permit FIFO as running sessions finish.
  2. **`spawn_task` Context Handoff (`FR-U3`, `FR-S2`):**
     - `spawn_task_from_chat(origin_session_id, title, distilled_brief, context_refs, isolate_worktree: bool, workflow_id: Option<String>) -> Result<SessionId>`:
       - Calls `PolicyGate::check(SessionStart { kind: SessionKind::Task })`.
       - If `isolate_worktree == true` and the Project has a `LocalDir` Git repo mount, calls `WorktreeManager::create_task_worktree` (`T2.6`).
       - Creates a new `SessionKind::Task` session with `origin_session_id = Some(...)` and seeds **only** `SOUL.md` + `AGENTS.md` + recent Bot `memory/` + Project Context Manifest + `distilled_brief` + `context_refs` (deliberately omitting noisy raw `chat` history).
  3. **Completion & Blocker Callbacks to `chat`:**
     - When a `task` session transitions to `Completed`, `Failed`, or `WaitingInput`, inject a structured system notification event (`TaskCallbackEvent { task_session_id, title, status, summary, worktree_branch }`) into `origin_session_id` and emit a `FlowEdge` (`task -> chat`).
  4. **Live Steer & Cancel:**
     - `steer_session(session_id, instruction)` interrupts/appends high-priority user guidance to an active session; `cancel_session(session_id)` triggers its `CancellationToken` and kills any child CLI process cleanly.
- **Verification:**
  - Integration test with a slow mock `AgentRunner`: saturate a Bot (`max_concurrent_sessions = 2`) with 3 `task` sessions (assert 2 `Working`, 1 `Queued`) -> send a `chat` message on the same Bot -> assert `chat` completes in <50ms while the 2 `task`s are still running -> when `task` 1 finishes, assert `task` 3 transitions `Queued -> Working` and `origin_session_id` receives `TaskCallbackEvent`.
  - `cargo test -p bs-core`

---

## Task `T3.3`: Many-to-Many Group Chat Router, Anti-Loop Guard, & Context Preamble (`crates/bs-core`)

> **Status (built):**
> - `GroupChatRouter::attach_scheduler` connects the router to the `SessionScheduler`. `AgentRuntime::start` and the desktop app call it. The headless daemon now owns one router and passes it to the runtime.
> - Channel membership comes from the scheduler. Bots registered with a Project scope are participants of `proj:<project_id>:*`. Global Bots are participants of `global:*`. `register_bot` and `unregister_bot` change membership at once. The Main Bot is `bot_main`.
> - Every post goes through one path, `post_message` / `post_message_with`. Desktop IPC, the MCP tool `group_chat.post`, and headless `SendChatReq` all use it. Headless no longer writes to `group_messages` directly.
> - For each woken Bot, the router starts or continues the `chat` session `group:<channel_id>:<bot_id>` and queues a turn. The prompt is the last 20 channel messages up to the trigger. `PolicyGate` `SessionStart` runs when the session starts.
> - The final answer of a completed turn is posted back to the channel as the Bot's message (`reply_to` = the trigger). This post goes through the anti-loop guard and the `GroupChatRoute` check like any Bot post.
> - No post-back if the Bot called `group_chat.post` or `group_chat.ack_no_reply` during the turn, if it answered `NO_REPLY`, or if the turn did not complete.
> - Chat and task turns get the `PromptBuilder` preamble: environment, `SOUL.md`, `AGENTS.md`, full recent memory entries, sibling Bots in the same scope, and the hygiene rule. Chat turns also get the Project manifest summary.
>
> **Differences from the plan:**
> - The plan names a memory "index". The preamble keeps the full memory entries, as the earlier context did.
> - A post without `project_id` on a `proj:*` channel takes the Project from the channel ID.
> - User posts are not checked with `GroupChatRoute`. Only Bot posts are, as the plan says.
> - The router and the federation `CausalSyncEngine` keep separate HLC clocks. Local posts do not observe remote HLCs yet.

- **Depends On:** `T1.3`, `T1.6`, `T3.2`
- **Files to Create:**
  - `crates/bs-core/src/group_chat.rs`
  - `crates/bs-core/src/prompt_builder.rs`
- **Implementation Details (`FR-U5`, `FR-S9`):**
  1. **`GroupChatRouter` (`group_chat.rs`):**
     - Supports Project channels (`proj:<project_id>:general` + custom topic channels) and Global channels (`global:general`).
     - Stamp every message with `HlcClock::tick` (`T1.2`), persist to `group_messages`, and emit `FlowEdge { kind: "group_chat", ... }`.
     - **Mention & Anti-Loop Routing (`FR-S9`):**
       - Parse `@<bot_slug>` and `@all` mentions.
       - When a **User** posts: reset `consecutive_bot_turns = 0` for the channel; route to explicitly `@mentioned` Bots, or if none mentioned on a Project channel, route to the Project's **"Main" Bot** (`FR-U2`).
       - When a **Bot** posts: increment `consecutive_bot_turns`; call `PolicyGate::check(GroupChatRoute { ... })`; ONLY wake other Bots explicitly `@mentioned` in that message; if `consecutive_bot_turns >= max_autonomous_turns` (default `6`), pause routing and emit `WaitingInput` banner ("Group chat paused after 6 bot-to-bot turns — click Continue or reply").
       - Support `ack_no_reply(channel_id, msg_id, emoji)` so Bots can acknowledge without triggering another reply turn.
  2. **Environment & Project-State Hygiene Preamble (`prompt_builder.rs` — `FR-U5`):**
     - Build the canonical system preamble injected into every Bot session:
       - Host `NodeId` & OS environment summary
       - Bot's `SOUL.md` + `AGENTS.md` + recent `memory/` index
       - Sibling Bots active in the same Project/Global scope (names, roles, `@slug` handles)
       - **Explicit Project-State Hygiene Rule** (for Project-bound Bots): *"Store durable project decisions, specs, and shared notes in the Project Context (`.bot-swarm/context/` or project docs) via `context.write_project_note` rather than private bot `memory/`, so users and sibling bots share one source of truth."*
- **Verification:**
  - Test two mock Bots (`@alice`, `@bob`) mentioning each other in a loop -> assert router stops deterministically at turn 6 without hanging, and resets immediately once the user posts a message.
  - Test `ack_no_reply` produces zero downstream session wakeups.
  - `cargo test -p bs-core`

---

## Task `T3.4`: Embedded Local Core MCP Server & Stdio Bridge (`crates/bs-mcp`)

- **Depends On:** `T3.2`, `T3.3`
- **Files to Create:**
  - `crates/bs-mcp/src/protocol.rs` (MCP JSON-RPC 2.0 `initialize`, `tools/list`, `tools/call`)
  - `crates/bs-mcp/src/tools.rs`
  - `crates/bs-mcp/src/uds_server.rs`
  - `crates/bs-mcp/src/stdio_bridge.rs`
- **Implementation Details (`FR-S7`, `SEC-U1`, `FR-U2`):**
  - Run a single Unix Domain Socket MCP server inside the daemon (`~/.bot-swarm/run/mcp.sock`, mode `0600`), authenticating each connection via a per-session bearer token (`BS_MCP_TOKEN`) mapped to `(NodeId, ProjectId, BotId, SessionId, SessionKind)`.
  - Provide a tiny stdio relay function (`run_stdio_to_uds_bridge(sock_path, token)`) invokable as `bot-swarm internal-mcp-stdio` so external CLIs (`claude`, `codex`, `gemini`) connect over standard MCP stdio with zero open TCP ports!
  - **Exact Tools Exposed (all gated by `PolicyGate::check(ToolCall)`):**
    - `swarm.environment_info` & `swarm.list_bots`
    - `group_chat.read`, `group_chat.post`, `group_chat.ack_no_reply`, `group_chat.list_channels`
    - `session.spawn_task` *(only enabled when caller `SessionKind == Chat`; spawns on **same** `BotId`)*, `session.list`, `session.get`, `session.steer`, `session.cancel`
    - `subagent.spawn`, `subagent.status`, `subagent.cancel`
    - `memory.append`, `memory.search`, `memory.delete`
    - `context.list_mounts`, `context.list`, `context.search`, `context.read`, `context.write_project_note`, `context.delete`
    - `workflow.define`, `workflow.list`, `workflow.get`, `workflow.run`, `workflow.run_status`, `workflow.delete`
    - `package.list`, `access.request`, `access.request_list`
    - `app.request_change` *(submits deterministic `ChangeRequest` per `SEC-U1`; never modifies files directly)*
  - **Invariant Check:** Assert `tools/list` contains **zero** tool to create/start a new `Bot` (`FR-U2`).
- **Verification:**
  - Integration test connecting over `stdio_bridge` -> `initialize` -> `tools/list` -> calling `group_chat.post`, `memory.append`, and `session.spawn_task` (asserting `session.spawn_task` is rejected if called from a `Task` session rather than `Chat`).
  - `cargo test -p bs-mcp`

---

## Task `T3.5`: `AgentRunner` Trait & Recursive Ad-Hoc Subagent Manager (`crates/bs-harnesses`)

- **Depends On:** `T2.5`, `T3.1`
- **Files to Create:**
  - `crates/bs-harnesses/src/runner.rs`
  - `crates/bs-harnesses/src/subagents.rs`
  - `crates/bs-harnesses/src/lib.rs`
- **Implementation Details (`FR-U2`, `FR-S1`):**
  - Define `AgentRunner` trait: `run_turn(&self, req: TurnRequest, events_tx: mpsc::Sender<HarnessEvent>, cancel: CancellationToken) -> Result<TurnOutcome>`.
  - `HarnessEvent` normalizes all provider/CLI activity into World Graph updates (`ThinkingDelta`, `ToolStarted { name, activity_kind, summary }`, `ToolFinished`, `SubagentSpawned`, `SubagentFinished`, `AssistantMessage`, `PermissionPrompt`).
  - Implement `SubagentManager` (`subagents.rs`):
    - Allows any active `SessionId` (or child `SubagentId` recursively up to `max_subagent_depth = 4`) to spawn ephemeral ad-hoc `Subagent`s running a focused prompt with read-only or inherited sandbox scope.
    - Registers `WorldSubagent` in `WorldGraph` on spawn, emits `FlowEdge` (`session/parent_subagent -> child_subagent`), enforces cancellation propagation (`child_token = parent_token.child_token()`), and removes/marks completed on finish so ephemeral minions vanish cleanly in spatial skins.
- **Verification:**
  - Unit test spawning nested subagents at depth 1 -> 2 -> 3 -> 4 (succeeds) and depth 5 (returns `MaxSubagentDepthExceeded`), and verifying cancelling the root `SessionId` aborts all nested subagents within 50ms.
  - `cargo test -p bs-harnesses`
- **Status (2026-12-02):** Wired into the apps. `bs-runtime` owns one `SubagentManager` per node (`RuntimeShared::subagents`) with a production executor (`crates/bs-runtime/src/subagents.rs`): a subagent runs with the running turn's own runner and request (same harness, sandbox, workspace; fresh prompt, no history, no `--resume`). API harnesses reach it through `ApiAgentRunner::with_subagent_manager` (`plan_api`); CLI harnesses through the Core MCP tools `subagent.spawn` (waits by default, `wait: false` returns at once), `subagent.status`, `subagent.cancel`, all limited to the caller's session. A subagent finishes (`completed`, `failed`, `cancelled`) only when it and all its subagents have finished: when its own work ends first it is `waiting_subagents` (`SessionState::WaitingSubagents`, subagents only, never stored) and a `SubagentUpdated` event shows that in the World Graph; its final state comes from its own work, and `subagent.spawn` (wait) answers only then. Nothing new starts under a finished subagent. `subagent.cancel` on a running or waiting subagent cancels it and every subagent below it (through the registry, on top of the child-of-parent cancel tokens); on a finished subagent it cancels nothing and answers `cancelled: false` with its state (2026-12-08). `McpSessionPrincipal::subagent_id` names a subagent caller (a CLI subagent gets its own MCP token), so its spawns nest under it and it cannot reset the depth by naming a shallower or foreign parent. Depth limit 4 and `PolicyGate` `SubagentSpawn` checks run in `SubagentManager::spawn_async`. Subagents are cancelled with the turn attempt (cancel, steer, restart) and forgotten when it ends; only `SubagentSpawned` / `SubagentUpdated` / `SubagentFinished` of a child run reach the session's World Graph (never its text or CLI session id). Tests: `crates/bs-runtime/tests/subagents_e2e.rs` (MCP depth chain 1→4 + refusal at 5, cancel of a finished subagent, `wait` returning after the subagents, cancel cascade from a running and from a waiting subagent to its grandchildren, API depth chain with a scripted provider, cancel with the session turn) and `subagents::tests` in `bs-harnesses`. Not done: a subagent's tool activity is not shown on its World Graph entity (it stays `Thinking` until it finishes); no read-only sandbox scope option (subagents always inherit the session's scope).

---

## Task `T3.6`: Backend A — Native API Agent Loop (`crates/bs-harnesses`)

- **Depends On:** `T2.3`, `T2.5`, `T3.4`, `T3.5`
- **Files to Create:**
  - `crates/bs-harnesses/src/api_runner/{mod.rs, anthropic.rs, openai_compat.rs, gemini.rs, builtin_tools.rs}`
- **Implementation Details (`FR-S7`):**
  - Implement streaming tool-calling agent loop supporting `"api:anthropic/<model>"`, `"api:openai/<model>"`, `"api:gemini/<model>"`, and `"api:ollama/<model>"`.
  - Authenticate API calls exclusively through `VaultHttpClient` (`T2.3`) using `{{BS_SECRET:...}}` leases so provider API keys never enter Rust agent context structs or logs.
  - Expose built-in workspace tools (`fs_read`, `fs_edit`, `glob`, `grep`, `exec` running inside `SandboxRunner` `T2.5` + `SecretScrubber` `T2.2`) alongside all Core MCP tools (`T3.4`), mapping each tool call to its `ActivityKind` (`Reading`, `Editing`, `RunningCli`, `Committing`, etc.) for spatial skins.
- **Verification:**
  - Integration test against a local mock SSE LLM server executing a 3-turn tool loop (`fs_read` -> `fs_edit` -> `exec` -> final answer) inside a `TempDir` sandbox and verifying emitted `HarnessEvent`s + scrubbed output.
  - `cargo test -p bs-harnesses`
- **Status (2026-12-02): streaming and token usage done.**
  - All four providers stream (`stream: true`; Gemini uses `streamGenerateContent?alt=sse`; OpenAI/Ollama ask for `stream_options.include_usage`). HTTP goes through `VaultHttpClient::send_streaming`, which resolves `{{BS_SECRET:...}}` like `send` and scrubs error bodies, headers and stream errors. `api_runner/streaming.rs` decodes SSE split at any byte, assembles tool calls from fragments, and sends scrubbed `AssistantTextDelta` / `ThinkingTextDelta` events while the reply arrives (a hold-back window catches secrets split across deltas). A reply that is not `text/event-stream` falls back to the buffered parsers.
  - The run still ends with `AssistantMessage(final)`. The executor forwards deltas as `SessionOutputDelta { continuation: true }` chunks and skips the final message when it repeats the streamed text. Skins join continuation chunks with no separator.
  - Token usage: `bs_proto::TokenUsage` (input excludes cache reads/writes; output includes reasoning). `HarnessEvent::TokenUsage { model, usage }` comes from every API response and from claude `result` (`modelUsage` per model) and codex `turn.completed`. The executor stores one row per turn and model in `token_usage` (migration `006_token_usage.sql`; read API `StorageDb::token_usage()`: `list_for_session`, `totals`, `session_totals`) and keeps a live total in `WorldSession.token_usage` (hydrated from storage on start).
  - Not done: `agy` reports no usage and still sends its text deltas as whole `AssistantMessage`s; no cost (USD) tracking; no UI for usage beyond the World Graph field.

---

## Task `T3.7`: Backend B — External CLI Harness Adapters (`claude`, `codex`, `gemini`) (`crates/bs-harnesses`)

- **Depends On:** `T2.5`, `T3.4`, `T3.5`
- **Files to Create:**
  - `crates/bs-harnesses/src/cli_runner/{mod.rs, claude.rs, codex.rs, gemini.rs}`
- **Implementation Details (`FR-S7`, `SEC-U2`):**
  1. Write an ephemeral MCP config JSON in `/tmp/bs-sess-<id>/mcp.json` pointing to `bot-swarm internal-mcp-stdio` with `BS_MCP_SOCK` and `BS_MCP_TOKEN`.
  2. Spawn the CLI inside `SandboxRunner` (`nono` from `T2.5`, with `HTTP_PROXY` / credential gateway env vars available if secret leases are granted):
     - **`claude` Adapter (`claude.rs`):** Run `claude -p --verbose --output-format stream-json --mcp-config <mcp.json>` (passing system preamble via `--append-system-prompt`, resuming multi-turn `chat` sessions via `--resume <claude_session_id>` stored in `sessions` metadata!). Parse NDJSON events (`assistant`, `tool_use`, `Task` subagents, `result`) into `HarnessEvent`s (`ActivityKind`, `WorldSubagent`, `FlowEdge`).
     - **`codex` & `gemini` Adapters:** Structured JSON/headless flags + MCP server registration normalizing output into the identical `HarnessEvent` stream.
  3. **Zero Headless Hang Guarantee:** Close stdin or handle structured permission callbacks via Core's approval channel with configurable timeout—never allow a background `task` or `automation` CLI process to block indefinitely on an unattached TTY prompt.
- **Verification:**
  - Create fake mock CLI scripts (`fake-claude`, `fake-codex`) emitting realistic NDJSON tool/subagent streams and invoking `bot-swarm internal-mcp-stdio`; run them through `CliHarnessRunner` + `NonoSandboxRunner` and assert `WorldGraph` updates, `--resume` session continuity, and clean process kill on `CancellationToken::cancel()`.
  - `cargo test -p bs-harnesses`
- **Status (2026-12-02):** All three CLIs get the Core MCP server (`bot-swarm internal-mcp-stdio`; the MCP socket is allowed in the sandbox for every CLI through the security layer's `core_sockets`).
  - `claude`: ephemeral `--mcp-config` file (unchanged).
  - `codex` (verified with codex-cli 0.170.0): `codex exec` takes `-c mcp_servers.bot-swarm.{command,args,env_vars,tool_timeout_sec}` before `resume`. `env_vars = ["BS_MCP_SOCK","BS_MCP_TOKEN"]` forwards only those variables from codex's environment to the server (checked with a logging server: other variables were not forwarded), so the token is never in argv or a file. `tool_timeout_sec = 3600` because codex's 60 s default is shorter than `subagent.spawn` and `access.request` waits.
  - `agy` (verified with agy 1.5.21): no per-run flag; `--settings` rejects `mcpServers`. `agy mcp add` writes `$HOME/.gemini/config/mcp_config.json` (`{"mcpServers":{name:{command,args,env}}}`), which `agy mcp list` reads. The runner merges a `bot-swarm` entry into that file in agy's app-owned `HOME` (`CliHarnessConfig::agy_home`) before each turn. That `HOME` is shared by all agy turns, so the entry holds no token; the token is only in the agy process environment. **Not verified:** that agy's language server passes its environment on to the MCP server process (agy needs a real sign-in before it starts MCP servers). If it does not, agy turns run without Core MCP tools.
  - Fake `codex` end-to-end through the production executor: `fake_codex_gets_the_core_mcp_server_and_spawns_a_subagent_through_it` in `crates/bs-runtime/tests/subagents_e2e.rs` (argv overrides, socket/token env, a real `subagent.spawn` over the socket that runs a nested codex subagent, `resume` continuity with the session's own thread).
