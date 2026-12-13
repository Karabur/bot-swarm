# Phase 5: QuickJS Runtime, Built-in Deterministic Workflows, Overlays, Approval Gate, & Upstream PRs

> **Pre-Read Required:** [`00-workspace-and-conventions.md`](./00-workspace-and-conventions.md)
> **Milestone:** `v1.0-mac` (Extensibility & Safe Self-Evolution)
> **Satisfies:** `FR-U8`, `FR-U10`, `FR-U12`, `FR-U13`, `FR-S6`, `FR-S8`, `FR-S11`, `FR-S12`, `NFR-S2`, `NFR-S4`, `SEC-U1`, `SEC-S3`, `SEC-S5`.

---

## Task `T5.1`: `manifest.toml` Validator & Isolated `rquickjs` Runtime (`crates/bs-plugins`)

> **Status (2026-12-02).** Logic plugins run in the production runtime of both apps (`crates/bs-runtime/src/logic_plugins.rs`, `LogicPluginHost`):
> - **Which packages.** Every package of kind `plugin` or `bundle` that the 3-layer overlay resolves (bundled, or written by the `ApprovalGate`). The entry file is `entry`, else `plugin.ts` / `plugin.js` / `index.ts` / `index.js`. The bundled `plugin-workflows` now loads too.
> - **Sandbox.** One `PluginRuntime` per plugin: 32 MB heap, 5 s per call (the host can set lower budgets), 512 KB JS stack. A call that goes over the heap limit fails with `MemoryLimitExceeded`. After 3 budget violations in a row the plugin is stopped (its tools are removed) until its package changes. The node and the other plugins keep running.
> - **`bs.kv`** is the `plugin_kv` table, scoped to the plugin id. **`bs.fetch`** checks `permissions.net` and goes through the node's `VaultHttpClient`. During a tool call it runs for the calling agent session, so it resolves only `{{BS_SECRET:…}}` placeholders leased to that session; the plugin never gets a raw secret. Without a vault HTTP client `bs.fetch` fails.
> - **Secret leases.** New manifest field `[permissions] secrets = ["<Bot secret name>", …]`. During a tool call, `bs.secrets.lease(name)` returns a placeholder `{{BS_SECRET:…}}` for a listed secret; anything else throws `PermissionDenied` (not listed, outside a tool call, e.g. while the plugin loads). The runtime (`bot_secrets::PluginSecretBroker`) reads the Bot secret record (`db.vault_secrets()`), refuses a secret that is not stored, has no allowed host or needs per-use approval, runs the PolicyGate `SecretLeaseRequest` check (sink kind `plugin:<plugin_id>`), and mints the lease through `RuntimeShared.leases` with the secret's stored hosts, bound to the calling session. The value never reaches JS: only `bs.fetch` → `VaultHttpClient` puts it in, for a host that both `permissions.net` and the secret allow. `bs.fetch` answers are scrubbed before the plugin sees them. Each lease is revoked when the call ends (`SecretLeaseManager::revoke_lease`, also on an error), and a placeholder in the call result is replaced with `[lease of secret <name>]`. `secrets` is part of `PermissionDelta` (`added_secrets` / `removed_secrets`): the desktop approval window and the mobile inbox show it, and a new secret needs Touch ID like a new `exec`.
> - **Timers and Promises.** `setTimeout` / `clearTimeout` / `setInterval` / `clearInterval` are real. A handler (or script) may return a Promise: the runtime runs the QuickJS job queue and the timers until it settles, inside the same time budget and memory limit. The call ends when its result is ready; timers still pending are dropped. A timer due after the budget ends the call with `ExecutionTimeout` at once; a Promise that nothing can settle fails at once. At most 1,000 pending timers per call; intervals are at least 1 ms.
> - **Execution model.** A call runs the plugin source in a fresh QuickJS context and then the handler (no state between calls except `bs.kv`).
> - **Status.** `bot-swarm-daemon package plugins` lists the plugins, their state (`loaded`, `failed`, `stopped`) and tools.
> - **Tests.** `crates/bs-plugins/src/qjs_runtime.rs` (timers, async results, lease rules), `crates/bs-runtime/tests/logic_plugins.rs` (secret lease end to end).
> - **Not done.** A secret that needs per-use approval cannot be leased by a plugin (no approval prompt for leases yet). A plugin written as an ES module (`import` / `export`) returns no tool result (the handler runs after the module, whose completion value is its evaluation Promise).

