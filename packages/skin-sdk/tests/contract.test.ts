/**
 * Contract between the Skin SDK (and the trusted Core pages) and the desktop host's Tauri
 * commands (review-3 section 8 item 8).
 *
 * `contract/host-commands.json` and `contract/responses.json` are generated from the Rust
 * host by `apps/bs-desktop/tests/ipc_contract.rs` (that test fails when they are stale). This
 * file checks the TypeScript side against them:
 *
 * 1. Every `SkinSdkClient` method sends a command the host has, with only argument keys the
 *    host knows and every argument the host requires. The call table below is typed so that it
 *    must list every method and every argument key (optional ones included).
 * 2. Every `invoke("cmd", { ... })` in the trusted pages passes the same check.
 * 3. The SDK's result types declare every field of the real Rust results, and the Rust
 *    results carry every field the SDK requires. The component tests render the real
 *    results (`hostResult()` in `harness.tsx`).
 *
 * After a host change: `BS_UPDATE_CONTRACT=1 cargo test -p bs-desktop --test ipc_contract`,
 * then `npm test`.
 */
import { describe, expect, it } from "vitest";
import hostCommandsJson from "../contract/host-commands.json";
import responsesJson from "../contract/responses.json";
import { SkinSdkClient } from "../src/index.js";
import type {
  AccessGrantView,
  AccessRequestView,
  ApprovalsState,
  BotListItem,
  BotManifest,
  BotModelOptions,
  BotSaveResult,
  BotWorkspaceFiles,
  BrowserLiveFrame,
  BrowserLiveSnapshot,
  BrowserLiveState,
  BrowserLiveTab,
  BrowserTakeoverView,
  CatalogLaunchResult,
  CatalogWithItems,
  ChatAttachmentData,
  ChatCommandResult,
  ChatCommandSpec,
  ChatHistoryResult,
  ChatListItem,
  ChatMessage,
  ChatSendResult,
  CrewSettings,
  GroupChatPostResult,
  MemoryEntrySummary,
  MessageHit,
  ModelProvider,
  PackageChangeItem,
  PackageExportResult,
  PackageReview,
  PackageRollbackResult,
  PackageSummary,
  PendingConfigTrustItem,
  PermissionDelta,
  PluginSettingsPayload,
  ProjectDeleteResult,
  ProjectFileContentView,
  ProjectFileEntry,
  ProjectFileMount,
  ProjectFileSearchHit,
  ProjectFilesListView,
  ProjectFilesMountsView,
  ProjectFilesSearchView,
  ProjectManifest,
  ProjectManifestView,
  ProjectSaveResult,
  RecentFileView,
  ResolvedProjectFile,
  SelfUpdateRequest,
  SelfUpdateView,
  SessionSpawnTaskResult,
  SkinInfo,
  TakeoverResolution,
  UpstreamPrReview,
  WaitingApproval,
  WorkflowApprovalItem,
  WorktreeDiffResponse,
  WorktreeMergeResponse,
} from "../src/index.js";
import { MockIpcTransport } from "./mock-ipc.js";

interface HostArg {
  type: string;
  optional: boolean;
}
interface HostCommand {
  file: string;
  args: Record<string, HostArg>;
  returns: string;
}
const HOST = (hostCommandsJson as unknown as { commands: Record<string, HostCommand> }).commands;
const RESPONSES = (responsesJson as unknown as { responses: Record<string, unknown> }).responses;

/** Checks one invoke call against the host signature; returns problems as text. */
function checkCall(where: string, cmd: string, keys: string[] | null): string[] {
  const host = HOST[cmd];
  if (!host) return [`${where}: host has no command \`${cmd}\``];
  const problems: string[] = [];
  const sent = new Set(keys ?? []);
  for (const key of sent) {
    if (!(key in host.args)) {
      const known = Object.keys(host.args).join(", ") || "none";
      problems.push(`${where}: \`${cmd}\` has no argument \`${key}\` (host takes: ${known})`);
    }
  }
  if (keys !== null) {
    for (const [name, arg] of Object.entries(host.args)) {
      if (!arg.optional && !sent.has(name)) {
        problems.push(`${where}: \`${cmd}\` requires \`${name}\` (${arg.type}) but it is not sent`);
      }
    }
  }
  return problems;
}

// ---------------------------------------------------------------------------------------------
// 1. SDK calls
// ---------------------------------------------------------------------------------------------

type AsyncMethodNames<T> = {
  [K in keyof T]: T[K] extends (...args: never[]) => Promise<unknown> ? K : never;
}[keyof T];
/** Request/response methods (`on*` methods subscribe to events). */
type RpcMethod = Exclude<AsyncMethodNames<SkinSdkClient>, `on${string}`>;
/** Each object argument with every key required, so the table must name optional keys too. */
type FullArgs<P> = { [I in keyof P]: P[I] extends object ? Required<NonNullable<P[I]>> : P[I] };

const SAMPLE_MANIFEST: BotManifest = {
  id: "bot_main",
  name: "Main",
  role: null,
  harness: "claude",
  max_concurrent_sessions: 2,
  triggers: [],
  allowed_secrets: [],
};

