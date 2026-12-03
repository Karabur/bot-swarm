import type {
  BotId,
  BotWorkspaceFiles,
  CatalogListEntry,
  ChatMessage,
  PluginSettingsPayload,
  PowerThrottleEvent,
  ProjectId,
  ProjectManifest,
  PackageExportResult,
  PackageImportOutcome,
  PackageSummary,
  SessionId,
  SkinInfo,
  SkinReloadEvent,
  UpstreamPrRequest,
  UpstreamPrStatus,
  WorldDelta,
  WorldSession,
  WorldSnapshot,
  WorktreeDiffResponse,
  WorktreeMergeResponse,
} from "./types.js";

/** Transport abstraction allowing Tauri IPC in desktop and mocks in tests/previews. */
export interface SkinIpcTransport {
  invoke<T = unknown>(cmd: string, args?: Record<string, unknown>): Promise<T>;
  listen<T = unknown>(
    event: string,
    cb: (payload: T) => void,
  ): Promise<() => void>;
}

interface TauriWindowLike {
  __TAURI__?: {
    core?: {
      invoke?: <T = unknown>(
        cmd: string,
        args?: Record<string, unknown>,
      ) => Promise<T>;
    };
    event?: {
      listen?: <T = unknown>(
        event: string,
        cb: (event: { payload: T }) => void,
      ) => Promise<() => void>;
    };
  };
  __TAURI_INTERNALS__?: {
    invoke?: <T = unknown>(
      cmd: string,
      args?: Record<string, unknown>,
    ) => Promise<T>;
  };
}

let customTransport: SkinIpcTransport | null = null;

/** Overrides the active IPC transport (primarily for unit tests and standalone previews). */
export function setSkinIpcTransport(transport: SkinIpcTransport | null): void {
  customTransport = transport;
}

/** Creates a Tauri v2 backed transport reading `window.__TAURI__` / `window.__TAURI_INTERNALS__`. */
export function createTauriIpcTransport(): SkinIpcTransport {
  return {
    async invoke<T = unknown>(
      cmd: string,
      args?: Record<string, unknown>,
    ): Promise<T> {
      const win = globalThis as unknown as TauriWindowLike;
      const invokeFn =
        win.__TAURI__?.core?.invoke ?? win.__TAURI_INTERNALS__?.invoke;
      if (!invokeFn) {
        throw new Error(
          `SkinIpcTransport: no Tauri invoke handler available for command "${cmd}". Call setSkinIpcTransport() in tests/previews.`,
        );
      }
      return invokeFn<T>(cmd, args);
    },
    async listen<T = unknown>(
      event: string,
      cb: (payload: T) => void,
    ): Promise<() => void> {
      const win = globalThis as unknown as TauriWindowLike;
      const listenFn = win.__TAURI__?.event?.listen;
      if (!listenFn) {
        return () => {};
      }
      return listenFn<T>(event, (ev) => {
        cb(ev.payload);
      });
    },
  };
}

/** Returns the active IPC transport (custom override if set, otherwise Tauri bridge). */
export function getSkinIpcTransport(): SkinIpcTransport {
  return customTransport ?? createTauriIpcTransport();
}

export interface ChatSendMessageArgs {
  bot_id: BotId;
  project_id?: ProjectId | null;
  session_id?: SessionId | null;
  body: string;
}

/**
 * Returned as soon as the chat turn is enqueued. The reply streams afterwards as
 * `session_output_delta` / `session_turn_finished` World deltas (see `WorldStore.getSessionTurns`).
 */
export interface ChatSendResult {
  session_id: SessionId;
  /** Session state at enqueue time (`"queued"`). */
  final_state?: string;
  output_text?: string;
  summary?: string;
  message?: ChatMessage;
  /** Legacy synchronous reply (older hosts only). */
  reply?: ChatMessage | null;
}

export interface GroupChatPostArgs {
  channel_id: string;
  project_id?: ProjectId | null;
  body: string;
  reply_to_msg_id?: string | null;
}

export interface GroupChatPostResult {
  msg_id: string;
  woken_bots: BotId[];
  paused_for_turn_limit: boolean;
  pause_banner?: string | null;
}

export interface SessionSpawnTaskArgs {
  bot_id?: BotId | null;
  project_id?: ProjectId | null;
  origin_session_id?: SessionId | null;
  title: string;
  prompt: string;
  isolate_worktree?: boolean;
  context_refs?: string[];
}

export interface CatalogLaunchArgs {
  catalog_id: string;
  item_id: string;
  params: Record<string, unknown>;
}