- **Depends On:** `T1.3`, `T1.6`, `T2.3`
- **Files to Create:**
  - `crates/bs-plugins/src/manifest.rs`
  - `crates/bs-plugins/src/ts_strip.rs`
  - `crates/bs-plugins/src/qjs_runtime.rs`
  - `crates/bs-plugins/src/lib.rs`
- **Implementation Details (`FR-U13`, `NFR-S4`):**
  1. **`ExtensionManifest` (`manifest.rs`):** Parse and validate `manifest.toml` (`id`, `kind = "skin" | "plugin" | "bundle"`, `version` semver, `api_version == 1`, `base_upstream_rev`, `[window]`, `BTreeMap<String, SettingFieldSchema>` under `[settings]`, and `[permissions]` with `exec: Vec<String>`, `net: Vec<String>`, `fs: Vec<String>`). Reject unknown `api_version` cleanly (`NFR-S4`).
  2. **Fast TypeScript Type-Stripper (`ts_strip.rs`):** Use `oxc_parser` + `oxc_transformer` + `oxc_codegen` (pure Rust, ~0.5ms per file, zero Node/esbuild binary needed!) so AI-generated `.ts` or `.js` plugins execute directly without external build tools (`NFR-U3`).
  3. **Per-Plugin `rquickjs` Sandbox (`qjs_runtime.rs`):**
     - Instantiate a dedicated `rquickjs::AsyncRuntime` per active logic plugin with `set_memory_limit(32 * 1024 * 1024)` (32 MB) and an interrupt handler enforcing max `5_000 ms` CPU wall time per JS callback (`NFR-U2`).
     - Inject WinterCG globals: `console.{log,warn,error}` -> `tracing`, `TextEncoder`/`TextDecoder`, `URL`, `crypto.randomUUID`, timers, `bs.kv.{get,set,delete}` (scoped strictly to this `plugin_id` in `plugin_kv`), and `bs.fetch` (enforcing `manifest.permissions.net` allowlist + routing through `VaultHttpClient` `T2.3`).
- **Verification:**
  - Unit tests: run TypeScript plugin using `bs.kv` and allowed `bs.fetch` -> succeeds; run `while(true){}` infinite loop -> interrupted cleanly at budget without hanging thread; call `bs.fetch("https://unlisted.com")` -> throws `PermissionDenied`.
  - `cargo test -p bs-plugins`

---

## Task `T5.2`: Dynamic Registry for Plugin Catalogs, Typed Launchers, & Agent Tools (`crates/bs-plugins`, `crates/bs-mcp`)

> **Status (2026-12-02).** Plugin tools reach the real Core MCP server:
> - **Names.** A tool registered with `bs.registerTool("ping", …)` is the MCP tool `<plugin_id>.ping`. A plugin cannot take a tool name of another plugin; a reload replaces all tools and catalogs of the plugin in one step (`ExtensionRegistry::replace_plugin`).
> - **Who may call.** New manifest field `[permissions] agents = ["*" | "bot:<bot_id>" | "project:<project_id>"]`. Empty means no session. `CoreMcpBackend::extra_tools_for(principal)` lists only the allowed tools in `tools/list`; `tools/call` refuses others as unknown. The field is part of `PermissionDelta` (`added_agents` / `removed_agents`), so the approval window and the mobile approval inbox show it.
> - **Async tools.** A handler may be `async` or return a Promise (see `T5.1`, timers); the tool result is the settled value, and a rejection is a tool error.
> - **Checks.** `dispatch_tool_call` runs the `PolicyGate` `ToolCall` check first, as for every tool. The result text is scrubbed with the runtime's scrubber before it goes to the agent.
> - **Catalogs.** Both apps use the runtime's registry, so plugin catalogs appear next to `workflows`.
> - **Tests.** `crates/bs-runtime/tests/logic_plugins.rs`.
> - **Not done.** `ContextConnector` / `IntegrationTrigger` hooks from JS.

- **Depends On:** `T3.4`, `T5.1`
- **Files to Create:**
  - `crates/bs-plugins/src/registry.rs`