/** One call per SDK method, with every argument key the SDK can send. */
const SDK_CALLS: { [M in RpcMethod]: FullArgs<Parameters<SkinSdkClient[M]>> } = {
  world_get_snapshot: [],
  chat_send_message: [
    {
      bot_id: "bot_main",
      project_id: "proj_a",
      session_id: "sess_1",
      body: "see [image 1]",
      attachments: [{ mime: "image/png", bytes_base64: "iVBORw0KGgo=", name: "a.png", label: "image 1" }],
    },
  ],
  chat_attachment_get: [{ session_id: "sess_1", attachment_id: "att_01jz0000000000000000000000" }],
  chat_image_get: [{ path: "/tmp/chart.png", project_id: "proj_a", session_id: "sess_1" }],
  open_external_url: [{ url: "https://example.com/docs" }],
  chat_history: [{ bot_id: "bot_main", project_id: "proj_a", session_id: "sess_1", limit: 50 }],
  chat_list: [{ bot_id: "bot_main", project_id: "proj_a", all_projects: true }],
  chat_finish: [{ session_id: "sess_1" }],
  chat_resume: [{ session_id: "sess_1" }],
  chat_rename: [{ session_id: "sess_1", title: "Tax" }],
  crew_settings_get: [],
  crew_set_order: [{ bots: ["bot_main"], projects: ["proj_a"] }],
  crew_set_face: [{ bot_id: "bot_main", face: { shape: 1, look: 2, color: 3 } }],
  crew_search_messages: [{ query: "tax" }],
  default_workdir: [],
  chat_commands_list: [
    { bot_id: "bot_main", project_id: "proj_a", session_id: "sess_1", context: "direct" },
  ],
  chat_command_run: [
    { name: "new", args: "", bot_id: "bot_main", project_id: "proj_a", session_id: "sess_1" },
  ],
  group_chat_history: [{ channel_id: "workspace", project_id: "proj_a", limit: 50 }],
  group_chat_post: [
    { channel_id: "workspace", project_id: "proj_a", body: "hi", reply_to_msg_id: "msg_0" },
  ],
  session_spawn_task: [
    {
      origin_session_id: "sess_1",
      bot_id: "bot_main",
      project_id: "proj_a",
      title: "Task",
      distilled_brief: "Do it",
      context_refs: [],
      isolate_worktree: true,
      workflow_id: "wf",
    },
  ],
  session_steer: [{ session_id: "sess_1", instruction: "focus" }],
  session_cancel: [{ session_id: "sess_1" }],
  worktree_get_diff: [{ session_id: "sess_1" }],
  worktree_merge: [{ session_id: "sess_1", cleanup: true }],
  worktree_discard: [{ session_id: "sess_1" }],
  catalog_list: [],
  catalog_launch: [
    { catalog_id: "workflows", item_id: "wf", project_id: "proj_a", bot_id: "bot_main", params: {} },
  ],
  bot_read_workspace: [{ bot_id: "bot_main", project_id: "proj_a" }],
  bot_save_workspace: [
    {
      bot_id: "bot_main",
      project_id: "proj_a",
      soul_md: "",
      agents_md: "",
      bot_toml: 'name = "Main"',
      manifest: SAMPLE_MANIFEST,
    },
  ],
  bot_memory_forget: [{ bot_id: "bot_main", file_name: "1-style.md" }],
  bot_grants_list: [{ bot_id: "bot_main" }],
  bot_grant_take_back: [{ bot_id: "bot_main", grant_id: "grant_1" }],
  bot_model_options: [{ bot_id: "bot_main", project_id: "proj_a" }],
  bot_set_model: [
    {
      bot_id: "bot_main",
      project_id: "proj_a",
      provider: "claude",
      model: "claude-fable-5-2",
      effort: "high",
    },
  ],
  project_save_manifest: [
    {
      manifest: { project_id: "proj_a", name: "A", bots: ["bot_main"], context: [] },
      repo_path: "/tmp/a",
    },
  ],
  project_read_manifest: [{ project_id: "proj_a" }],
  project_attach_bot: [{ project_id: "proj_a", bot_id: "bot_main" }],
  project_set_icon: [{ project_id: "proj_a", icon: "rocket" }],
  project_detach_bot: [{ project_id: "proj_a", bot_id: "bot_main" }],
  project_delete: [{ project_id: "proj_a" }],
  project_files_mounts: [{ project_id: "proj_a" }],
  project_files_list: [{ project_id: "proj_a", mount_id: "local_dir", subpath: "docs" }],
  project_files_read: [
    {
      project_id: "proj_a",
      mount_id: "local_dir",
      uri: "local://local_dir/docs/architecture.md",
      display_name: "architecture.md",
      record_recent: true,
    },
  ],
  project_files_search: [
    {
      project_id: "proj_a",
      query: "architecture",
      mount_id: "local_dir",
      include_remote: false,
      limit: 20,
    },
  ],
  project_files_recent: [{ project_id: "proj_a", limit: 10 }],
  project_files_record_recent: [
    {
      project_id: "proj_a",
      mount_id: "local_dir",
      uri: "local://local_dir/docs/architecture.md",
      name: "architecture.md",
      display_path: "docs/architecture.md",
      insert_path: "/tmp/a/docs/architecture.md",
      mount_kind: "local_dir",
    },
  ],
  project_files_write_note: [
    {
      project_id: "proj_a",
      relative_path: "specs/overview.md",
      content: "# Overview\n",
    },
  ],
  project_files_resolve: [
    {
      project_id: "proj_a",
      paths: ["docs/architecture.md:12"],
    },
  ],
  bot_list_all: [],
  plugin_get_settings: [{ plugin_id: "p" }],
  plugin_save_settings: [{ plugin_id: "p", values: {} }],
  skin_set_hit_regions: [{ polygons: [] }],
  skin_window_start_drag: [],
  skin_window_hide: [],
  skin_list_available: [],
  skin_activate: [{ skin_id: "skin-classic-dashboard" }],
  ui_state_get: [],
  ui_state_set: [{ entries: { "bs-dash-sides": { left: 256, leftOpen: true, right: 320 } }, remove: ["old-key"] }],
  package_list_all: [],
  package_import_zip: [{ filename: "a.zip", bytes_base64: "UEs=" }],
  package_import_git: [{ url: "https://example.com/a.git", git_ref: "main" }],
  package_review: [{ package_id: "p" }],
  package_export_zip: [{ package_id: "p" }],
  package_rollback: [{ package_id: "p" }],
  package_graduate_override: [{ package_id: "p" }],
  package_submit_upstream_pr: [
    {
      package_id: "p",
      upstream_owner: "o",
      upstream_repo: "r",
      base_branch: "main",
      branch_name: "b",
      title: "t",
      body: "b",
    },
  ],
  package_upstream_pr_status: ["req_1"],
  providers_open_window: [],
  settings_open_window: [],
  approvals_state: [],
  self_update_list: [],
  self_update_resolve: [{ request_id: "sup_1", approved: true, note: null }],
  approval_list_pending: [],
  approval_resolve: [{ req_id: "chg_1", approved: false, note: "no" }],
  config_trust_list_pending: [],
  config_trust_resolve: [
    { kind: "bot", project_id: null, bot_id: "bot_main", sha256: "ab", approved: true, note: null },
  ],
  workflow_approvals_list: [],
  workflow_approval_resolve: [{ session_id: "sess_1", step_id: "deploy", approved: true }],
  upstream_prs_pending: [],
  upstream_pr_resolve: [{ request_id: "upr_1", submit: false }],
  access_requests_pending: [],
  access_resolve: [{ request_id: "acc_1", approve: true, scope: "session" }],
  browser_takeovers_pending: [],
  browser_takeover_open: [{ request_id: "bto_1" }],
  browser_takeover_cancel: [{ request_id: "bto_1" }],
  browser_live_state: [],
  browser_live_take_control: [{ tab_id: "tab_1" }],
  browser_live_release_control: [{ tab_id: "tab_1", cancelled: false, user_note: "done" }],
  browser_live_input: [{ tab_id: "tab_1", input: { kind: "reload" } }],
  browser_live_resume: [{ tab_id: "tab_1" }],
  browser_live_stop: [{ profile_id: "prof_bot_bot_main" }],
  mcp_requests_pending: [],
  mcp_request_resolve: [
    { request_id: "mcpreq_1", approve: true, auth: null, user_note: null },
  ],
  mcp_request_start_oauth: [{ request_id: "mcpreq_1" }],
};

