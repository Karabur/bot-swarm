/** Canonical identifier aliases matching `crates/bs-proto/src/ids.rs`. */
export type NodeId = string;
export type ProjectId = string;
export type BotId = string;
export type SessionId = string;
export type SubagentId = string;
export type WorkflowRunId = string;
export type ChangeReqId = string;
export type HlcTimestamp = string;

/** Typed execution lane for a session (`crates/bs-proto/src/world.rs`). */
export type SessionKind = "chat" | "task" | "automation";

/** Lifecycle state of a session or subagent (`crates/bs-proto/src/world.rs`). */
export type SessionState =
  | "queued"
  | "thinking"
  | "acting"
  | "waiting_input"
  | "waiting_subagents"
  | "completed"
  | "failed"
  | "cancelled";

/** Aggregate operational state of a persistent Bot (`crates/bs-proto/src/world.rs`). */
export type BotState =
  | "idle"
  | "working"
  | "needs_input"
  | "error"
  | "paused"
  | "pending_config_trust";

/** Fine-grained current activity rendered by skins (`crates/bs-proto/src/world.rs`). */
export type ActivityKind =
  | "idle"
  | "thinking"
  | "waiting"
  | "reading"
  | "editing"
  | "running_cli"
  | "testing"
  | "committing"
  | "chatting"
  | "waiting_human";

/** Execution status of a deterministic workflow step inside a session's DAG view. */
export type DagStepStatus =
  | "pending"
  | "running"
  | "completed"
  | "failed"
  | "skipped";

export interface DagStepView {
  step_id: string;
  label: string;
  status: DagStepStatus;
  depends_on: string[];
  iteration: number;
}

export interface WorldNode {
  id: NodeId;
  name: string;
  online: boolean;
  os: string;
  is_local: boolean;
  last_seen_ms?: number | null;
}

export interface WorldProject {
  id: ProjectId;
  name: string;
  node_id: NodeId;
  anchor_path?: string | null;
  pending_config_trust: boolean;
  /**
   * The Lucide icon shown next to the Project's name, as a kebab-case name (`rocket`,
   * `building-2`). Missing or `null`: the Project's initial shows instead.
   */
  icon?: string | null;
}

export interface WorldBot {
  id: BotId;
  node_id: NodeId;
  /**
   * Set only for a Bot that belongs to one Project (an older or repository-backed layout).
   * Global Bots have `null` here and list their Projects in `project_ids`.
   */
  project_id?: ProjectId | null;
  name: string;
  role?: string | null;
  state: BotState;
  activity: ActivityKind;
  paused: boolean;
  /**
   * Projects the Bot works in: the Projects whose `project.settings.toml` `bots` attach it (or
   * its own Project). Missing from older hosts; use `project_id` there.
   */
  project_ids?: ProjectId[];
  /** The swarm's coordinator (Crewmate): lists first. Missing from older hosts. */
  coordinator?: boolean;
}

export interface WorldSession {
  id: SessionId;
  kind: SessionKind;
  node_id: NodeId;
  project_id?: ProjectId | null;
  bot_id?: BotId | null;
  origin_session_id?: SessionId | null;
  title: string;
  state: SessionState;
  activity: ActivityKind;
  worktree_branch?: string | null;
  /**
   * Provider of the agent that runs the session: `claude`, `codex`, `agy`, `grok`, or `api:<provider>`
   * (a `ProviderLogo` id). Absent until it is known, and from older hosts.
   */
  harness?: string | null;
  progress?: number | null;
  complexity?: number | null;
  dag_steps: DagStepView[];
  /** Tokens used by all turns of this session so far (absent until the first report). */
  token_usage?: TokenUsage | null;
  created_at_ms: number;
  updated_at_ms: number;
}

/** Normalized LLM token counts (`input_tokens` excludes cache reads and writes). */
export interface TokenUsage {
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  reasoning_tokens: number;
}

export interface WorldSubagent {
  id: SubagentId;
  session_id: SessionId;
  parent_subagent_id?: SubagentId | null;
  role: string;
  state: SessionState;
  activity: ActivityKind;
}

export type FlowKind =
  | "group_message"
  | "task_spawned"
  | "task_callback"
  | "subagent_spawned"
  | "workflow_step"
  | "approval_event"
  | "context_access";

export interface FlowEdge {
  id: string;
  timestamp_ms: number;
  from_id: string;
  to_id: string;
  kind: FlowKind;
  summary: string;
}

export interface WorldSnapshot {
  generated_at_ms: number;
  nodes: WorldNode[];
  projects: WorldProject[];
  bots: WorldBot[];
  sessions: WorldSession[];
  subagents: WorldSubagent[];
  recent_flows: FlowEdge[];
}

export type WorldEntityKind =
  | "node"
  | "project"
  | "bot"
  | "session"
  | "subagent";