- **Implementation Details (`FR-S6`):**
  - Allow plugins (and built-in packages) to register:
    1. **`CatalogSpec`:** `catalog_id`, `title`, `icon`, `list_items_fn`, and `launch_schema: Vec<LaunchParamField>` where field types use semantic primitives (`Prompt`, `FileList`, `ContextItems`, `Project`, `Bot`, `Select { options }`, `Boolean`, `Text`, `Number`).
    2. **`PluginAgentToolSpec`:** `tool_name` (namespaced `<plugin_slug>.<action>`), JSON Schema `input_schema`, description, and handler callback—automatically merged into `bs-mcp` `tools/list` & `tools/call` (`T3.4`) so both Native API bots and `claude`/`codex` CLI bots immediately discover newly installed/edited plugin tools!
    3. **Custom `ContextConnector` / `IntegrationTrigger` hooks** delegating to plugin JS handlers.
- **Verification:**
  - Integration test: load a sample QuickJS plugin registering catalog `"custom_checks"` and agent tool `"checks.ping"` -> assert `bs-mcp` `tools/list` includes `"checks.ping"` and invoking it returns the plugin's structured JSON response.
  - `cargo test -p bs-plugins`

---

## Task `T5.3`: Built-in Deterministic Workflows Engine & Bundled Package (`crates/bs-plugins`, `packages/bundled/plugin-workflows`)

> **Status (2026-12-02).** The engine runs in the production runtime of both apps (`crates/bs-runtime/src/workflows.rs`), with these differences from the text below:
> - **One entry point.** `start_workflow_run` checks the workflow and its inputs, writes the journal row, and queues a `task` (or `automation`) session on the Bot's lane. The desktop `workflows` catalog launch, the headless remote catalog launch, and `workflow.run` use it.
> - **Executor.** `WorkflowSessionExecutor` wraps the harness executor. A session with a `workflow_id` runs the engine; any other session runs one harness turn. `agent_prompt` steps are harness turns of the same session (Bot checks, sandbox, security layer, streamed output). `harness_or_bot` may name a harness or the session's own Bot, never another Bot (`FR-U2`). `exec` steps run in the node's OS sandbox with the Bot's deny list, no network, and the policy gate. Without an OS sandbox they fail closed.
> - **Restart.** Startup recovery requeues workflow sessions like other background sessions. The executor resumes the run from the journal, so completed steps do not run again. The `left_to_workflow_engine` report field is gone.
> - **Approval.** A `human_approval` step ends the turn as `WaitingInput`. `resolve_workflow_approval` records the answer and puts the session back on its lane. The desktop shows waiting steps in the trusted approval window (it opens when a workflow pauses) with *Approve* / *Deny*; headless uses `bot-swarm-daemon workflow approvals | approve | deny`. Each answer writes a `workflow.approval` audit row. The mobile client cannot answer them yet.
> - **Triggers.** A `[[triggers]]` workflow action queues an `automation` session. Its seed prompt is the run's inputs as a JSON object (`params` plus `trigger_event`), so the inputs survive a restart. `TriggerHost` listens to `subscribe_workflows()` only to draw the Bot → session flow edge.
> - **MCP tools.** `workflow.list` lists the workflows the session can see (Project first, then `~/.bot-swarm/workflows`) and the files that failed to load. `workflow.run` works only from a Bot's `chat` session, on that Bot, like `session.spawn_task`. `workflow.define` writes only to the caller's Project (`<project config root>/workflows/<id>.yaml`); agents cannot write global workflows.
> - **World Graph.** `WorldSession::dag_steps` and `progress` follow every checkpoint. Branches that did not run show as skipped when the run completes. Scheduler state updates keep the DAG.
> - **Tests.** `crates/bs-runtime/tests/workflow_runtime.rs` covers a condition branch end to end, resume after restart, approval, MCP list/run, and trigger seed inputs.

- **Depends On:** `T2.5`, `T2.6`, `T3.2`, `T3.5`, `T5.2`
- **Files to Create:**
  - `crates/bs-plugins/src/workflows/{schema.rs, engine.rs, journal.rs}`
  - `packages/bundled/plugin-workflows/{manifest.toml, plugin.ts, test.ts}`