describe("Skin SDK ↔ host IPC contract", () => {
  it("lists every SkinSdkClient method in the call table", () => {
    const methods = Object.getOwnPropertyNames(SkinSdkClient.prototype).filter(
      (name) =>
        name !== "constructor" &&
        !name.startsWith("on") &&
        typeof Object.getOwnPropertyDescriptor(SkinSdkClient.prototype, name)?.value ===
          "function",
    );
    expect(methods.sort()).toEqual(Object.keys(SDK_CALLS).sort());
  });

  it("sends only host commands, with known argument keys and every required argument", async () => {
    const transport = new MockIpcTransport();
    const client = new SkinSdkClient(transport);
    const problems: string[] = [];
    for (const [method, args] of Object.entries(SDK_CALLS)) {
      const before = transport.calls.length;
      const fn = (client as unknown as Record<string, (...a: unknown[]) => Promise<unknown>>)[
        method
      ];
      await fn.call(client, ...(args as unknown[]));
      const call = transport.calls[before];
      if (!call) {
        problems.push(`SkinSdkClient.${method}: sent nothing`);
        continue;
      }
      problems.push(
        ...checkCall(`SkinSdkClient.${method}`, call.cmd, Object.keys(call.args ?? {})),
      );
    }
    expect(problems).toEqual([]);
  });
});

// ---------------------------------------------------------------------------------------------
// 2. Trusted pages
// ---------------------------------------------------------------------------------------------