export type WorldEntity =
  | ({ entity_kind: "node" } & WorldNode)
  | ({ entity_kind: "project" } & WorldProject)
  | ({ entity_kind: "bot" } & WorldBot)
  | ({ entity_kind: "session" } & WorldSession)
  | ({ entity_kind: "subagent" } & WorldSubagent);

export type WorldDelta =
  | { type: "entity_upserted"; entity: WorldEntity }
  | { type: "entity_removed"; entity_kind: WorldEntityKind; id: string }
  | { type: "flow_emitted"; flow: FlowEdge }
  | {
      type: "approval_requested";
      change_req_id: ChangeReqId;
      target_package_id: string;
      rationale: string;
      bot_id?: BotId | null;
      session_id?: SessionId | null;
    }
  | {
      type: "approval_resolved";
      change_req_id: ChangeReqId;
      approved: boolean;
      reviewer_note?: string | null;
    }
  | {
      /** Live chunk of agent output; append to the `(session_id, turn_id, channel)` buffer. */
      type: "session_output_delta";
      session_id: SessionId;
      turn_id: string;
      channel: SessionOutputChannel;
      text: string;
      /**
       * `true` for a streamed token delta that continues the previous chunk (append with no
       * separator). Absent or `false` starts a new message.
       */
      continuation?: boolean;
    }
  | {
      /** Live tool call started within the agent turn. */
      type: "session_tool_started";
      session_id: SessionId;
      turn_id: string;
      call_id: string;
      tool_name: string;
      activity_kind: ActivityKind;
      summary: string;
      detail?: string | null;
      started_at_ms: number;
    }
  | {
      /** Live tool call finished within the agent turn. */
      type: "session_tool_finished";
      session_id: SessionId;
      turn_id: string;
      call_id: string;
      tool_name: string;
      is_error: boolean;
      output?: string | null;
      finished_at_ms: number;
    }
  | {
      /** Turn ended; `output_text` is authoritative (error text when `failed`). */
      type: "session_turn_finished";
      session_id: SessionId;
      turn_id: string;
      final_state: SessionState;
      output_text: string;
    };

/** Stream a `session_output_delta` chunk belongs to. */
export type SessionOutputChannel = "assistant" | "thinking";

/** Client-side view of one tool call within a live agent turn. */
export interface SessionToolCallView {
  call_id: string;
  tool_name: string;
  activity_kind: ActivityKind;
  summary: string;
  /** Full formatted tool call arguments for expanded inspection. */
  detail?: string;
  /** Tool output or error text, when available. */
  output?: string;
  started_at_ms: number;
  finished_at_ms?: number;
  is_error?: boolean;
}

/** Client-side view of one agent turn assembled from streaming deltas. */
export interface SessionTurnView {
  session_id: SessionId;
  turn_id: string;
  /** Assistant text streamed so far (replaced by the final output when finished). */
  assistant_text: string;
  thinking_text: string;
  /** Tool calls observed in this turn, oldest first. */
  tool_calls: SessionToolCallView[];
  finished: boolean;
  final_state?: SessionState;
  /** Local receive time of the first delta (for ordering). */
  started_at_ms: number;
}

export interface PowerThrottleEvent {
  target_fps: number;
  reason?: string;
}

export type ExtensionKind = "skin" | "plugin" | "bundle";

export interface SkinReloadEvent {
  package_id: string;
  kind?: ExtensionKind;
  version_snapshot_id?: string;
  elapsed_ms?: number;
}

/** Context mounts declared in `project.toml` (`crates/bs-proto/src/config.rs`). */
export type ContextMountSpec =
  | {
      kind: "local_dir";
      path: string;
      label?: string | null;
    }
  | {
      kind: "ssh_dir";
      host: string;
      port?: number | null;
      user?: string | null;
      path: string;
      credential: string;
    }
  | {
      kind: "google_drive";
      folder_id: string;
      credential: string;
      cache_mirror?: boolean;
    }
  | {
      kind: "linear";
      team: string;
      project?: string | null;
      credential: string;
      cache_mirror?: boolean;
    }
  | {
      kind: "plugin";
      connector_id: string;
      config?: Record<string, unknown>;
      credential?: string | null;
    };

export interface ProjectManifest {
  project_id: ProjectId;
  name: string;
  /** The Lucide icon of the Project (kebab-case name). Leave it out to keep the current one. */
  icon?: string | null;
  /**
   * Global Bots attached to the Project (each must exist on the host). Leave it out of a
   * `project_save_manifest` call to keep the Project's current Bots.
   */
  bots?: BotId[];
  context: ContextMountSpec[];
}

/** One Bot of the host in `bot_list_all`, with the Projects it is attached to. */
export interface BotListItem {
  bot_id: BotId;
  name: string;
  role?: string | null;
  /** `null` for a global Bot; a Project for a Bot that belongs to that one Project. */
  scope_project_id: ProjectId | null;
  project_ids: ProjectId[];
  workspace_path: string;
  pending_config_trust: boolean;
  paused: boolean;
}