- **Implementation Details (`FR-U8`, `FR-S8`):**
  1. **Declarative Workflow Definition Schema (`.yaml` or `.toml` in `<project>/.bot-swarm/workflows/` or `~/.bot-swarm/workflows/`):**
     - Fields: `id`, `name`, `description`, `inputs: Vec<LaunchParamField>` (e.g., `prompt`, `files`), `max_loop_iterations: u32` (default `5`, hard cap `25`), `steps: Vec<WorkflowStepSpec>`.
     - Step types (`#[serde(tag = "type", rename_all = "snake_case")]`):
       - `AgentPrompt { id, title, harness_or_bot: Option<String>, prompt_template: String, output_var: Option<String> }` *(supports `"run claude agent with this prompt"`!)*
       - `Exec { id, title, program: String, args: Vec<String>, output_var: Option<String>, allow_nonzero: bool }` *(runs inside `nono` `SandboxRunner`!)*
       - `GitCommit { id, title, message_template: String, add_all_tracked: bool }` *(supports `"commit changes"` safely inside task worktree!)*
       - `Condition { id, expr: ConditionExpr, then_steps: Vec<WorkflowStepSpec>, else_steps: Vec<WorkflowStepSpec> }` *(deterministic comparison on step `exit_code`, `status`, or JSON output fields—no arbitrary `eval` needed)*
       - `Loop { id, until_expr: ConditionExpr, max_iterations: u32, step_timeout_sec: u64, body: Vec<WorkflowStepSpec> }`
       - `HumanApproval { id, prompt_template: String }` *(pauses run in `WaitingInput` until approved in UI/chat)*
  2. **Durable SQLite Checkpoint Engine (`journal.rs` & `engine.rs`):**
     - Before and after every step/iteration, persist state to `workflow_runs` and `workflow_steps` (`T1.3`) and update `WorldSession::dag_steps` in `WorldGraph` (`T3.1`) + emit `FlowEdge` (`step_a -> step_b`) so Sci-Fi Pipeline, Factory, and Dashboard skins animate live progress!
     - On daemon restart or `<1s` plugin hot-reload, `resume_incomplete_workflows()` resumes from the last completed `workflow_steps` checkpoint without re-running finished steps.
  3. **Tools & Catalog Registration:**
     - Register MCP tools `workflow.define` (validates schema & writes `.yaml` to `<project>/.bot-swarm/workflows/`), `workflow.list`, and `workflow.run` (launches a `task` session executing the workflow).
     - Register the **`Workflows` Catalog** (`catalog_id = "workflows"`) exposing all project + global workflows and their `inputs` (`prompt`, `files`, etc.) so any skin can list and run workflows!
- **Verification:**
  - End-to-end test in `crates/bs-plugins`: define a workflow (`implement` via mock `claude` -> `run tests` via `exec` -> `loop` up to 3x until `exit_code == 0` -> `git_commit`) -> simulate test failure on iter 1 and pass on iter 2 -> verify commit created in `TaskWorktree`, `workflow_steps` journal recorded both iterations, and infinite-loop test terminates cleanly at `max_iterations` with `LoopLimitExceeded`.
  - Test interrupting & resuming from SQLite checkpoint after simulated restart.
  - `cargo test -p bs-plugins`

---

## Task `T5.4`: 3-Layer Package Overlay Resolver, `.zip`/Git Import, & Atomic Code+State Snapshots (`crates/bs-plugins`)

> **Status (2026-12-13): Differs.** An import no longer queues a change request. `ApprovalGate::import_package_zip` and `import_package_git` stage the package, run the verification, then the Core LLM security review (`PackageReviewer`, architecture §5.3). A failed review installs nothing and returns the findings; a passing review is stored in `package_reviews` (keyed by the tree hash) and installs the package at once. An installed package runs only while its files match a passing review; `package_review` (IPC) and `bot-swarm-daemon package review <id>` review it again. The text below describes the first design.
>
> **Status (2026-12-02).**
> - **Git import.** `ApprovalGate::submit_git_import(url, git_ref, requested_by)` fetches a tag, branch or commit with `bs_plugins::clone_git_package` into a temp directory, then runs the same verification and approval queue as a `.zip` import. Host `git` runs with `HOST_GIT_HARDENING` (no `core.fsmonitor`, no hooks), no `ext::`/`fd::` transports, no submodules, no LFS filters, `core.symlinks=false`, no system or global config, no terminal prompt, and a 120 s limit. URLs and refs that could be read as options are refused; the tree must have no symbolic links and be at most 32 MB. `.git` is removed before verification. Desktop: IPC `package_import_git` (every caller, Core included, goes through the approval window). Headless: `bot-swarm-daemon package import-git <url> --ref <tag>` (approve from a paired device).
> - **Export.** Desktop IPC `package_export_zip` (trusted windows may write a `.zip` file; a skin gets base64). Headless: `bot-swarm-daemon package export <id> <out.zip>` (works without the daemon). Export and import round-trip (tests in `approval_gate.rs`, `trust_boundary.rs`, `package_cmd.rs`).