export interface CatalogLaunchResult {
  session_id?: SessionId | null;
  workflow_run_id?: string | null;
  status: string;
}

/** Result of saving `bot.toml` / `project.toml`. */
export interface ConfigSaveResult {
  saved?: boolean;
  config_hash?: string;
  sha256?: string;
  /**
   * `true` when the host saved the file but did not trust it: the user must confirm it in the
   * Core approval window before its triggers / context mounts activate (`SEC-S2`).
   */
  pending_config_trust?: boolean;
}

/** User-facing notice for a config save that waits for Core approval. */
export const PENDING_CONFIG_TRUST_NOTICE =
  "Saved. Confirm this change in the Bot Swarm approval window to activate it.";

export interface BotSaveWorkspaceArgs {
  bot_id: BotId;
  soul_md: string;
  agents_md: string;
  bot_toml: string;
}

/**
 * Typed RPC & event client wrapping the Tauri `skin://` IPC contract.
 *
 * Casing convention: every host command takes snake_case argument names (each Rust
 * `#[tauri::command]` carries `rename_all = "snake_case"`), so the keys sent here match the
 * Rust parameter names exactly.
 */
export class SkinSdkClient {
  private readonly overrideTransport?: SkinIpcTransport;

  constructor(transport?: SkinIpcTransport) {
    this.overrideTransport = transport;
  }

  private get transport(): SkinIpcTransport {
    return this.overrideTransport ?? getSkinIpcTransport();
  }

  world_get_snapshot(): Promise<WorldSnapshot> {
    return this.transport.invoke<WorldSnapshot>("world_get_snapshot");
  }

  chat_send_message(args: ChatSendMessageArgs): Promise<ChatSendResult> {
    return this.transport.invoke<ChatSendResult>("chat_send_message", {
      ...args,
    });
  }

  group_chat_post(args: GroupChatPostArgs): Promise<GroupChatPostResult> {
    return this.transport.invoke<GroupChatPostResult>("group_chat_post", {
      ...args,
    });
  }

  session_spawn_task(args: SessionSpawnTaskArgs): Promise<WorldSession> {
    return this.transport.invoke<WorldSession>("session_spawn_task", {
      ...args,
    });
  }

  session_steer(args: {
    session_id: SessionId;
    instruction: string;
  }): Promise<void> {
    return this.transport.invoke<void>("session_steer", args);
  }

  session_cancel(args: { session_id: SessionId }): Promise<void> {
    return this.transport.invoke<void>("session_cancel", args);
  }

  worktree_get_diff(args: {
    session_id: SessionId;
  }): Promise<WorktreeDiffResponse> {
    return this.transport.invoke<WorktreeDiffResponse>(
      "worktree_get_diff",
      args,
    );
  }

  worktree_merge(args: {
    session_id: SessionId;
    discard?: boolean;
  }): Promise<WorktreeMergeResponse> {
    return this.transport.invoke<WorktreeMergeResponse>("worktree_merge", args);
  }

  catalog_list(args?: {
    catalog_id?: string;
    project_id?: ProjectId | null;
  }): Promise<CatalogListEntry[]> {
    return this.transport.invoke<CatalogListEntry[]>(
      "catalog_list",
      args ? { ...args } : undefined,
    );
  }

  catalog_launch(args: CatalogLaunchArgs): Promise<CatalogLaunchResult> {
    return this.transport.invoke<CatalogLaunchResult>("catalog_launch", {
      ...args,
    });
  }

  bot_read_workspace(args: { bot_id: BotId }): Promise<BotWorkspaceFiles> {
    return this.transport.invoke<BotWorkspaceFiles>("bot_read_workspace", args);
  }

  bot_save_workspace(
    args: BotSaveWorkspaceArgs,
  ): Promise<ConfigSaveResult> {
    return this.transport.invoke<ConfigSaveResult>("bot_save_workspace", {
      ...args,
    });
  }

  project_save_manifest(args: {
    manifest: ProjectManifest;
  }): Promise<ConfigSaveResult & { project_id?: ProjectId }> {
    return this.transport.invoke<ConfigSaveResult & { project_id?: ProjectId }>(
      "project_save_manifest",
      args,
    );
  }

  plugin_get_settings(args: {
    plugin_id: string;
  }): Promise<PluginSettingsPayload> {
    return this.transport.invoke<PluginSettingsPayload>(
      "plugin_get_settings",
      args,
    );
  }