export type CatchUpPolicy = "run_once_on_wake" | "skip_missed";

export type EnvEventKind =
  | "app_started"
  | "screen_unlocked"
  | "screen_locked"
  | "node_online"
  | "fs_changed"
  | "power_on_battery"
  | "power_ac_connected"
  | "app.started"
  | "screen.unlocked"
  | "screen.locked"
  | "node.online"
  | "fs.changed"
  | "power.on_battery"
  | "power.ac_connected";

export type TriggerAction =
  | { session_prompt: string }
  | { workflow: string; params?: Record<string, unknown> | null };

export type TriggerSpec =
  | {
      kind: "timer";
      id?: string | null;
      cron?: string | null;
      /** IANA time zone for `cron`; omitted means the node's local time zone. */
      tz?: string | null;
      interval_sec?: number | null;
      catch_up?: CatchUpPolicy;
      action: TriggerAction;
    }
  | {
      kind: "environment";
      id?: string | null;
      event: EnvEventKind;
      cooldown_sec?: number | null;
      action: TriggerAction;
    }
  | {
      kind: "integration";
      id?: string | null;
      connector: string;
      event: string;
      filter?: Record<string, unknown> | null;
      cooldown_sec?: number | null;
      action: TriggerAction;
    };

export interface BotManifest {
  id?: BotId | null;
  name: string;
  role?: string | null;
  harness: string;
  max_concurrent_sessions: number;
  triggers: TriggerSpec[];
  allowed_secrets: string[];
  /** Model of a CLI harness. Absent: the CLI's own default. */
  model?: string | null;
  /** Reasoning level of a CLI harness. Absent: the CLI's own default. */
  effort?: ReasoningEffort | null;
  /** The swarm's coordinator: it may give tasks to every Bot. Only the user sets it. */
  coordinator?: boolean;
}

/** How much a CLI harness reasons before it answers, lowest first. */
export type ReasoningEffort = "low" | "medium" | "high" | "xhigh" | "max";

/** One model of a provider (`bot_model_options`). */
export interface ModelChoice {
  /** The value of `model` in `bot.toml`. */
  id: string;
  label: string;
  /** Reasoning levels the model takes, lowest first. Empty: the model has no levels. */
  efforts: ReasoningEffort[];
}

/** One provider in the model selector: an agent CLI, or the API provider the Bot is on. */
export interface ModelProvider {
  /** `claude`, `codex`, `agy`, `grok`, or `api:<provider>`. */
  id: string;
  label: string;
  /** A CLI provider: the CLI is installed. */
  installed: boolean;
  /** The provider also takes a model name that is not in `models`. */
  custom_models: boolean;
  models: ModelChoice[];
}

/** What a Bot runs and what it can run (`bot_model_options`, `bot_set_model`). */
export interface BotModelOptions {
  bot_id: BotId;
  project_id?: ProjectId | null;
  /** The id of the Bot's provider. A harness the host does not know matches no provider. */
  provider: string;
  /** `null`: the provider's own default model. */
  model?: string | null;
  /** `null`: the provider's own default reasoning level. */
  effort?: ReasoningEffort | null;
  /** The Bot's `bot.toml` waits for the user's approval; the Bot does not run until then. */
  pending_config_trust: boolean;
  pending_reason?: string | null;
  providers: ModelProvider[];
}

/** One `memory/` file of a Bot workspace (`bot_read_workspace`). */
export interface MemoryEntrySummary {
  file_name: string;
  content: string;
  modified_ms?: number | null;
}

/** Result of `bot_read_workspace` (host `BotWorkspaceView`). */
export interface BotWorkspaceFiles {
  bot_id: BotId;
  /** The Bot's project (inferred by the host when the call did not name one). */
  project_id?: ProjectId | null;
  workspace_path: string;
  manifest: BotManifest;
  /** `bot.toml` as it is on disk. */
  bot_toml: string;
  soul_md: string;
  agents_md: string;
  recent_memories: MemoryEntrySummary[];
}

/** Semantic UI primitive kind for typed catalog/workflow launcher inputs (`crates/bs-plugins/src/registry.rs`). */
export type LaunchParamFieldType =
  | { kind: "prompt" }
  | { kind: "file_list" }
  | { kind: "context_items" }
  | { kind: "project" }
  | { kind: "bot" }
  | { kind: "select"; options: string[] }
  | { kind: "boolean" }
  | { kind: "text" }
  | { kind: "number" };

export type LaunchParamField = LaunchParamFieldType & {
  name: string;
  label: string;
  description?: string | null;
  required: boolean;
  default?: unknown;
};

export interface CatalogItem {
  id: string;
  title: string;
  description?: string | null;
  metadata?: Record<string, unknown>;
  inputs: LaunchParamField[];
}