- **Depends On:** `T1.3`, `T5.1`
- **Files to Create:**
  - `crates/bs-plugins/src/overlay.rs`
  - `crates/bs-plugins/src/importer.rs`
  - `crates/bs-plugins/src/snapshots.rs`
- **Implementation Details (`FR-U12`, `FR-S11`):**
  1. **3-Layer Overlay (`overlay.rs`):**
     - Scan `bundled/` (Priority 3), `~/.bot-swarm/packages/installed/` (Priority 2), and `~/.bot-swarm/packages/local/` (Priority 1). Highest priority wins per `package_id`.
     - `fork_to_local(package_id) -> Result<PathBuf>`: copies active package into `packages/local/<id>/` and records `base_upstream_rev = "sha256:<tree_hash>"` inside `manifest.toml`.
  2. **Package Import/Export (`importer.rs`):**
     - `import_zip(zip_path)` (enforcing zip-slip path containment + `manifest.toml` validation; requires user permission approval before enabling if `[permissions]` is non-empty) & `export_zip(package_id, out_path)` so users can share skins/plugins before Marketplace (`POST-1`).
  3. **Atomic Code + State Snapshots (`snapshots.rs`):**
     - `create_snapshot(package_id)` zips `packages/local/<id>/` into `package_snapshots.archive_blob` AND serializes all `plugin_kv` rows for `package_id` into `package_snapshots.plugin_kv_json` in a single SQLite transaction.
     - `rollback_latest(package_id)` restores both directory files and `plugin_kv` rows in <200ms!
- **Verification:**
  - Test: bundled v1.0 -> fork to `local/` -> mutate code + `plugin_kv` -> `create_snapshot` -> break code + mutate `plugin_kv` -> `rollback_latest` -> assert both files and `plugin_kv` match pre-edit state byte-for-byte.
  - `cargo test -p bs-plugins`

---

## Task `T5.5`: Verification Sandbox, Deterministic Out-of-AI `ApprovalGate`, & `<1s` Hot-Reload (`crates/bs-core`)

> **Status (2026-12-02).** After an approved change:
> - **Logic plugins** load again (the runtime compares a hash of each package tree). In the test, the new code answers 12 ms after approval. A call that is running finishes with the old code. When the new code fails to load, the old tools stay and the plugin shows `failed`.
> - **Skins.** The desktop sends `bs://skin-reload` to the skin window for every changed skin or bundle package, and reloads the window when the active skin changed.
> - **Requesting session.** The gate adds a `system` session event (`event = "change_request_resolved"`, with `approved` and the note) and a live output line on the session. API harness chat history gives the next turn this notice as a user message. `ApprovalResolved` is still sent to the world.

- **Depends On:** `T3.1`, `T5.4`
- **Files to Create:**
  - `crates/bs-core/src/approval_gate.rs`
- **Implementation Details (`FR-U10`, `NFR-S2`, `SEC-U1`, `SEC-S3`):**
  1. **Agent Submission (`submit_change_request`):**
     - Called when an agent invokes `app.request_change` (`T3.4`). Accepts `(target_package_id, unified_diff_or_files, rationale)`.
     - Stages proposed edit in an isolated temp directory (`/tmp/bs-verify-<chg_id>`), computes exact unified diff (`similar` / `diffy`) and `PermissionDelta` (highlighting any added `exec`, `net`, or `fs` permissions!), and runs **Verification Gate**: `manifest.toml` validation + TS syntax check + `test.js`/`test.ts` in throwaway QuickJS sandbox (`2_000ms` timeout).
     - If verification fails: returns structured error trace immediately to the agent (`no files modified`, zero user interruption).
     - If verification passes: persists `change_requests` (`status = "awaiting_user_approval"`) and emits `WorldDelta::ApprovalRequested` to Core's trusted approval channel (`core-approval://` in Phase 6).
  2. **Deterministic Resolution (`resolve_change_request` — Unreachable from MCP / Plugin APIs!):**
     - Callable **only** via internal Rust Core handle owned by the native trusted UI window (or verified Ed25519 signature from a paired device in Phase 8/9).
     - On `Approve`: calls `create_snapshot` (`T5.4`), atomically swaps staged directory into `packages/local/<id>/`, hot-reloads QuickJS module or broadcasts `SkinReload` event (`<1s` total latency, leaving running `tokio` child sessions untouched!), logs to `audit_logs`, and unblocks/notifies the requesting session.