  plugin_save_settings(args: {
    plugin_id: string;
    values: Record<string, unknown>;
  }): Promise<{ saved: boolean }> {
    return this.transport.invoke<{ saved: boolean }>(
      "plugin_save_settings",
      args,
    );
  }

  skin_set_hit_regions(args: {
    polygons: Array<Array<[number, number]>>;
  }): Promise<void> {
    return this.transport.invoke<void>("skin_set_hit_regions", args);
  }

  skin_list_available(): Promise<SkinInfo[]> {
    return this.transport.invoke<SkinInfo[]>("skin_list_available");
  }

  skin_activate(args: { skin_id: string }): Promise<void> {
    return this.transport.invoke<void>("skin_activate", args);
  }

  package_list_all(): Promise<PackageSummary[]> {
    return this.transport.invoke<PackageSummary[]>("package_list_all");
  }

  /** Submits a `.zip` package. From a skin this queues a Core approval request (`SEC-U1`). */
  package_import_zip(args: {
    filename: string;
    bytes_base64: string;
  }): Promise<PackageImportOutcome> {
    return this.transport.invoke<PackageImportOutcome>("package_import_zip", args);
  }

  /**
   * Fetches a package from a Git repository at `git_ref` (tag, branch or commit). Every
   * caller gets a Core approval request; nothing is installed before the user approves.
   */
  package_import_git(args: { url: string; git_ref: string }): Promise<PackageImportOutcome> {
    return this.transport.invoke<PackageImportOutcome>("package_import_git", args);
  }

  /** Exports a package as `.zip`. A skin gets the archive as base64 (no `out_path`). */
  package_export_zip(args: { package_id: string }): Promise<PackageExportResult> {
    return this.transport.invoke<PackageExportResult>("package_export_zip", args);
  }

  package_rollback(args: {
    package_id: string;
    snapshot_id?: string;
  }): Promise<{ rolled_back: boolean; snapshot_id?: string }> {
    return this.transport.invoke<{ rolled_back: boolean; snapshot_id?: string }>(
      "package_rollback",
      args,
    );
  }

  package_graduate_override(args: {
    package_id: string;
  }): Promise<{ graduated: boolean; package_id: string }> {
    return this.transport.invoke<{ graduated: boolean; package_id: string }>(
      "package_graduate_override",
      args,
    );
  }

  /**
   * Queues a PR of a local override for the user's approval. Core sanitizes it and opens the
   * trusted approval window; nothing is sent until the user presses *Submit* there.
   */
  package_submit_upstream_pr(
    args: UpstreamPrRequest,
  ): Promise<UpstreamPrStatus> {
    return this.transport.invoke<UpstreamPrStatus>("package_submit_upstream_pr", {
      input: { ...args },
    });
  }

  /** State of a queued PR (no content, no token). */
  package_upstream_pr_status(requestId: string): Promise<UpstreamPrStatus> {
    return this.transport.invoke<UpstreamPrStatus>("package_upstream_pr_status", {
      request_id: requestId,
    });
  }

  /**
   * Asks Core to open (or focus) the trusted "Providers & Sign-in" window.
   *
   * Skins can only open the window: provider status, sign-in flows, and credentials are
   * reachable solely from that Core-owned window, never from skin JavaScript.
   */
  providers_open_window(): Promise<void> {
    return this.transport.invoke<void>("providers_open_window");
  }

  /**
   * Opens the Core-owned Settings window (sandbox deny list, CLI run mode). Skins can only
   * open it: reading and changing its contents is restricted to that trusted window.
   */
  settings_open_window(): Promise<void> {
    return this.transport.invoke<void>("settings_open_window");
  }

  onWorldDelta(cb: (delta: WorldDelta) => void): Promise<() => void> {
    return this.transport.listen<WorldDelta>("bs://world-delta", cb);
  }

  onPowerThrottle(
    cb: (ev: PowerThrottleEvent) => void,
  ): Promise<() => void> {
    return this.transport.listen<PowerThrottleEvent>("bs://power-throttle", cb);
  }

  onSkinReload(cb: (ev: SkinReloadEvent) => void): Promise<() => void> {
    return this.transport.listen<SkinReloadEvent>("bs://skin-reload", cb);
  }
}

let defaultClient: SkinSdkClient | null = null;

/** Returns the shared default `SkinSdkClient` instance. */
export function getDefaultSkinClient(): SkinSdkClient {
  if (!defaultClient) {
    defaultClient = new SkinSdkClient();
  }
  return defaultClient;
}