export interface CatalogDescriptor {
  catalog_id: string;
  plugin_id: string;
  title: string;
  icon?: string | null;
  launch_schema: LaunchParamField[];
}

/** A catalog source (e.g. one workflow file) that failed to load (`catalog_list`). */
export interface CatalogLoadError {
  /** File name relative to the catalog directory, or `null` for catalog-wide failures. */
  file?: string | null;
  reason: string;
}

/** Wire shape of one `catalog_list` row (host `CatalogWithItems`). */
export interface CatalogWithItems {
  descriptor: CatalogDescriptor;
  items: CatalogItem[];
  load_errors: CatalogLoadError[];
}

/** A catalog as `<CatalogLauncher>` uses it (see `normalizeCatalogEntries`). */
export interface CatalogListEntry {
  catalog: CatalogDescriptor;
  items: CatalogItem[];
  /** Sources that could not be loaded; valid `items` are still listed. */
  load_errors?: CatalogLoadError[];
}

/** One problem the Core security review found in a package. */
export interface ReviewFinding {
  /** `low`, `medium`, `high` or `critical`. */
  severity: string;
  file: string;
  issue: string;
}

/** The Core LLM security review of a package's files (host `PackageReview`). */
export interface PackageReview {
  verdict: "pass" | "fail";
  summary: string;
  findings: ReviewFinding[];
  /** The model that reviewed, or `none` when the review could not run. */
  model: string;
  reviewed_at_ms: number;
}

/**
 * Result of `package_import_zip` / `package_import_git`. The package is installed only when
 * the Core security review passed; a failed review installs nothing and has no override.
 */
export type PackageImportOutcome =
  | {
      outcome: "installed";
      package_id: string;
      version: string;
      kind: ExtensionKind;
      /** An earlier installed version was replaced. */
      replaced: boolean;
      permission_delta: Record<string, unknown>;
      review: PackageReview;
    }
  | { outcome: "review_failed"; package_id: string; review: PackageReview }
  | { outcome: "validation_failed"; errors: string[] };

/** Result of `package_export_zip`. */
export interface PackageExportResult {
  package_id: string;
  version: string;
  /** `local`, `installed` or `bundled`. */
  layer: string;
  /** Written file (trusted windows only). */
  out_path?: string;
  /** The `.zip` archive, base64. */
  bytes_base64?: string;
  size_bytes: number;
}

export type SettingFieldType =
  | "string"
  | "boolean"
  | "number"
  | "integer"
  | "select";

export interface SettingFieldSchema {
  type: SettingFieldType;
  label?: string | null;
  description?: string | null;
  default?: unknown;
  options?: string[];
  required?: boolean;
}

export type PackageLayer = "local" | "installed" | "bundled";

export type UpgradeStatus =
  | { status: "up_to_date" }
  | {
      status: "graduation_ready";
      package_id: string;
      local_hash: string;
      bundled_hash: string;
    }
  | {
      status: "merge_required";
      package_id: string;
      base_rev?: string | null;
      local_hash: string;
      bundled_hash: string;
    }
  | { status: "local_only"; package_id: string };

/** One row of `package_list_all` (host `PackageInfoView`). */
export interface PackageSummary {
  id: string;
  name?: string | null;
  kind: ExtensionKind;
  version: string;
  layer: PackageLayer;
  upgrade_status: UpgradeStatus;
  /** `true` when `package_rollback` has a snapshot to restore. */
  has_snapshots: boolean;
  /**
   * The package runs: built-in, a change the user approved, or an installed package whose
   * current files passed the Core security review.
   */
  trusted: boolean;
  /** The security review of the current files (installed packages only). */
  review?: PackageReview | null;
}

/** Result of `package_rollback`: the latest snapshot was restored. */
export interface PackageRollbackResult {
  package_id: string;
  snapshot_id: string;
  restored_at_ms: number;
}

export interface UpstreamPrRequest {
  package_id: string;
  upstream_owner: string;
  upstream_repo: string;
  base_branch: string;
  branch_name: string;
  title: string;
  body: string;
}

/**
 * State of an upstream PR request. A skin can only queue a PR; the user submits or discards it
 * in the trusted approval panel, and Core uses the stored GitHub token. A skin never sees the
 * token or the content sent.
 */
export type UpstreamPrStatus = {
  request_id: string;
  package_id: string;
  file_count: number;
  redaction_count: number;
} & (
  | { state: "awaiting_approval" }
  | { state: "submitted"; pr_number: number; pr_url: string }
  | { state: "failed"; error: string }
  | { state: "discarded" }
);

/** A package's declared `[permissions]` (host `ExtensionPermissions`). */
export interface ExtensionPermissions {
  exec: string[];
  net: string[];
  fs: string[];
  agents?: string[];
  secrets?: string[];
}