- **Verification:**
  - Test: submit invalid JS -> rejected by sandbox before reaching approval queue; submit valid tweak -> enters `awaiting_user_approval` (assert `packages/local/` is still untouched!) -> call `resolve_change_request(Approve)` -> snapshot saved, `packages/local/` updated, and reload event emitted in `<200ms`.
  - `cargo test -p bs-core`

---

## Task `T5.6`: Non-Blocking `diffy` 3-Way Merge, Override Graduation, Secret Sanitizer, & Zero-Git Upstream PRs (`crates/bs-plugins`)

> **Status (2026-12-02).** Upstream PRs need the user's approval (decided 2026-12-02). A skin calls `package_submit_upstream_pr` without any token: Core sanitizes the local override (`DiffSanitizer`: stored secrets, API keys, PEM keys, e-mail addresses, home paths) and queues the request in memory. The trusted approval window opens and shows the target, title, body, every sanitized file and the redaction count, with *Submit pull request* / *Discard*. Only *Submit* reads a token: the GitHub token stored for all Bots (`github.token.global`), else the user's `gh` login. The skin follows the state with `package_upstream_pr_status` (no content, no token). Each decision writes a `package.upstream_pr` audit row. Queued requests do not survive a restart. The GitHub device flow is not used. `preview_three_way_merge` and the graduation event are still not wired.

- **Depends On:** `T2.2`, `T5.4`
- **Files to Create:**
  - `crates/bs-plugins/src/reconcile.rs`
  - `crates/bs-plugins/src/sanitizer.rs`
  - `crates/bs-plugins/src/upstream_pr.rs`
- **Implementation Details (`FR-U12`, `FR-S12`, `SEC-S5`):**
  1. **Non-Blocking Upgrade Reconciliation & Graduation (`reconcile.rs`):**
     - On startup after a core binary update: compare each `packages/local/<id>`'s `base_upstream_rev` against `bundled/<id>`'s current hash.
     - If `local/` tree matches new `bundled/` tree (or matches a recorded `submitted_upstream_patch_hash` present in bundled release notes/hashes): emit `OverrideGraduationAvailable { package_id }` offering 1-click retirement of `packages/local/<id>` back to official `bundled/`!
     - If both `bundled/` and `local/` diverged from `base_upstream_rev`: keep `local/` active without blocking startup (`api_version` compatibility), and provide `preview_three_way_merge(package_id)` using `diffy::merge` on text files (reporting clean merge vs. conflict hunks for user/AI review through `ApprovalGate`).
  2. **Client-Side Secret & PII Sanitizer (`sanitizer.rs` — `SEC-S5`):**
     - Combines `SecretScrubber` (`T2.2`) + regex detectors for high-entropy bearer/API keys (`sk-...`, `ghp_...`, `gho_...`, `xoxb-...`, `AIza...`, PEM blocks), email addresses, and local home paths (`/Users/<username>/` -> `$HOME/`), returning `(sanitized_diff, Vec<RedactionFinding>)`.
  3. **Zero-Git HTTPS PR Submitter (`upstream_pr.rs`):**
     - Implements GitHub OAuth Device Flow (`POST https://github.com/login/device/code`) + GitHub REST Git Data API (`forks` -> `git/blobs` -> `git/trees` -> `git/commits` -> `git/refs` -> `pulls`) over `reqwest` HTTPS so non-developers can submit a local fix upstream with zero `git` CLI installed!
- **Verification:**
  - Unit tests: (a) 3-way merge clean & conflict cases via `diffy`; (b) graduation detection when upstream incorporates local patch; (c) sanitizer catching fake `sk-proj-...` key, PEM header, email, and `/Users/alice/work` path in outgoing diff; (d) mock GitHub REST server verifying full Device Flow + PR creation sequence.
  - `cargo test -p bs-plugins`
