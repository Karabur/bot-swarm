/** Semantic World Graph & Mobile Remote Client TypeScript definitions (`bs-proto` snake_case wire format). */

export type SessionKind = "chat" | "task" | "automation";

export type SessionState =
  | "queued"
  | "thinking"
  | "acting"
  | "waiting_input"
  | "waiting_subagents"
  | "completed"
  | "failed"
  | "cancelled";

export type BotState =
  | "idle"
  | "working"
  | "needs_input"
  | "error"
  | "paused"
  | "pending_config_trust";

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
  id: string;
  name: string;
  online: boolean;
  os: string;
  is_local: boolean;
  last_seen_ms?: number | null;
}

export interface WorldProject {
  id: string;
  name: string;
  node_id: string;
  anchor_path?: string | null;
  pending_config_trust: boolean;
}

export interface WorldBot {
  id: string;
  node_id: string;
  project_id?: string | null;
  name: string;
  role?: string | null;
  state: BotState;
  activity: ActivityKind;
  paused: boolean;
}

export interface WorldSession {
  id: string;
  kind: SessionKind;
  node_id: string;
  project_id?: string | null;
  bot_id?: string | null;
  origin_session_id?: string | null;
  title: string;
  state: SessionState;
  activity: ActivityKind;
  worktree_branch?: string | null;
  progress?: number | null;
  complexity?: number | null;
  dag_steps: DagStepView[];
  created_at_ms: number;
  updated_at_ms: number;
}

export interface WorldSubagent {
  id: string;
  session_id: string;
  parent_subagent_id?: string | null;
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
      change_req_id: string;
      target_package_id: string;
      rationale: string;
      bot_id?: string | null;
      session_id?: string | null;
    }
  | {
      type: "approval_resolved";
      change_req_id: string;
      approved: boolean;
      reviewer_note?: string | null;
    }
  | {
      type: "session_output_delta";
      session_id: string;
      turn_id: string;
      channel: "assistant" | "thinking";
      text: string;
      /** `true` for a streamed token delta that continues the previous chunk. */
      continuation?: boolean;
    }
  | {
      type: "session_tool_started";
      session_id: string;
      turn_id: string;
      call_id: string;
      tool_name: string;
      activity_kind: ActivityKind;
      summary: string;
      detail?: string | null;
      started_at_ms: number;
    }
  | {
      type: "session_tool_finished";
      session_id: string;
      turn_id: string;
      call_id: string;
      tool_name: string;
      is_error: boolean;
      output?: string | null;
      finished_at_ms: number;
    }
  | {
      type: "session_turn_finished";
      session_id: string;
      turn_id: string;
      final_state: SessionState;
      output_text: string;
    };

export type VaultLockState = "uninitialized" | "locked" | "unlocked";

export type PeerRole = "peer_node" | "admin_client";

export interface PairedPeerRecord {
  peer_id: string;
  role: PeerRole;
  ed25519_pubkey_hex: string;
  cert_sha256_hex: string;
  last_endpoint?: string | null;
  paired_at_ms: number;
}

export interface RemoteNodeStatus {
  node_id: string;
  vault_state: VaultLockState;
  active_session_count: number;
  paused: boolean;
  pending_approval_count: number;
}

export interface PermissionDelta {
  added_exec: string[];
  removed_exec: string[];
  added_net: string[];
  removed_net: string[];
  added_fs: string[];
  removed_fs: string[];
  /** New items in the ceiling of a sandbox extension, one plain line each. */
  added_sandbox?: string[];
  removed_sandbox?: string[];
  /** Agent sessions that may call a logic plugin's tools (`*`, `bot:<id>`, `project:<id>`). */
  added_agents?: string[];
  removed_agents?: string[];
  /** Bot secrets a logic plugin may lease during a tool call. */
  added_secrets?: string[];
  removed_secrets?: string[];
}

export interface RemotePendingChangeRequest {
  req_id: string;
  target_package_id: string;
  rationale: string;
  diff_text: string;
  permission_delta: PermissionDelta;
  payload_sha256: string;
  created_at_ms: number;
}

export interface RemoteUntrustedConfig {
  config_path: string;
  sha256_hex: string;
  kind: string;
}

export interface RemoteAskpassPrompt {
  prompt_id: string;
  command_summary: string;
  created_at_ms: number;
}

export interface RemotePendingApprovalsBundle {
  node_id: string;
  change_requests: RemotePendingChangeRequest[];
  untrusted_configs: RemoteUntrustedConfig[];
  askpass_prompts: RemoteAskpassPrompt[];
}

export interface HlcTimestamp {
  wall_ms: number;
  logical: number;
  node_id: string;
}

export interface WireGroupMessage {
  msg_id: string;
  channel_id: string;
  project_id?: string | null;
  hlc: HlcTimestamp | string;
  origin_node_id: string;
  sender_kind: string;
  sender_id: string;
  body: string;
  mentions: string[];
  reply_to_msg_id?: string | null;
  created_at_ms: number;
}

export type RemoteSessionControlAction =
  | { kind: "steer"; message: string }
  | { kind: "cancel" }
  | { kind: "merge_worktree" };

export type RemoteLaunchParamFieldType =
  | { kind: "prompt" }
  | { kind: "file_list" }
  | { kind: "context_items" }
  | { kind: "project" }
  | { kind: "bot" }
  | { kind: "select"; options: string[] }
  | { kind: "boolean" }
  | { kind: "text" }
  | { kind: "number" };

export type RemoteLaunchParamField = {
  name: string;
  label: string;
  description?: string | null;
  required?: boolean;
  default?: unknown;
} & RemoteLaunchParamFieldType;

export interface RemoteCatalogItem {
  id: string;
  title: string;
  description?: string | null;
  metadata?: Record<string, unknown>;
  inputs: RemoteLaunchParamField[];
}

export interface RemoteCatalogDescriptor {
  catalog_id: string;
  plugin_id: string;
  title: string;
  icon?: string | null;
  launch_schema: RemoteLaunchParamField[];
}

export interface RemoteCatalogWithItems {
  descriptor: RemoteCatalogDescriptor;
  items: RemoteCatalogItem[];
}

export type MobileTab = "chat" | "tasks" | "approvals" | "nodes";
export type ActiveModal = "pairing" | "catalog" | null;