/** One skin of `skin_list_available` / the result of `skin_activate` (host `SkinDescriptor`). */
export interface SkinInfo {
  id: string;
  name: string;
  description?: string | null;
  layer: PackageLayer;
  active: boolean;
  polygon_hit_test: boolean;
  /** What its manifest asks for. */
  permissions: ExtensionPermissions;
  /** The skin can be activated: built-in, or installed with a passing security review. */
  trusted: boolean;
}

export interface TaskCallbackEvent {
  task_session_id: SessionId;
  title: string;
  status: SessionState;
  summary: string;
  worktree_branch?: string | null;
  /** The Bot that ran the task when the coordinator gave it to another Bot. */
  delegated_to?: BotId | null;
}

/**
 * A file attached to a direct chat message (v1: an image). The host makes the id and stores the
 * bytes; `chat_attachment_get` reads them for the transcript.
 */
export interface ChatAttachment {
  /** `att_<ulid>`. Absent on a message the host has not accepted yet. */
  id?: string;
  /** How the message text refers to it, without brackets: `image 1` for `[image 1]`. */
  label: string;
  /** `image/png`, `image/jpeg`, `image/gif` or `image/webp`. */
  mime: string;
  /** Size in bytes. */
  size: number;
  /** The original file name, if the file had one. */
  name?: string | null;
  /** Client-side only: a `data:` URL of the image of a message sent from this pane. */
  preview_url?: string;
}

export interface ChatMessage {
  msg_id: string;
  sender_kind: "user" | "bot" | "system";
  sender_id: string;
  sender_name?: string | null;
  body: string;
  created_at_ms: number;
  mentions?: string[];
  task_callback?: TaskCallbackEvent | null;
  /** Files attached to a user message of a direct chat. */
  attachments?: ChatAttachment[];
  /** Origin platform of this message (e.g. `"telegram"`). Omitted for local messages. */
  source?: string | null;
  /** Human-readable origin tag shown in the chat transcript (e.g. `"Telegram"`). */
  source_label?: string | null;
  streaming?: boolean;
  /** Client-side only: tool calls observed during this streamed turn. */
  tool_calls?: SessionToolCallView[];
  /** Client-side only: the host did not accept this message; the pane offers Retry. */
  failed?: boolean;
}

/** Result of `worktree_get_diff` (host `WorktreeSummary`). */
export interface WorktreeDiffResponse {
  /** Files changed against the task's base commit, sorted. */
  changed_files: string[];
  /** `git status --porcelain` of the worktree (uncommitted changes). */
  porcelain_status: string;
  /** Unified diff of committed and tracked changes against the base commit. */
  unified_diff: string;
}

/** What `worktree_merge` / `worktree_discard` did. */
export type WorktreeActionOutcome = "merged" | "no_changes" | "conflict" | "discarded";

/** Result of `worktree_merge` and `worktree_discard` (host `WorktreeMergeView`). */
export interface WorktreeMergeResponse {
  session_id: SessionId;
  outcome: WorktreeActionOutcome;
  /** `HEAD` after a merge. */
  commit_sha?: string | null;
  conflicting_files: string[];
  /** `true` when the worktree directory was removed. */
  worktree_removed: boolean;
  /** One line for the user. */
  message: string;
}

export interface SubagentTreeNode {
  subagent: WorldSubagent;
  children: SubagentTreeNode[];
}

export interface ApprovalRequestState {
  change_req_id: ChangeReqId;
  target_package_id: string;
  rationale: string;
  bot_id?: BotId | null;
  session_id?: SessionId | null;
  resolved?: boolean;
  approved?: boolean;
  reviewer_note?: string | null;
}

export interface BotAggregateState {
  bot: WorldBot | undefined;
  state: BotState;
  activeSessionCount: number;
  sessions: WorldSession[];
}

export interface PluginSettingsPayload {
  plugin_id: string;
  schema: Record<string, SettingFieldSchema>;
  values: Record<string, unknown>;
}

/**
 * What the user looks at where a skin shows an `<ApprovalPanel>`: the chat of a Bot (and its
 * Project), a view of a Project, or the Packages view.
 */
export interface ApprovalSubject {
  bot_id?: BotId | null;
  project_id?: ProjectId | null;
  /** `true` for the Packages view. */
  packages?: boolean;
}

export type ApprovalKind =
  | "self_update"
  | "package"
  | "config"
  | "workflow"
  | "upstream_pr"
  | "access"
  | "browser_takeover"
  | "mcp_request";

/**
 * Something that waits for the user's decision: its key, its kind and its owner. Core drops
 * owners that no longer exist, so an item never waits where the user cannot go.
 */
export interface WaitingApproval {
  /**
   * Names the item. A key changes when the item changes in a way that needs a new review (the
   * key of a config holds its content hash).
   */
  key: string;
  kind: ApprovalKind;
  bot_id: BotId | null;
  project_id: ProjectId | null;
}

/** What waits for the user's decision (`approvals_state`, the `bs://approvals` event). */
export interface ApprovalsState {
  waiting: WaitingApproval[];
}