/** Top-level keys of an object literal's source (`{ a, b: 1, "c": x }`), or null if unknown. */
function objectLiteralKeys(src: string): string[] | null {
  const inner = src.trim().slice(1, -1);
  const parts: string[] = [];
  let depth = 0;
  let cur = "";
  let quote: string | null = null;
  for (const ch of inner) {
    if (quote) {
      if (ch === quote) quote = null;
    } else if (ch === '"' || ch === "'" || ch === "`") {
      quote = ch;
    } else if ("{[(".includes(ch)) {
      depth += 1;
    } else if ("}])".includes(ch)) {
      depth -= 1;
    } else if (ch === "," && depth === 0) {
      parts.push(cur);
      cur = "";
      continue;
    }
    cur += ch;
  }
  parts.push(cur);
  const keys: string[] = [];
  for (const part of parts.map((p) => p.trim()).filter(Boolean)) {
    if (part.startsWith("...")) return null;
    const m = /^["']?([A-Za-z_$][\w$]*)["']?\s*(?::|$)/.exec(part);
    if (!m) return null;
    keys.push(m[1]);
  }
  return keys;
}

/** `invoke("cmd")` / `invoke("cmd", { ... })` calls in a page's source. */
function pageInvokes(source: string): Array<{ cmd: string; keys: string[] | null; line: number }> {
  const out: Array<{ cmd: string; keys: string[] | null; line: number }> = [];
  const re = /\binvoke\(\s*["']([a-z0-9_]+)["']\s*(\)|,)/g;
  for (let m = re.exec(source); m; m = re.exec(source)) {
    const line = source.slice(0, m.index).split("\n").length;
    if (m[2] === ")") {
      out.push({ cmd: m[1], keys: [], line });
      continue;
    }
    let i = re.lastIndex;
    while (/\s/.test(source[i] ?? "")) i += 1;
    if (source[i] !== "{") {
      out.push({ cmd: m[1], keys: null, line }); // a variable: keys unknown
      continue;
    }
    let depth = 0;
    let end = i;
    for (; end < source.length; end += 1) {
      if (source[end] === "{") depth += 1;
      if (source[end] === "}") {
        depth -= 1;
        if (depth === 0) break;
      }
    }
    out.push({ cmd: m[1], keys: objectLiteralKeys(source.slice(i, end + 1)), line });
  }
  return out;
}

describe("trusted pages ↔ host IPC contract", () => {
  it("parses invoke() calls", () => {
    expect(
      pageInvokes('await invoke("a_b", {\n x_y: 1, z, "q": f({ a: 1 }) });\ninvoke("c")'),
    ).toEqual([
      { cmd: "a_b", keys: ["x_y", "z", "q"], line: 1 },
      { cmd: "c", keys: [], line: 3 },
    ]);
  });

  it("every invoke() in apps/bs-desktop/trusted-assets matches a host command", async () => {
    const fsSpec = "node:" + "fs";
    const pathSpec = "node:" + "path";
    const fs = (await import(/* @vite-ignore */ fsSpec)) as {
      readFileSync(path: string, enc: string): string;
      readdirSync(path: string): string[];
    };
    const path = (await import(/* @vite-ignore */ pathSpec)) as {
      resolve(...parts: string[]): string;
    };
    const cwd = (globalThis as unknown as { process: { cwd(): string } }).process.cwd();
    const dir = path.resolve(cwd, "apps/bs-desktop/trusted-assets");
    const pages = fs.readdirSync(dir).filter((f) => f.endsWith(".html"));
    expect(pages.length).toBeGreaterThan(0);
    const problems: string[] = [];
    let calls = 0;
    for (const page of pages) {
      const source = fs.readFileSync(path.resolve(dir, page), "utf8");
      for (const call of pageInvokes(source)) {
        calls += 1;
        problems.push(...checkCall(`${page}:${call.line}`, call.cmd, call.keys));
      }
    }
    expect(calls).toBeGreaterThan(20);
    expect(problems).toEqual([]);
  });
});

// ---------------------------------------------------------------------------------------------
// 3. Results
// ---------------------------------------------------------------------------------------------

/** Every key of `T`, marked as the SDK type declares it. TypeScript rejects missing or extra keys. */
type Spec<T> = {
  // eslint-disable-next-line @typescript-eslint/no-empty-object-type
  [K in keyof Required<T>]: {} extends Pick<T, K> ? "optional" : "required";
};
type AnySpec = Record<string, "optional" | "required">;

const MEMORY_SPEC: Spec<MemoryEntrySummary> = {
  file_name: "required",
  content: "required",
  modified_ms: "optional",
};
const MANIFEST_SPEC: Spec<BotManifest> = {
  id: "optional",
  name: "required",
  role: "optional",
  harness: "required",
  max_concurrent_sessions: "required",
  triggers: "required",
  allowed_secrets: "required",
  model: "optional",
  effort: "optional",
  coordinator: "optional",
};
const MODEL_OPTIONS_SPEC: Spec<BotModelOptions> = {
  bot_id: "required",
  project_id: "optional",
  provider: "required",
  model: "optional",
  effort: "optional",
  pending_config_trust: "required",
  pending_reason: "optional",
  providers: "required",
};
const MODEL_PROVIDER_SPEC: Spec<ModelProvider> = {
  id: "required",
  label: "required",
  installed: "required",
  custom_models: "required",
  models: "required",
};
const CHAT_MESSAGE_SPEC: Spec<ChatMessage> = {
  msg_id: "required",
  sender_kind: "required",
  sender_id: "required",
  sender_name: "optional",
  body: "required",
  created_at_ms: "required",
  mentions: "optional",
  task_callback: "optional",
  attachments: "optional",
  source: "optional",
  source_label: "optional",
  // Client-side only.
  streaming: "optional",
  tool_calls: "optional",
  failed: "optional",
};
const SKIN_SPEC: Spec<SkinInfo> = {
  id: "required",
  name: "required",
  description: "optional",
  layer: "required",
  active: "required",
  polygon_hit_test: "required",
  permissions: "required",
  trusted: "required",
};
const REVIEW_SPEC: Spec<PackageReview> = {
  verdict: "required",
  summary: "required",
  findings: "required",
  model: "required",
  reviewed_at_ms: "required",
};

/**
 * The SDK result type of each command that has a Rust fixture. `many` means the result is an
 * array (the spec applies to its items); `nested` checks object fields one level down.
 */
const RESULT_SPECS: Record<
  string,
  { spec: AnySpec; many?: boolean; nested?: Record<string, { spec: AnySpec; many?: boolean }> }
> = {
  chat_send_message: {
    spec: {
      session_id: "required",
      final_state: "optional",
      output_text: "optional",
      summary: "optional",
      message: "optional",
      reply: "optional",
    } satisfies Spec<ChatSendResult>,
  },
  chat_history: {
    spec: { session_id: "required", messages: "required" } satisfies Spec<ChatHistoryResult>,
    nested: { messages: { spec: CHAT_MESSAGE_SPEC, many: true } },
  },
  group_chat_history: { many: true, spec: CHAT_MESSAGE_SPEC },
  chat_commands_list: {
    many: true,
    spec: {
      name: "required",
      description: "required",
      args_hint: "optional",
      badge: "optional",
      takes_args: "required",
    } satisfies Spec<ChatCommandSpec>,
  },
  chat_command_run: {
    spec: {
      kind: "required",
      session_id: "required",
      reused: "optional",
    } satisfies Spec<ChatCommandResult>,
  },
  chat_list: {
    many: true,
    spec: {
      session_id: "required",
      project_id: "optional",
      title: "required",
      last_text: "optional",
      last_from_user: "optional",
      created_at_ms: "required",
      updated_at_ms: "required",
      finished_at_ms: "optional",
    } satisfies Spec<ChatListItem>,
  },
  crew_settings_get: {
    spec: { bot_order: "required", project_order: "required", faces: "required" } satisfies Spec<CrewSettings>,
  },
  crew_search_messages: {
    many: true,
    spec: {
      session_id: "required",
      bot_id: "required",
      project_id: "required",
      msg_id: "required",
      from_user: "required",
      snippet: "required",
      created_at_ms: "required",
    } satisfies Spec<MessageHit>,
  },
  bot_grants_list: {
    many: true,
    spec: {
      id: "required",
      scope: "required",
      scope_id: "required",
      kind: "required",
      summary: "required",
      created_at_ms: "required",
    } satisfies Spec<AccessGrantView>,
  },
  chat_attachment_get: {
    spec: { mime: "required", data_url: "required", size: "required" } satisfies Spec<ChatAttachmentData>,
  },
  chat_image_get: {
    spec: { mime: "required", data_url: "required", size: "required" } satisfies Spec<ChatAttachmentData>,
  },
  group_chat_post: {
    spec: {
      msg_id: "required",
      woken_bots: "required",
      woken_sessions: "required",
      paused_for_turn_limit: "required",
      pause_banner: "optional",
      consecutive_bot_turns: "required",
    } satisfies Spec<GroupChatPostResult>,
  },
  session_spawn_task: {
    spec: { session_id: "required" } satisfies Spec<SessionSpawnTaskResult>,
  },
  worktree_get_diff: {
    spec: {
      changed_files: "required",
      porcelain_status: "required",
      unified_diff: "required",
    } satisfies Spec<WorktreeDiffResponse>,
  },
  worktree_merge: {
    spec: {
      session_id: "required",
      outcome: "required",
      commit_sha: "optional",
      conflicting_files: "required",
      worktree_removed: "required",
      message: "required",
    } satisfies Spec<WorktreeMergeResponse>,
  },
  catalog_list: {
    many: true,
    spec: {
      descriptor: "required",
      items: "required",
      load_errors: "required",
    } satisfies Spec<CatalogWithItems>,
  },
  catalog_launch: {
    spec: {
      session_id: "required",
      status: "required",
      workflow_id: "optional",
    } satisfies Spec<CatalogLaunchResult>,
  },
  bot_read_workspace: {
    spec: {
      bot_id: "required",
      project_id: "optional",
      workspace_path: "required",
      manifest: "required",
      bot_toml: "required",
      soul_md: "required",
      agents_md: "required",
      recent_memories: "required",
    } satisfies Spec<BotWorkspaceFiles>,
    nested: {
      recent_memories: { spec: MEMORY_SPEC, many: true },
      manifest: { spec: MANIFEST_SPEC },
    },
  },
  bot_model_options: {
    spec: MODEL_OPTIONS_SPEC,
    nested: { providers: { spec: MODEL_PROVIDER_SPEC, many: true } },
  },
  bot_set_model: {
    spec: MODEL_OPTIONS_SPEC,
    nested: { providers: { spec: MODEL_PROVIDER_SPEC, many: true } },
  },
  bot_save_workspace: {
    spec: {
      bot_id: "required",
      workspace_path: "required",
      sha256: "required",
      pending_config_trust: "required",
      pending_reason: "optional",
    } satisfies Spec<BotSaveResult>,
  },
  project_save_manifest: {
    spec: {
      project_id: "required",
      project_toml_path: "required",
      sha256: "required",
      pending_config_trust: "required",
      pending_reason: "optional",
    } satisfies Spec<ProjectSaveResult>,
  },
  project_attach_bot: {
    spec: {
      project_id: "required",
      project_toml_path: "required",
      sha256: "required",
      pending_config_trust: "required",
      pending_reason: "optional",
    } satisfies Spec<ProjectSaveResult>,
  },
  project_set_icon: {
    spec: {
      project_id: "required",
      project_toml_path: "required",
      sha256: "required",
      pending_config_trust: "required",
      pending_reason: "optional",
    } satisfies Spec<ProjectSaveResult>,
  },
  project_detach_bot: {
    spec: {
      project_id: "required",
      project_toml_path: "required",
      sha256: "required",
      pending_config_trust: "required",
      pending_reason: "optional",
    } satisfies Spec<ProjectSaveResult>,
  },
  project_delete: {
    spec: {
      project_id: "required",
      name: "required",
      cancelled_sessions: "required",
      deleted_sessions: "required",
      workspace_removed: "required",
    } satisfies Spec<ProjectDeleteResult>,
  },
  bot_list_all: {
    many: true,
    spec: {
      bot_id: "required",
      name: "required",
      role: "optional",
      scope_project_id: "required",
      project_ids: "required",
      workspace_path: "required",
      pending_config_trust: "required",
      paused: "required",
    } satisfies Spec<BotListItem>,
  },
  project_read_manifest: {
    spec: {
      project_id: "required",
      repo_path: "required",
      manifest: "required",
      project_toml_path: "required",
      pending_config_trust: "required",
    } satisfies Spec<ProjectManifestView>,
    nested: {
      manifest: {
        spec: {
          project_id: "required",
          name: "required",
          icon: "optional",
          bots: "optional",
          context: "required",
        } satisfies Spec<ProjectManifest>,
      },
    },
  },
  plugin_get_settings: {
    spec: {
      plugin_id: "required",
      schema: "required",
      values: "required",
    } satisfies Spec<PluginSettingsPayload>,
  },
  skin_list_available: { many: true, spec: SKIN_SPEC },
  skin_activate: { spec: SKIN_SPEC },
  approvals_state: {
    spec: { waiting: "required" } satisfies Spec<ApprovalsState>,
    nested: {
      waiting: {
        many: true,
        spec: {
          key: "required",
          kind: "required",
          bot_id: "required",
          project_id: "required",
        } satisfies Spec<WaitingApproval>,
      },
    },
  },
  self_update_list: {
    many: true,
    spec: {
      request: "required",
      diff: "required",
      diff_truncated: "required",
      log_tail: "required",
    } satisfies Spec<SelfUpdateView>,
    nested: {
      request: {
        spec: {
          id: "required",
          created_at_ms: "required",
          updated_at_ms: "required",
          status: "required",
          summary: "required",
          session_id: "required",
          origin_session_id: "required",
          bot_id: "required",
          project_id: "required",
          repo_root: "required",
          branch: "required",
          commit: "required",
          base_build_id: "required",
          base_commit: "required",
          build_id: "required",
          commits: "required",
          reverts: "required",
          files: "required",
          flags: "required",
          warnings: "required",
          build_seconds: "required",
          message: "required",
        } satisfies Spec<SelfUpdateRequest>,
      },
    },
  },
  approval_list_pending: {
    many: true,
    spec: {
      req_id: "required",
      target_package_id: "required",
      rationale: "required",
      diff_text: "required",
      permission_delta: "required",
      requires_touchid: "required",
      bot_id: "required",
      session_id: "required",
      created_at_ms: "required",
    } satisfies Spec<PackageChangeItem>,
    nested: {
      permission_delta: {
        spec: {
          added_exec: "required",
          removed_exec: "required",
          added_net: "required",
          removed_net: "required",
          added_fs: "required",
          removed_fs: "required",
          added_sandbox: "optional",
          removed_sandbox: "optional",
          added_agents: "optional",
          removed_agents: "optional",
          added_secrets: "optional",
          removed_secrets: "optional",
        } satisfies Spec<PermissionDelta>,
      },
    },
  },
  config_trust_list_pending: {
    many: true,
    spec: {
      kind: "required",
      project_id: "required",
      bot_id: "required",
      name: "required",
      config_path: "required",
      sha256: "required",
      previously_trusted: "required",
      content: "required",
      trigger_count: "required",
      context_mount_count: "required",
      parse_error: "required",
    } satisfies Spec<PendingConfigTrustItem>,
  },
  workflow_approvals_list: {
    many: true,
    spec: {
      session_id: "required",
      run_id: "required",
      workflow_id: "required",
      step_id: "required",
      prompt: "required",
      session_title: "required",
      bot_id: "required",
      project_id: "required",
      waiting_since_ms: "required",
    } satisfies Spec<WorkflowApprovalItem>,
  },
  upstream_prs_pending: {
    many: true,
    spec: {
      request_id: "required",
      package_id: "required",
      request: "required",
      redactions: "required",
      created_at_ms: "required",
      state: "required",
    },
    nested: {
      request: {
        spec: {
          upstream_owner: "required",
          upstream_repo: "required",
          base_branch: "required",
          branch_name: "required",
          title: "required",
          body: "required",
          files: "required",
        } satisfies Spec<UpstreamPrReview["request"]>,
      },
    },
  },
  access_requests_pending: {
    many: true,
    spec: {
      id: "required",
      session_id: "required",
      bot_id: "required",
      project_id: "required",
      source: "required",
      kind: "required",
      summary: "required",
      reason: "required",
      status: "required",
      grant_scope: "required",
      scopes: "required",
      created_at_ms: "required",
      resolved_at_ms: "required",
    } satisfies Spec<AccessRequestView>,
  },
  browser_takeovers_pending: {
    many: true,
    spec: {
      request_id: "required",
      profile_id: "required",
      tab_id: "required",
      session_id: "required",
      bot_id: "required",
      project_id: "required",
      reason: "required",
      url: "required",
      status: "required",
      created_at_ms: "required",
    } satisfies Spec<BrowserTakeoverView>,
  },
  browser_takeover_open: {
    spec: {
      request_id: "required",
      profile_id: "required",
      tab_id: "required",
      session_id: "required",
      bot_id: "required",
      project_id: "required",
      reason: "required",
      url: "required",
      status: "required",
      created_at_ms: "required",
    } satisfies Spec<BrowserTakeoverView>,
  },
  browser_takeover_cancel: {
    spec: {
      request_id: "required",
      status: "required",
      current_url: "required",
      user_note: "required",
    } satisfies Spec<TakeoverResolution>,
  },
  browser_live_state: {
    spec: {
      tabs: "required",
      active_tab_id: "required",
      initial_frame: "required",
    } satisfies Spec<BrowserLiveSnapshot>,
    nested: {
      tabs: {
        many: true,
        spec: {
          tab_id: "required",
          profile_id: "required",
          session_id: "required",
          bot_id: "required",
          project_id: "required",
          url: "required",
          title: "required",
          control: "required",
          takeover_request_id: "required",
          takeover_reason: "required",
          takeover_status: "required",
          suspended: "optional",
        } satisfies Spec<BrowserLiveTab>,
      },
      initial_frame: {
        spec: {
          tab_id: "required",
          profile_id: "required",
          jpeg_b64: "required",
          width: "required",
          height: "required",
          url: "required",
          title: "required",
          control: "required",
        } satisfies Spec<BrowserLiveFrame>,
      },
    },
  },
  browser_live_take_control: {
    spec: {
      tab_id: "required",
      profile_id: "required",
      session_id: "required",
      bot_id: "required",
      project_id: "required",
      url: "required",
      title: "required",
      control: "required",
      takeover_request_id: "required",
      takeover_reason: "required",
      takeover_status: "required",
      suspended: "optional",
    } satisfies Spec<BrowserLiveTab>,
  },
  browser_live_release_control: {
    spec: {
      tabs: "required",
      active_tab_id: "required",
    } satisfies Spec<BrowserLiveState>,
  },
  browser_live_resume: {
    spec: {
      tabs: "required",
      active_tab_id: "required",
    } satisfies Spec<BrowserLiveState>,
  },
  browser_live_stop: {
    spec: {
      tabs: "required",
      active_tab_id: "required",
    } satisfies Spec<BrowserLiveState>,
  },
  package_list_all: {
    many: true,
    spec: {
      id: "required",
      name: "optional",
      kind: "required",
      version: "required",
      layer: "required",
      upgrade_status: "required",
      has_snapshots: "required",
      trusted: "required",
      review: "optional",
    } satisfies Spec<PackageSummary>,
  },
  package_review: { spec: REVIEW_SPEC },
  // A union: every variant's fields, `outcome` in each.
  package_import_zip: {
    many: true,
    spec: {
      outcome: "required",
      errors: "optional",
      package_id: "optional",
      version: "optional",
      kind: "optional",
      replaced: "optional",
      permission_delta: "optional",
      review: "optional",
    },
  },
  package_rollback: {
    spec: {
      package_id: "required",
      snapshot_id: "required",
      restored_at_ms: "required",
    } satisfies Spec<PackageRollbackResult>,
  },
  package_export_zip: {
    spec: {
      package_id: "required",
      version: "required",
      layer: "required",
      out_path: "optional",
      bytes_base64: "optional",
      size_bytes: "required",
    } satisfies Spec<PackageExportResult>,
  },
  project_files_mounts: {
    spec: {
      project_id: "required",
      mounts: "required",
      notices: "required",
      pending_config_trust: "required",
    } satisfies Spec<ProjectFilesMountsView>,
    nested: {
      mounts: {
        many: true,
        spec: {
          mount_id: "required",
          kind: "required",
          label: "required",
          detail: "required",
          writable: "required",
          remote: "required",
          root_path: "required",
        } satisfies Spec<ProjectFileMount>,
      },
    },
  },
  project_files_list: {
    spec: {
      project_id: "required",
      mount_id: "required",
      subpath: "required",
      items: "required",
    } satisfies Spec<ProjectFilesListView>,
    nested: {
      items: {
        many: true,
        spec: {
          mount_id: "required",
          uri: "required",
          name: "required",
          rel_path: "required",
          insert_path: "required",
          is_dir: "required",
          size_bytes: "required",
          modified_ms: "required",
        } satisfies Spec<ProjectFileEntry>,
      },
    },
  },
  project_files_read: {
    spec: {
      project_id: "required",
      mount_id: "required",
      mount_kind: "required",
      mount_label: "required",
      uri: "required",
      name: "required",
      display_path: "required",
      insert_path: "required",
      writable: "required",
      mime_type: "required",
      content_kind: "required",
      content: "required",
      data_url: "required",
      size_bytes: "required",
      total_lines: "required",
      truncated: "required",
    } satisfies Spec<ProjectFileContentView>,
  },
  project_files_search: {
    spec: {
      project_id: "required",
      hits: "required",
      errors: "required",
      skipped_remote: "required",
    } satisfies Spec<ProjectFilesSearchView>,
    nested: {
      hits: {
        many: true,
        spec: {
          mount_id: "required",
          mount_kind: "required",
          mount_label: "required",
          uri: "required",
          name: "required",
          display_path: "required",
          insert_path: "required",
          snippet: "required",
          score: "required",
        } satisfies Spec<ProjectFileSearchHit>,
      },
    },
  },
  project_files_recent: {
    many: true,
    spec: {
      project_id: "required",
      mount_id: "required",
      mount_kind: "required",
      uri: "required",
      name: "required",
      display_path: "required",
      insert_path: "required",
      opened_at_ms: "required",
    } satisfies Spec<RecentFileView>,
  },
  project_files_resolve: {
    many: true,
    spec: {
      query: "required",
      mount_id: "required",
      uri: "required",
      name: "required",
      display_path: "required",
      insert_path: "required",
      line: "required",
    } satisfies Spec<ResolvedProjectFile>,
  },
};
// `worktree_discard` returns the same type as `worktree_merge`.
RESULT_SPECS.worktree_discard = RESULT_SPECS.worktree_merge;
RESULT_SPECS.project_files_write_note = RESULT_SPECS.project_files_read;

function checkShape(where: string, value: unknown, spec: AnySpec): string[] {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    return [`${where}: expected an object, got ${JSON.stringify(value)}`];
  }
  const problems: string[] = [];
  for (const key of Object.keys(value)) {
    if (!(key in spec)) problems.push(`${where}: host sends \`${key}\`, the SDK type lacks it`);
  }
  for (const [key, mark] of Object.entries(spec)) {
    if (mark === "required" && !(key in value)) {
      problems.push(`${where}: SDK type requires \`${key}\`, the host does not send it`);
    }
  }
  return problems;
}

describe("host results ↔ SDK result types", () => {
  it("has an SDK result spec for every Rust fixture, and the shapes match", () => {
    const problems: string[] = [];
    for (const [cmd, value] of Object.entries(RESPONSES)) {
      const entry = RESULT_SPECS[cmd];
      if (!entry) {
        problems.push(`${cmd}: no SDK result spec in contract.test.ts`);
        continue;
      }
      const items = entry.many ? (value as unknown[]) : [value];
      if (entry.many && (!Array.isArray(value) || value.length === 0)) {
        problems.push(`${cmd}: fixture must be a non-empty array`);
        continue;
      }
      for (const item of items) {
        problems.push(...checkShape(cmd, item, entry.spec));
        for (const [field, sub] of Object.entries(entry.nested ?? {})) {
          const inner = (item as Record<string, unknown>)[field];
          const innerItems = sub.many ? (inner as unknown[]) : [inner];
          for (const innerItem of innerItems ?? []) {
            problems.push(...checkShape(`${cmd}.${field}`, innerItem, sub.spec));
          }
        }
      }
    }
    expect(problems).toEqual([]);
  });
});
