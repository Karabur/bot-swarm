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
 *    results carry every field the SDK requires. The components render the real results.
 *
 * After a host change: `BS_UPDATE_CONTRACT=1 cargo test -p bs-desktop --test ipc_contract`,
 * then `npm test`.
 */
import { beforeEach, describe, expect, it, vi } from "vitest";
import hostCommandsJson from "../contract/host-commands.json";
import responsesJson from "../contract/responses.json";
import {
  BsBotWorkspaceEditor,
  BsCatalogLauncher,
  BsPackageManager,
  BsSessionInspector,
  SkinSdkClient,
  WorldStore,
  registerAllSkinSdkElements,
  setSkinIpcTransport,
} from "../src/index.js";
import type {
  BotListItem,
  BotManifest,
  BotModelOptions,
  BotSaveResult,
  BotWorkspaceFiles,
  CatalogLaunchResult,
  CatalogWithItems,
  ChatHistoryResult,
  ChatMessage,
  ChatSendResult,
  GroupChatPostResult,
  MemoryEntrySummary,
  ModelProvider,
  PackageExportResult,
  PackageRollbackResult,
  PackageSummary,
  PluginSettingsPayload,
  ProjectManifest,
  ProjectManifestView,
  ProjectSaveResult,
  SessionSpawnTaskResult,
  SkinInfo,
  SkinTrustStatus,
  WorktreeDiffResponse,
  WorktreeMergeResponse,
} from "../src/index.js";
import { MockIpcTransport, createSampleSnapshot } from "./mock-ipc.js";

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
  chat_send_message: [{ bot_id: "bot_main", project_id: "proj_a", session_id: "sess_1", body: "hi" }],
  chat_history: [{ bot_id: "bot_main", project_id: "proj_a", session_id: "sess_1", limit: 50 }],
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
  project_detach_bot: [{ project_id: "proj_a", bot_id: "bot_main" }],
  bot_list_all: [],
  plugin_get_settings: [{ plugin_id: "p" }],
  plugin_save_settings: [{ plugin_id: "p", values: {} }],
  skin_set_hit_regions: [{ polygons: [] }],
  skin_window_start_drag: [],
  skin_window_hide: [],
  skin_trust_status: [],
  skin_list_available: [],
  skin_activate: [{ skin_id: "skin-classic-dashboard" }],
  package_list_all: [],
  package_import_zip: [{ filename: "a.zip", bytes_base64: "UEs=" }],
  package_import_git: [{ url: "https://example.com/a.git", git_ref: "main" }],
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
  // Client-side only.
  streaming: "optional",
  failed: "optional",
};
const SKIN_SPEC: Spec<SkinInfo> = {
  id: "required",
  name: "required",
  description: "optional",
  layer: "required",
  active: "required",
  polygon_hit_test: "required",
  trust: "required",
  permissions: "required",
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
  project_detach_bot: {
    spec: {
      project_id: "required",
      project_toml_path: "required",
      sha256: "required",
      pending_config_trust: "required",
      pending_reason: "optional",
    } satisfies Spec<ProjectSaveResult>,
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
  skin_trust_status: {
    spec: {
      active_skin_id: "required",
      active_trust: "required",
      main_window_trust: "required",
      tainted: "required",
      config_saves_need_approval: "required",
      notice: "optional",
    } satisfies Spec<SkinTrustStatus>,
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
    } satisfies Spec<PackageSummary>,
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
};
// `worktree_discard` returns the same type as `worktree_merge`.
RESULT_SPECS.worktree_discard = RESULT_SPECS.worktree_merge;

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

describe("components render the real host results", () => {
  let transport: MockIpcTransport;
  let client: SkinSdkClient;
  let store: WorldStore;
  const fixture = <T>(cmd: string): T => structuredClone(RESPONSES[cmd]) as T;

  beforeEach(() => {
    document.body.innerHTML = "";
    registerAllSkinSdkElements();
    transport = new MockIpcTransport();
    setSkinIpcTransport(transport);
    client = new SkinSdkClient(transport);
    store = new WorldStore(client);
    store.loadSnapshot(createSampleSnapshot());
  });

  it("<bs-session-inspector> shows the diff and the merge / discard results", async () => {
    const diff = fixture<WorktreeDiffResponse>("worktree_get_diff");
    const merged = fixture<WorktreeMergeResponse>("worktree_merge");
    const discarded = fixture<WorktreeMergeResponse>("worktree_discard");
    transport.onInvoke("worktree_get_diff", () => diff);
    transport.onInvoke("worktree_merge", () => merged);
    transport.onInvoke("worktree_discard", () => discarded);
    const inspector = new BsSessionInspector();
    inspector.store = store;
    inspector.client = client;
    inspector.sessionId = "sess_task_1";
    document.body.appendChild(inspector);
    const q = (sel: string) => inspector.shadowRoot?.querySelector<HTMLElement>(sel) ?? null;

    q('[data-action="load-diff"]')?.click();
    await vi.waitFor(() => {
      expect(q('[data-testid="worktree-diff"]')?.textContent).toBe(diff.unified_diff);
    });
    expect(q('[data-testid="worktree-changed-files"]')?.textContent).toContain(
      diff.changed_files[0],
    );

    q('[data-action="merge-worktree"]')?.click();
    q('[data-action="confirm-action"]')?.click();
    await vi.waitFor(() => {
      expect(q('[data-action-result="merge"]')?.textContent).toBe(merged.message);
    });
    expect(q('[data-action-result="merge"]')?.getAttribute("data-ok")).toBe("true");

    q('[data-action="discard-worktree"]')?.click();
    q('[data-action="confirm-action"]')?.click();
    await vi.waitFor(() => {
      expect(q('[data-action-result="discard"]')?.textContent).toBe(discarded.message);
    });
    expect(q('[data-action-result="discard"]')?.getAttribute("data-ok")).toBe("true");
  });

  it("<bs-bot-workspace-editor> loads and saves with the real shapes", async () => {
    const ws = fixture<BotWorkspaceFiles>("bot_read_workspace");
    const saved = fixture<BotSaveResult>("bot_save_workspace");
    transport.onInvoke("bot_read_workspace", () => ws);
    transport.onInvoke("bot_save_workspace", () => saved);
    const editor = new BsBotWorkspaceEditor();
    editor.store = store;
    editor.client = client;
    document.body.appendChild(editor);
    editor.botId = ws.bot_id;
    await vi.waitFor(() => {
      const ta = editor.shadowRoot?.querySelector<HTMLTextAreaElement>(
        '[data-editor-tab="soul"]',
      );
      expect(ta?.value).toBe(ws.soul_md);
    });
    editor.shadowRoot?.querySelector<HTMLButtonElement>('[data-tab="memory"]')?.click();
    expect(editor.shadowRoot?.textContent).toContain(ws.recent_memories[0].file_name);

    await editor.saveWorkspace();
    const call = transport.calls.find((c) => c.cmd === "bot_save_workspace");
    expect(call?.args?.bot_toml).toBe(ws.bot_toml);
    expect(call?.args?.project_id).toBe(ws.project_id);
    expect(editor.shadowRoot?.textContent).toContain(saved.sha256.slice(0, 12));
  });

  it("<bs-package-manager> offers Rollback from has_snapshots and reports the snapshot", async () => {
    const rolled = fixture<PackageRollbackResult>("package_rollback");
    transport.onInvoke("package_list_all", () => fixture("package_list_all"));
    transport.onInvoke("package_rollback", () => rolled);
    const pm = new BsPackageManager();
    pm.store = store;
    pm.client = client;
    document.body.appendChild(pm);
    await pm.loadPackages();
    const btn = pm.shadowRoot?.querySelector<HTMLButtonElement>(
      '[data-action="rollback-package"]',
    );
    expect(btn).toBeTruthy();
    btn?.click();
    await vi.waitFor(() => {
      expect(pm.shadowRoot?.textContent).toContain(rolled.snapshot_id);
    });
  });

  it("<bs-catalog-launcher> lists the host catalogs and shows the launched session", async () => {
    const launched = fixture<CatalogLaunchResult>("catalog_launch");
    transport.onInvoke("catalog_list", () => fixture("catalog_list"));
    transport.onInvoke("catalog_launch", () => launched);
    const launcher = new BsCatalogLauncher();
    launcher.store = store;
    launcher.client = client;
    document.body.appendChild(launcher);
    await launcher.loadCatalogs();
    expect(launcher.shadowRoot?.querySelector('[data-catalog-id="workflows"]')).toBeTruthy();
    const prompt = launcher.shadowRoot?.querySelector<HTMLTextAreaElement>(
      'textarea[data-input="prompt"]',
    );
    if (prompt) {
      prompt.value = "Review the branch";
      prompt.dispatchEvent(new Event("input"));
    }
    await launcher.launch();
    await vi.waitFor(() => {
      expect(launcher.shadowRoot?.textContent).toContain(launched.session_id);
    });
  });
});