/** How a package change widens or narrows its permissions (host `PermissionDelta`). */
export interface PermissionDelta {
  added_exec: string[];
  removed_exec: string[];
  added_net: string[];
  removed_net: string[];
  added_fs: string[];
  removed_fs: string[];
  added_sandbox?: string[];
  removed_sandbox?: string[];
  added_agents?: string[];
  removed_agents?: string[];
  added_secrets?: string[];
  removed_secrets?: string[];
}

/** A package change that a Bot asks for (`approval_list_pending`). */
export interface PackageChangeItem {
  req_id: ChangeReqId;
  target_package_id: string;
  /** The Bot's words: show them as text only. */
  rationale: string;
  diff_text: string;
  permission_delta: PermissionDelta;
  /** Core asks for Touch ID when the user approves it. */
  requires_touchid: boolean;
  bot_id: BotId | null;
  session_id: SessionId | null;
  created_at_ms: number;
}

/** Result of `approval_resolve`. */
export interface PackageChangeResolution {
  req_id: ChangeReqId;
  target_package_id: string;
  approved: boolean;
  snapshot_id: string | null;
  applied_path: string | null;
  elapsed_ms: number;
}

/** A commit of a self-update. */
export interface SelfUpdateCommit {
  sha: string;
  subject: string;
}

/** A Bot's commit of Bot Swarm itself, built by Core in its sandbox (host `UpdateRequest`). */
export interface SelfUpdateRequest {
  id: string;
  created_at_ms: number;
  updated_at_ms: number;
  status: string;
  /** The Bot's words: show them as text only. */
  summary: string;
  session_id: SessionId | null;
  origin_session_id: SessionId | null;
  bot_id: BotId | null;
  project_id: ProjectId | null;
  repo_root: string;
  branch: string | null;
  commit: string;
  base_build_id: string | null;
  base_commit: string | null;
  build_id: string | null;
  commits: SelfUpdateCommit[];
  reverts: SelfUpdateCommit[];
  files: Array<{
    path: string;
    status: string;
    additions: number | null;
    deletions: number | null;
  }>;
  /** Sensitive areas that the diff touches. */
  flags: Array<{ kind: string; title: string; paths: string[] }>;
  warnings: string[];
  build_seconds: number | null;
  message: string | null;
}

/** A self-update as the approval panel shows it (`self_update_list`). */
export interface SelfUpdateView {
  request: SelfUpdateRequest;
  /** The diff against the running build. */
  diff: string;
  diff_truncated: boolean;
  /** The end of the build log. */
  log_tail: string;
}

/** Result of `self_update_resolve`. */
export interface SelfUpdateResolution {
  request_id: string;
  /** `rejected`, `installed` or `closed` (the request no longer waits). */
  status: string;
  /** `true` when Bot Swarm restarts now. */
  restarting: boolean;
  message: string;
}

/** A `bot.toml` / `project.toml` that waits for trust (`config_trust_list_pending`). */
export interface PendingConfigTrustItem {
  kind: "bot" | "project";
  project_id: ProjectId | null;
  bot_id: BotId | null;
  name: string;
  config_path: string;
  /** The hash of `content`: the decision sends it back. */
  sha256: string;
  previously_trusted: boolean;
  content: string;
  trigger_count: number;
  context_mount_count: number;
  /** Why the content cannot be activated as it is. */
  parse_error: string | null;
}

/** The argument of `config_trust_resolve`. */
export interface ConfigTrustDecision {
  kind: "bot" | "project";
  project_id: ProjectId | null;
  bot_id: BotId | null;
  sha256: string;
  approved: boolean;
  note: string | null;
}

/** Result of `config_trust_resolve`. */
export interface ConfigTrustResolution {
  kind: "bot" | "project";
  project_id: ProjectId | null;
  bot_id: BotId | null;
  approved: boolean;
  sha256: string;
}

/** A workflow step that waits for the user (`workflow_approvals_list`). */
export interface WorkflowApprovalItem {
  session_id: SessionId;
  run_id: string;
  workflow_id: string;
  step_id: string;
  /** The question of the workflow file: show it as text only. */
  prompt: string;
  session_title: string | null;
  bot_id: BotId | null;
  project_id: ProjectId | null;
  waiting_since_ms: number;
}

/** A queued upstream pull request with the sanitized content that Core sends. */
export type UpstreamPrReview = {
  request_id: string;
  package_id: string;
  request: {
    upstream_owner: string;
    upstream_repo: string;
    base_branch: string;
    branch_name: string;
    title: string;
    body: string;
    /** `[path, content]` of each file. */
    files: Array<[string, string]>;
  };
  redactions: Array<{ kind: string; placeholder: string; line: number | null }>;
  created_at_ms: number;
} & (
  | { state: "awaiting_approval" }
  | { state: "submitted"; pr_number: number; pr_url: string }
  | { state: "failed"; error: string }
  | { state: "discarded" }
);

/** How far an access grant reaches. */
export type GrantScope = "once" | "session" | "bot" | "project" | "global";

/** A permission that a Bot has now (`bot_grants_list`). */
export interface AccessGrantView {
  id: string;
  scope: GrantScope;
  /** The session, Bot or Project of the scope; empty for `global`. */
  scope_id: string;
  kind: string;
  /** Written by Bot Swarm. */
  summary: string;
  created_at_ms: number;
}

/**
 * The parts of a Bot's face that the user chose: numbers of a shape, a look and a color of
 * `<BotFace>`.
 */
export interface BotFaceChoice {
  shape: number;
  look: number;
  color: number;
}

/** How the user arranged the crew (`crew_settings_get`). Kept on this computer. */
export interface CrewSettings {
  /** The user's order. A Bot or Project that is not in it comes after the others. */
  bot_order: BotId[];
  project_order: ProjectId[];
  /** A Bot without an entry gets a face drawn from its id. */
  faces: Record<BotId, BotFaceChoice>;
}

/** The newest message of a conversation that has the words of a search. */
export interface MessageHit {
  /** The direct chat; `null`: "Everyone" of `project_id`. */
  session_id: SessionId | null;
  bot_id: BotId | null;
  project_id: ProjectId | null;
  /** The `msg_id` in the history of the conversation. */
  msg_id: string;
  from_user: boolean;
  /** The text around the first word that was found, in one line. */
  snippet: string;
  created_at_ms: number;
}

/** A request for a folder, a network host or an SSH host (`access_requests_pending`). */
export interface AccessRequestView {
  id: string;
  session_id: SessionId;
  bot_id: BotId | null;
  project_id: ProjectId | null;
  /** `bot`, `egress_proxy` or `ssh_agent`. */
  source: string;
  kind: string;
  /** Written by Bot Swarm. */
  summary: string;
  /** The Bot's words, not checked: show them as a marked quote of text. */
  reason: string;
  status: string;
  grant_scope: GrantScope | null;
  /** The scopes the user can choose. None: the request can only be denied. */
  scopes: GrantScope[];
  created_at_ms: number;
  resolved_at_ms: number | null;
}

/** One connected resource (context mount) of a Project (`project_files_mounts`). */
export interface ProjectFileMount {
  mount_id: string;
  /** `local_dir`, `ssh_dir`, `google_drive`, `linear`, or `plugin`. */
  kind: string;
  /** Human-readable display label (folder name, custom label, `Shared Notes`, etc.). */
  label: string;
  /** Secondary detail (path, host, folder id, team). */
  detail: string;
  /** `true` for the Project's writable shared notes mount (`project_context`). */
  writable: boolean;
  /** `true` for remote mounts that require network access (`ssh_dir`, `google_drive`, `linear`). */
  remote: boolean;
  /** Canonical filesystem root for local folder mounts (`null` for notes and remote mounts). */
  root_path: string | null;
}

/** Result of `project_files_mounts`. */
export interface ProjectFilesMountsView {
  project_id: ProjectId;
  mounts: ProjectFileMount[];
  notices: string[];
  pending_config_trust: boolean;
}

/** One folder or file inside a Project resource (`project_files_list`). */
export interface ProjectFileEntry {
  mount_id: string;
  uri: string;
  name: string;
  rel_path: string;
  /** Path or context URI to insert into the chat input. */
  insert_path: string;
  is_dir: boolean;
  size_bytes: number | null;
  modified_ms: number | null;
}

/** Result of `project_files_list`. */
export interface ProjectFilesListView {
  project_id: ProjectId;
  mount_id: string;
  subpath: string;
  items: ProjectFileEntry[];
}

/** How the in-app viewer displays a file. */
export type FileContentKind = "markdown" | "text" | "image" | "binary";

/** Result of `project_files_read` and `project_files_write_note`. */
export interface ProjectFileContentView {
  project_id: ProjectId;
  mount_id: string;
  mount_kind: string;
  mount_label: string;
  uri: string;
  name: string;
  display_path: string;
  insert_path: string;
  writable: boolean;
  mime_type: string;
  content_kind: FileContentKind;
  content: string;
  data_url: string | null;
  size_bytes: number | null;
  total_lines: number;
  truncated: boolean;
}

/** One search hit returned by `project_files_search`. */
export interface ProjectFileSearchHit {
  mount_id: string;
  mount_kind: string;
  mount_label: string;
  uri: string;
  name: string;
  display_path: string;
  insert_path: string;
  snippet: string;
  score: number;
}

/** Result of `project_files_search`. */
export interface ProjectFilesSearchView {
  project_id: ProjectId;
  hits: ProjectFileSearchHit[];
  errors: string[];
  skipped_remote: boolean;
}

/** One recently opened or referenced file (`project_files_recent`). */
export interface RecentFileView {
  project_id: ProjectId;
  mount_id: string;
  mount_kind: string;
  uri: string;
  name: string;
  display_path: string;
  insert_path: string;
  opened_at_ms: number;
}

/** One candidate path that matched a real file inside a Project (`project_files_resolve`). */
export interface ResolvedProjectFile {
  query: string;
  mount_id: string;
  uri: string;
  name: string;
  display_path: string;
  insert_path: string;
  line: number | null;
}

/** A Bot's request for the user to take temporary interactive control of a sandboxed browser tab. */
export interface BrowserTakeoverView {
  request_id: string;
  profile_id: string;
  tab_id: string;
  session_id: SessionId;
  bot_id: BotId | null;
  project_id: ProjectId | null;
  /** The Bot's words, not checked: show them as a marked quote of text. */
  reason: string;
  /** Committed URL of the sandboxed browser tab (Core-verified). */
  url: string;
  status: string;
  created_at_ms: number;
}

/** Result of cancelling or finishing a browser takeover (`browser_takeover_cancel`). */
export interface TakeoverResolution {
  request_id: string;
  status: string;
  current_url: string;
  user_note: string | null;
}

/** Control owner of a running sandboxed browser tab. */
export type BrowserTabControl = "bot" | "user";

/** Summary of one live sandboxed browser tab (`bs://browser-live-state`). */
export interface BrowserLiveTab {
  tab_id: string;
  profile_id: string;
  session_id: SessionId;
  bot_id: BotId | null;
  project_id: ProjectId | null;
  url: string;
  title: string;
  control: BrowserTabControl | string;
  takeover_request_id: string | null;
  takeover_reason: string | null;
  takeover_status: string | null;
  /** `true` when the browser process is suspended (resources freed, session saved on disk). */
  suspended?: boolean;
}

/** Live state of all running sandboxed browser tabs (`bs://browser-live-state`). */
export interface BrowserLiveState {
  tabs: BrowserLiveTab[];
  active_tab_id: string | null;
}

/** One live JPEG render frame emitted by a running sandboxed browser tab (`bs://browser-live-frame`). */
export interface BrowserLiveFrame {
  tab_id: string;
  profile_id: string;
  jpeg_b64: string;
  width: number;
  height: number;
  url: string;
  title: string;
  control: BrowserTabControl | string;
}

/** Initial live browser snapshot returned by `browser_live_state`. */
export interface BrowserLiveSnapshot {
  tabs: BrowserLiveTab[];
  active_tab_id: string | null;
  initial_frame: BrowserLiveFrame | null;
}

/** Payload of `bs://browser-live-expand` asking the main window to expand its browser popup. */
export interface BrowserLiveExpandEvent {
  tab_id: string;
  request_id: string | null;
}

/** Interactive user input forwarded to a user-controlled browser tab (`browser_live_input`). */
export type BrowserTakeoverInput =
  | { kind: "mouse_move"; x: number; y: number }
  | { kind: "mouse_down"; x: number; y: number; button: "left" | "middle" | "right" }
  | { kind: "mouse_up"; x: number; y: number; button: "left" | "middle" | "right" }
  | { kind: "wheel"; x: number; y: number; delta_x: number; delta_y: number }
  | {
      kind: "key_down";
      key: string;
      code: string;
      text: string | null;
      modifiers: number;
    }
  | { kind: "key_up"; key: string; code: string; modifiers: number }
  | { kind: "insert_text"; text: string }
  | { kind: "navigate"; url: string }
  | { kind: "back" }
  | { kind: "forward" }
  | { kind: "reload" };

/** Pointer to a specific file inside a Project (suitable for viewer selection and future tabs). */
export interface SelectedProjectFile {
  mount_id: string;
  uri: string;
  name?: string;
}

/** Secret credential payload passed when approving an MCP create/authorize request. */
export interface SetMcpAuthInput {
  auth_kind?: string | null;
  bearer_token?: string | null;
  api_key?: string | null;
  header_name?: string | null;
  header_prefix?: string | null;
  secret_headers?: Record<string, string>;
  secret_env?: Record<string, string>;
}

/** Pending or resolved Bot request to manage or authorize a managed MCP server. */
export interface McpRequestView {
  request_id: string;
  kind: "create" | "update" | "set_enabled" | "delete" | "revoke_auth" | "authorize" | string;
  session_id: SessionId;
  bot_id: BotId | null;
  project_id: ProjectId | null;
  server_id: string | null;
  server_name: string;
  scope: "global" | "project" | "bot" | string;
  payload: Record<string, unknown>;
  /** The Bot's words, not checked: show them as a marked quote of text. */
  reason: string;
  status: string;
  user_note: string | null;
  created_at_ms: number;
  resolved_at_ms: number | null;
}

/** Result returned when launching an OAuth 2.1 browser flow for an MCP server. */
export interface McpOAuthStartResult {
  server_id: string;
  authorize_url: string;
  redirect_uri: string;
}
