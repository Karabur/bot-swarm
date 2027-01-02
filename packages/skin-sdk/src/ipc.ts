import type {
  AccessGrantView,
  AccessRequestView,
  ApprovalsState,
  BotId,
  BrowserLiveExpandEvent,
  BrowserLiveFrame,
  BrowserLiveSnapshot,
  BrowserLiveState,
  BrowserLiveTab,
  BrowserTakeoverInput,
  BrowserTakeoverView,
  ConfigTrustDecision,
  ConfigTrustResolution,
  GrantScope,
  McpOAuthStartResult,
  McpRequestView,
  PackageChangeItem,
  PackageChangeResolution,
  PendingConfigTrustItem,
  SelfUpdateResolution,
  SelfUpdateView,
  SetMcpAuthInput,
  TakeoverResolution,
  UpstreamPrReview,
  WorkflowApprovalItem,
  BotListItem,
  BotFaceChoice,
  BotManifest,
  BotModelOptions,
  BotWorkspaceFiles,
  CatalogWithItems,
  ChatMessage,
  CrewSettings,
  MessageHit,
  PluginSettingsPayload,
  PowerThrottleEvent,
  ProjectFileContentView,
  ProjectFilesListView,
  ProjectFilesMountsView,
  ProjectFilesSearchView,
  ProjectId,
  ReasoningEffort,
  RecentFileView,
  ResolvedProjectFile,
  ProjectManifest,
  PackageExportResult,
  PackageImportOutcome,
  PackageReview,
  PackageRollbackResult,
  PackageSummary,
  SessionId,
  SkinInfo,
  SkinReloadEvent,
  UpstreamPrRequest,
  UpstreamPrStatus,
  WorldDelta,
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

/** One image sent with `chat_send_message`: bytes only, never a path. */
export interface ChatAttachmentUpload {
  /** `image/png`, `image/jpeg`, `image/gif` or `image/webp`; the host checks the bytes. */
  mime: string;
  /** The file, standard base64 (at most 10 MiB decoded). */
  bytes_base64: string;
  /** The original file name. */
  name?: string | null;
  /** How the text refers to it, without brackets (`image 1`). */
  label?: string | null;
}

export interface ChatSendMessageArgs {
  bot_id: BotId;
  project_id?: ProjectId | null;
  session_id?: SessionId | null;
  /** The text; it may be empty when `attachments` has images. */
  body: string;
  /** Images attached to the message: at most 8, each at most 10 MiB. */
  attachments?: ChatAttachmentUpload[] | null;
}

/** Arguments of `chat_attachment_get`. */
export interface ChatAttachmentGetArgs {
  /** The direct chat session of the message. */
  session_id: SessionId;
  /** The attachment's `id` from `chat_history`. */
  attachment_id: string;
}

/** Arguments of `chat_image_get`. */
export interface ChatImageGetArgs {
  /** Local file path, `file://` URL, `~/…`, or path relative to the Project / default workdir. */
  path: string;
  /** Active Project id, used to resolve relative paths against Project mounts/repo. */
  project_id?: ProjectId | null;
  /** Active session id, used to resolve session-scoped images (e.g. browser screenshots). */
  session_id?: SessionId | null;
}

/** Result of `chat_attachment_get`. */
export interface ChatAttachmentData {
  mime: string;
  /** `data:<mime>;base64,…`, ready for an `<img src>`. */
  data_url: string;
  size: number;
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

/**
 * Arguments of `chat_history`. With `session_id` the host reads that session (it must belong
 * to `bot_id` / `project_id`); without it, the Bot's latest direct chat in that Project.
 */
export interface ChatHistoryArgs {
  bot_id?: BotId | null;
  project_id?: ProjectId | null;
  session_id?: SessionId | null;
  /** Newest messages to return (host default 200). */
  limit?: number | null;
}

/** Result of `chat_history`: stored messages, oldest first. */
export interface ChatHistoryResult {
  /** The chat session the messages come from; `null` when the Bot has no direct chat yet. */
  session_id: SessionId | null;
  messages: ChatMessage[];
}

/** Where a chat pane runs slash commands: a Bot's direct chat or a group chat. */
export type ChatCommandContext = "direct" | "group";

/** Arguments of `chat_commands_list`. */
export interface ChatCommandsListArgs {
  bot_id?: BotId | null;
  project_id?: ProjectId | null;
  session_id?: SessionId | null;
  context: ChatCommandContext;
}

/** One slash command, as the `/` popup lists it (host `ChatCommandSpec`). */
export interface ChatCommandSpec {
  /** The name without the slash (`new`). */
  name: string;
  /** One line for the popup; the tooltip shows all of it. */
  description: string;
  /** What to type after the name (`<title>`), when the command takes arguments. */
  args_hint?: string | null;
  /** A short label for where the command comes from (a plugin's name). */
  badge?: string | null;
  /** `true` when the command reads text after its name. */
  takes_args: boolean;
}

/** Arguments of `chat_command_run`. */
export interface ChatCommandRunArgs {
  /** The command name, without the slash. */
  name: string;
  /** The text after the name. */
  args?: string | null;
  bot_id?: BotId | null;
  project_id?: ProjectId | null;
  /** The session the pane shows. */
  session_id?: SessionId | null;
}

/** What a slash command did (host `ChatCommandResult`), for the pane to act on. */
export type ChatCommandResult = {
  /** `/new`: open chat `session_id`, a new chat of the Bot. The Bot's other chats go on. */
  kind: "new_session";
  session_id: SessionId;
  /** `true` when it is the Bot's blank chat (nothing was said in it yet). */
  reused?: boolean;
};

/** Arguments of `chat_list`. */
export interface ChatListArgs {
  bot_id: BotId;
  /** The Project; `null` lists the Bot's chats outside any Project. */
  project_id?: ProjectId | null;
  /** `true`: the Bot's chats in every Project and outside any; `project_id` is ignored. */
  all_projects?: boolean | null;
}

/** One direct chat of a Bot (host `ChatListItem`). */
export interface ChatListItem {
  session_id: SessionId;
  /** The Project of the chat; `null` for a chat outside any Project. */
  project_id?: ProjectId | null;
  /**
   * The title the user gave it (`chat_rename`), else the first user message, shortened to one
   * line; `New chat` until there is one.
   */
  title: string;
  /** The start of the last message, in one line of plain text. */
  last_text?: string | null;
  /** The user wrote the last message. */
  last_from_user?: boolean;
  created_at_ms: number;
  /** Last activity (a turn started or ended, the chat was finished or resumed). */
  updated_at_ms: number;
  /**
   * When the user finished the chat (`chat_finish`); `null` while it is active. A finished
   * chat keeps its history but takes no message until `chat_resume`.
   */
  finished_at_ms?: number | null;
}

export interface GroupChatHistoryArgs {
  channel_id: string;
  project_id?: ProjectId | null;
  /** Newest messages to return (host default 200). */
  limit?: number | null;
}

export interface GroupChatPostResult {
  msg_id: string;
  woken_bots: BotId[];
  /** `chat` sessions that received a turn for the woken Bots. */
  woken_sessions: SessionId[];
  paused_for_turn_limit: boolean;
  pause_banner?: string | null;
  consecutive_bot_turns: number;
}

/**
 * With `origin_session_id`, the task branches off that chat session and inherits its Bot and
 * Project; without it, the task starts for `bot_id` / `project_id`.
 */
export interface SessionSpawnTaskArgs {
  origin_session_id?: SessionId | null;
  bot_id?: BotId | null;
  project_id?: ProjectId | null;
  title: string;
  /** The task brief the agent receives as its prompt. */
  distilled_brief: string;
  context_refs?: string[];
  isolate_worktree?: boolean;
  workflow_id?: string | null;
}

export interface SessionSpawnTaskResult {
  session_id: SessionId;
}

export interface CatalogLaunchArgs {
  catalog_id: string;
  item_id: string;
  project_id?: ProjectId | null;
  bot_id?: BotId | null;
  params?: Record<string, unknown>;
}

export interface CatalogLaunchResult {
  /** The task or workflow session that was started. */
  session_id: SessionId;
  /** Session state at launch (`"queued"`). */
  status: string;
  /** Set when the launch started a workflow run. */
  workflow_id?: string | null;
}

/** Fields shared by the results of saving `bot.toml` / a Project. */
export interface ConfigSaveResult {
  /** Canonical SHA-256 of the saved file. */
  sha256: string;
  /**
   * `true` when the host saved the file but did not trust it: the user must confirm it in
   * Core's approval panel before its triggers / context mounts activate (`SEC-S2`).
   */
  pending_config_trust: boolean;
  /** Why the save waits for approval: the caller is not part of Bot Swarm's own UI. */
  pending_reason?: string | null;
}

/** The notice for a config save result, with the reason when the host gave one. */
export function pendingConfigTrustNotice(res: { pending_reason?: string | null }): string {
  return res.pending_reason
    ? `${PENDING_CONFIG_TRUST_NOTICE} ${res.pending_reason}`
    : PENDING_CONFIG_TRUST_NOTICE;
}

/** Result of `bot_save_workspace`. */
export interface BotSaveResult extends ConfigSaveResult {
  bot_id: BotId;
  workspace_path: string;
}

/** Result of `project_save_manifest`. */
export interface ProjectSaveResult extends ConfigSaveResult {
  project_id: ProjectId;
  project_toml_path: string;
}

/** Result of `project_delete`. */
export interface ProjectDeleteResult {
  project_id: ProjectId;
  name: string;
  cancelled_sessions: number;
  deleted_sessions: number;
  workspace_removed: boolean;
}

/** Result of `project_read_manifest` (`null` when the host does not know the Project). */
export interface ProjectManifestView {
  project_id: ProjectId;
  /** The repository the Project is anchored in; `null` for a cloud Project. */
  repo_path: string | null;
  manifest: ProjectManifest;
  project_toml_path: string;
  /** The file on disk waits for user trust. */
  pending_config_trust: boolean;
}

/** User-facing notice for a config save that waits for Core approval. */
export const PENDING_CONFIG_TRUST_NOTICE =
  "Saved. The change waits for your approval: open a chat of this Bot or Project to approve it.";

/** Saves a Bot workspace. Send the manifest as raw `bot_toml` text or as a parsed `manifest`. */
export interface BotSaveWorkspaceArgs {
  bot_id: BotId;
  project_id?: ProjectId | null;
  soul_md: string;
  agents_md: string;
  bot_toml?: string;
  manifest?: BotManifest;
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

  /** Stored transcript of a Bot's direct chat (survives restarts). */
  chat_history(args: ChatHistoryArgs): Promise<ChatHistoryResult> {
    return this.transport.invoke<ChatHistoryResult>("chat_history", { ...args });
  }

  /** The direct chats of a Bot in a Project (or in all of them), newest activity first. */
  chat_list(args: ChatListArgs): Promise<ChatListItem[]> {
    return this.transport.invoke<ChatListItem[]>("chat_list", { ...args });
  }

  /**
   * Finishes a direct chat: it is listed as finished and takes no message until
   * `chat_resume`. A running reply goes on.
   */
  chat_finish(args: { session_id: SessionId }): Promise<void> {
    return this.transport.invoke<void>("chat_finish", { ...args });
  }

  /** Resumes a finished direct chat: it takes messages again and becomes the Bot's newest. */
  chat_resume(args: { session_id: SessionId }): Promise<void> {
    return this.transport.invoke<void>("chat_resume", { ...args });
  }

  /** Gives a direct chat another title. An empty one brings back the automatic title. */
  chat_rename(args: { session_id: SessionId; title: string }): Promise<void> {
    return this.transport.invoke<void>("chat_rename", { ...args });
  }

  /** The user's order of the Bots and Projects, and the faces the user chose. */
  crew_settings_get(): Promise<CrewSettings> {
    return this.transport.invoke<CrewSettings>("crew_settings_get");
  }

  /** Stores the order of the Bots, of the Projects, or both. Use `WorldStore.setOrder`. */
  crew_set_order(args: { bots?: BotId[]; projects?: ProjectId[] }): Promise<CrewSettings> {
    return this.transport.invoke<CrewSettings>("crew_set_order", { ...args });
  }

  /** Stores the face of a Bot; `null` brings back the drawn one. Use `WorldStore.setFace`. */
  crew_set_face(args: { bot_id: BotId; face: BotFaceChoice | null }): Promise<CrewSettings> {
    return this.transport.invoke<CrewSettings>("crew_set_face", { ...args });
  }

  /**
   * The conversations that have a message with every word of `query`, newest first, each with
   * its newest such message.
   */
  crew_search_messages(args: { query: string }): Promise<MessageHit[]> {
    return this.transport.invoke<MessageHit[]>("crew_search_messages", { ...args });
  }

  /** The default working folder, where a chat without a Project runs: its absolute path. */
  default_workdir(): Promise<string> {
    return this.transport.invoke<string>("default_workdir");
  }

  /** An image attached to a message of a direct chat session, as a `data:` URL. */
  chat_attachment_get(args: ChatAttachmentGetArgs): Promise<ChatAttachmentData> {
    return this.transport.invoke<ChatAttachmentData>("chat_attachment_get", { ...args });
  }

  /** A local image file referenced in a chat message, returned as a `data:` URL. */
  chat_image_get(args: ChatImageGetArgs): Promise<ChatAttachmentData> {
    return this.transport.invoke<ChatAttachmentData>("chat_image_get", { ...args });
  }

  /** Opens an external `http://`, `https://`, or `mailto:` link in the OS default browser. */
  open_external_url(args: { url: string }): Promise<void> {
    return this.transport.invoke<void>("open_external_url", { ...args });
  }

  /** The slash commands of a chat (`/new`, …). A group chat has none yet. */
  chat_commands_list(args: ChatCommandsListArgs): Promise<ChatCommandSpec[]> {
    return this.transport.invoke<ChatCommandSpec[]>("chat_commands_list", { ...args });
  }

  /** Runs a slash command in a Bot's direct chat; the message is not sent to the Bot. */
  chat_command_run(args: ChatCommandRunArgs): Promise<ChatCommandResult> {
    return this.transport.invoke<ChatCommandResult>("chat_command_run", { ...args });
  }

  /** Stored messages of a group chat channel, including the woken Bots' answers. */
  group_chat_history(args: GroupChatHistoryArgs): Promise<ChatMessage[]> {
    return this.transport.invoke<ChatMessage[]>("group_chat_history", { ...args });
  }

  session_spawn_task(args: SessionSpawnTaskArgs): Promise<SessionSpawnTaskResult> {
    return this.transport.invoke<SessionSpawnTaskResult>("session_spawn_task", {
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

  /**
   * Merges the task branch into the repository `HEAD`. Check `outcome`: a conflict or an empty
   * branch is a normal result, not an error. `cleanup` removes the worktree after a clean merge.
   */
  worktree_merge(args: {
    session_id: SessionId;
    cleanup?: boolean;
  }): Promise<WorktreeMergeResponse> {
    return this.transport.invoke<WorktreeMergeResponse>("worktree_merge", args);
  }

  /**
   * Throws a finished task's work away: deletes its worktree (uncommitted changes included)
   * and its branch, and merges nothing. The host refuses while the task still runs.
   */
  worktree_discard(args: { session_id: SessionId }): Promise<WorktreeMergeResponse> {
    return this.transport.invoke<WorktreeMergeResponse>("worktree_discard", args);
  }

  /** Every catalog with its items (host `CatalogWithItems`: `descriptor`, `items`, `load_errors`). */
  catalog_list(): Promise<CatalogWithItems[]> {
    return this.transport.invoke<CatalogWithItems[]>("catalog_list");
  }

  catalog_launch(args: CatalogLaunchArgs): Promise<CatalogLaunchResult> {
    return this.transport.invoke<CatalogLaunchResult>("catalog_launch", {
      ...args,
    });
  }

  bot_read_workspace(args: {
    bot_id: BotId;
    project_id?: ProjectId | null;
  }): Promise<BotWorkspaceFiles> {
    return this.transport.invoke<BotWorkspaceFiles>("bot_read_workspace", args);
  }

  bot_save_workspace(args: BotSaveWorkspaceArgs): Promise<BotSaveResult> {
    return this.transport.invoke<BotSaveResult>("bot_save_workspace", {
      ...args,
    });
  }

  /** Deletes one entry of a Bot's memory for good. Main skin window only. */
  bot_memory_forget(args: { bot_id: BotId; file_name: string }): Promise<void> {
    return this.transport.invoke<void>("bot_memory_forget", { ...args });
  }

  /** What a Bot may do now, newest first. Main skin window only. */
  bot_grants_list(args: { bot_id: BotId }): Promise<AccessGrantView[]> {
    return this.transport.invoke<AccessGrantView[]>("bot_grants_list", { ...args });
  }

  /**
   * Takes back a permission of the Bot itself or of one of its sessions. One of a Project or of
   * every Bot is refused: Settings removes it. Main skin window only.
   */
  bot_grant_take_back(args: { bot_id: BotId; grant_id: string }): Promise<boolean> {
    return this.transport.invoke<boolean>("bot_grant_take_back", { ...args });
  }

  /** What a Bot runs (provider, model, reasoning level) and what it can run. */
  bot_model_options(args: {
    bot_id: BotId;
    project_id?: ProjectId | null;
  }): Promise<BotModelOptions> {
    return this.transport.invoke<BotModelOptions>("bot_model_options", args);
  }

  /**
   * Sets the provider, model and reasoning level of a Bot. `model: null` and `effort: null`
   * mean the provider's own default. The change is a `bot.toml` save. It is refused while the
   * file waits for the user's approval.
   */
  bot_set_model(args: {
    bot_id: BotId;
    project_id?: ProjectId | null;
    provider: string;
    model?: string | null;
    effort?: ReasoningEffort | null;
  }): Promise<BotModelOptions> {
    return this.transport.invoke<BotModelOptions>("bot_set_model", args);
  }

  /**
   * A Project as stored (context from `project.toml`; name, icon and Bots from
   * `project.settings.toml`) and its repo path, for editors to start from.
   */
  project_read_manifest(args: { project_id: ProjectId }): Promise<ProjectManifestView | null> {
    return this.transport.invoke<ProjectManifestView | null>("project_read_manifest", args);
  }

  /**
   * Saves a Project. The name, icon and Bots go to `project.settings.toml` and apply at once.
   * The context goes to the protected `project.toml`, which is written (and may wait for
   * approval) only when the context changes. Without `repo_path` the host keeps the Project
   * where it is (a repo-anchored Project stays in its repo).
   */
  project_save_manifest(args: {
    manifest: ProjectManifest;
    repo_path?: string | null;
  }): Promise<ProjectSaveResult> {
    return this.transport.invoke<ProjectSaveResult>("project_save_manifest", args);
  }

  /**
   * Attaches a global Bot to a Project (adds it to `project.settings.toml` `bots`). Applies at
   * once, with no approval.
   */
  project_attach_bot(args: { project_id: ProjectId; bot_id: BotId }): Promise<ProjectSaveResult> {
    return this.transport.invoke<ProjectSaveResult>("project_attach_bot", args);
  }

  /**
   * Sets the Lucide icon of a Project (a kebab-case name such as `rocket`); `null` or `""`
   * removes it. Saved in `project.settings.toml`; applies at once, with no approval.
   */
  project_set_icon(args: { project_id: ProjectId; icon: string | null }): Promise<ProjectSaveResult> {
    return this.transport.invoke<ProjectSaveResult>("project_set_icon", args);
  }

  /**
   * Detaches a Bot from a Project (`project.settings.toml`; applies at once). The Bot and its
   * other Projects stay.
   */
  project_detach_bot(args: { project_id: ProjectId; bot_id: BotId }): Promise<ProjectSaveResult> {
    return this.transport.invoke<ProjectSaveResult>("project_detach_bot", args);
  }

  /**
   * Deletes a Project and its Bot Swarm state (chats, tasks, recent files). Global Bots and
   * user repositories / mounted local folders on disk are never deleted.
   */
  project_delete(args: { project_id: ProjectId }): Promise<ProjectDeleteResult> {
    return this.transport.invoke<ProjectDeleteResult>("project_delete", args);
  }

  /** Lists all connected resources (mounts) of a Project for the in-app file navigator. */
  project_files_mounts(args: { project_id: ProjectId }): Promise<ProjectFilesMountsView> {
    return this.transport.invoke<ProjectFilesMountsView>("project_files_mounts", args);
  }

  /** Lists folders and files under `subpath` (or root) of a Project resource mount. */
  project_files_list(args: {
    project_id: ProjectId;
    mount_id: string;
    subpath?: string | null;
  }): Promise<ProjectFilesListView> {
    return this.transport.invoke<ProjectFilesListView>("project_files_list", { ...args });
  }

  /** Reads a file for the in-app viewer and optionally records it in recent files. */
  project_files_read(args: {
    project_id: ProjectId;
    mount_id: string;
    uri: string;
    display_name?: string | null;
    record_recent?: boolean | null;
  }): Promise<ProjectFileContentView> {
    return this.transport.invoke<ProjectFileContentView>("project_files_read", { ...args });
  }

  /** Searches across a Project's connected resources (`include_remote: false` searches local mounts only). */
  project_files_search(args: {
    project_id: ProjectId;
    query: string;
    mount_id?: string | null;
    include_remote?: boolean | null;
    limit?: number | null;
  }): Promise<ProjectFilesSearchView> {
    return this.transport.invoke<ProjectFilesSearchView>("project_files_search", { ...args });
  }

  /** Lists recently opened or referenced files (for one Project, or globally when `project_id` is omitted). */
  project_files_recent(args?: {
    project_id?: ProjectId | null;
    limit?: number | null;
  }): Promise<RecentFileView[]> {
    return this.transport.invoke<RecentFileView[]>("project_files_recent", { ...(args ?? {}) });
  }

  /** Records a file in recent files (for example when inserting its path into chat). */
  project_files_record_recent(args: {
    project_id: ProjectId;
    mount_id: string;
    uri: string;
    name: string;
    display_path: string;
    insert_path: string;
    mount_kind: string;
  }): Promise<void> {
    return this.transport.invoke<void>("project_files_record_recent", { ...args });
  }

  /** Creates or updates a Markdown note in the Project's writable Shared Notes mount. */
  project_files_write_note(args: {
    project_id: ProjectId;
    relative_path: string;
    content: string;
  }): Promise<ProjectFileContentView> {
    return this.transport.invoke<ProjectFileContentView>("project_files_write_note", { ...args });
  }

  /**
   * Resolves candidate file paths against real files inside a Project's trusted local mounts.
   * Only paths matching an existing file in the Project are returned.
   */
  project_files_resolve(args: {
    project_id: ProjectId;
    paths: string[];
  }): Promise<ResolvedProjectFile[]> {
    return this.transport.invoke<ResolvedProjectFile[]>("project_files_resolve", { ...args });
  }

  /** Every Bot of the host, whatever Projects it is attached to. */
  bot_list_all(): Promise<BotListItem[]> {
    return this.transport.invoke<BotListItem[]>("bot_list_all");
  }

  plugin_get_settings(args: {
    plugin_id: string;
  }): Promise<PluginSettingsPayload> {
    return this.transport.invoke<PluginSettingsPayload>(
      "plugin_get_settings",
      args,
    );
  }

  /** Saves plugin settings. Only keys the package declares are accepted. */
  plugin_save_settings(args: {
    plugin_id: string;
    values: Record<string, unknown>;
  }): Promise<void> {
    return this.transport.invoke<void>("plugin_save_settings", args);
  }

  skin_set_hit_regions(args: {
    polygons: Array<Array<[number, number]>>;
  }): Promise<void> {
    return this.transport.invoke<void>("skin_set_hit_regions", args);
  }

  /**
   * Starts a native drag of this skin's window. Call it from a `mousedown` on a drag handle:
   * frameless skins have no title bar to move them by.
   */
  skin_window_start_drag(): Promise<void> {
    return this.transport.invoke<void>("skin_window_start_drag");
  }

  /** Hides this skin's window. The tray's *Show Bot Swarm* and the Dock icon bring it back. */
  skin_window_hide(): Promise<void> {
    return this.transport.invoke<void>("skin_window_hide");
  }

  skin_list_available(): Promise<SkinInfo[]> {
    return this.transport.invoke<SkinInfo[]>("skin_list_available");
  }

  skin_activate(args: { skin_id: string }): Promise<SkinInfo> {
    return this.transport.invoke<SkinInfo>("skin_activate", args);
  }

  /** Stored skin UI state entries from Core (`<home>/ui-state.json`). */
  ui_state_get(): Promise<Record<string, unknown>> {
    return this.transport.invoke<Record<string, unknown>>("ui_state_get");
  }

  /** Merges UI state entries into Core and removes any keys listed in `remove`. */
  ui_state_set(args: {
    entries: Record<string, unknown>;
    remove?: string[] | null;
  }): Promise<void> {
    return this.transport.invoke<void>("ui_state_set", { ...args });
  }

  package_list_all(): Promise<PackageSummary[]> {
    return this.transport.invoke<PackageSummary[]>("package_list_all");
  }

  /**
   * Imports a `.zip` package. Core verifies it and runs the security review; the package is
   * installed only when the review passes.
   */
  package_import_zip(args: {
    filename: string;
    bytes_base64: string;
  }): Promise<PackageImportOutcome> {
    return this.transport.invoke<PackageImportOutcome>("package_import_zip", args);
  }

  /**
   * Fetches a package from a Git repository at `git_ref` (tag, branch or commit), then
   * verifies and reviews it like `package_import_zip`.
   */
  package_import_git(args: { url: string; git_ref: string }): Promise<PackageImportOutcome> {
    return this.transport.invoke<PackageImportOutcome>("package_import_git", args);
  }

  /**
   * Runs the Core security review of an installed package again, for its current files. A
   * passing review lets the package run; a failed one stops it.
   */
  package_review(args: { package_id: string }): Promise<PackageReview> {
    return this.transport.invoke<PackageReview>("package_review", args);
  }

  /** Exports a package as `.zip`. A skin gets the archive as base64 (no `out_path`). */
  package_export_zip(args: { package_id: string }): Promise<PackageExportResult> {
    return this.transport.invoke<PackageExportResult>("package_export_zip", args);
  }

  /**
   * Restores the package's latest snapshot. Fails when it has none (`has_snapshots`). Only
   * Bot Swarm's own UI (Core windows and the active skin) may call it.
   */
  package_rollback(args: { package_id: string }): Promise<PackageRollbackResult> {
    return this.transport.invoke<PackageRollbackResult>("package_rollback", args);
  }

  /** Removes a local override (Bot Swarm's own UI only). */
  package_graduate_override(args: { package_id: string }): Promise<void> {
    return this.transport.invoke<void>("package_graduate_override", args);
  }

  /**
   * Queues a PR of a local override for the user's approval. Core sanitizes it and shows it
   * in the approval panel of the Packages view; nothing is sent until the user presses
   * *Submit* there.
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
   * Asks Core to open (or focus) the trusted Settings window on its "Providers & Sign-in" page.
   *
   * Skins can only open the page: provider status, sign-in flows, and credentials are
   * reachable solely from that Core-owned window, never from skin JavaScript.
   */
  providers_open_window(): Promise<void> {
    return this.transport.invoke<void>("providers_open_window");
  }

  /**
   * Opens the Core-owned Settings window. Its sidebar has every settings page: Providers &
   * Sign-in, Access & Security, Sandbox, SSH Keys and the Audit Log. An open window stays on the
   * page it shows. Skins can only open it: reading and changing its contents is restricted to
   * that trusted window.
   */
  settings_open_window(): Promise<void> {
    return this.transport.invoke<void>("settings_open_window");
  }

  /** What waits for the user's decision (key, kind and owner), for badges and the panel. */
  approvals_state(): Promise<ApprovalsState> {
    return this.transport.invoke<ApprovalsState>("approvals_state");
  }

  /** Fires when the waiting approvals change. */
  onApprovals(cb: (state: ApprovalsState) => void): Promise<() => void> {
    return this.transport.listen<ApprovalsState>("bs://approvals", cb);
  }

  // The approval calls. Core accepts them only from the main skin window, which runs trusted
  // code (a built-in or a reviewed skin). Core re-checks each decision itself: the exact
  // reviewed bytes, a stale hash, and Touch ID for a sensitive approval. Use `<ApprovalPanel>`.

  /** Self-updates that wait for the user. */
  self_update_list(): Promise<SelfUpdateView[]> {
    return this.transport.invoke<SelfUpdateView[]>("self_update_list");
  }

  /** Rejects a self-update, or installs it and restarts Bot Swarm. */
  self_update_resolve(args: {
    request_id: string;
    approved: boolean;
    note: string | null;
  }): Promise<SelfUpdateResolution> {
    return this.transport.invoke<SelfUpdateResolution>("self_update_resolve", args);
  }

  /** Package changes that wait for the user. */
  approval_list_pending(): Promise<PackageChangeItem[]> {
    return this.transport.invoke<PackageChangeItem[]>("approval_list_pending");
  }

  /** Approves or rejects a package change. An approval may ask for Touch ID. */
  approval_resolve(args: {
    req_id: string;
    approved: boolean;
    note: string | null;
  }): Promise<PackageChangeResolution> {
    return this.transport.invoke<PackageChangeResolution>("approval_resolve", args);
  }

  /** `bot.toml` and `project.toml` files that wait for trust, with their exact content. */
  config_trust_list_pending(): Promise<PendingConfigTrustItem[]> {
    return this.transport.invoke<PendingConfigTrustItem[]>("config_trust_list_pending");
  }

  /** Trusts the exact content with hash `decision.sha256`, or keeps it untrusted. */
  config_trust_resolve(decision: ConfigTrustDecision): Promise<ConfigTrustResolution> {
    return this.transport.invoke<ConfigTrustResolution>("config_trust_resolve", { decision });
  }

  /** Workflow steps that wait for the user. */
  workflow_approvals_list(): Promise<WorkflowApprovalItem[]> {
    return this.transport.invoke<WorkflowApprovalItem[]>("workflow_approvals_list");
  }

  /** Continues a workflow step, or stops the workflow. */
  workflow_approval_resolve(args: {
    session_id: string;
    step_id: string;
    approved: boolean;
  }): Promise<void> {
    return this.transport.invoke<void>("workflow_approval_resolve", args);
  }

  /** Upstream pull requests that wait for the user, with the content Core sends. */
  upstream_prs_pending(): Promise<UpstreamPrReview[]> {
    return this.transport.invoke<UpstreamPrReview[]>("upstream_prs_pending");
  }

  /** Submits a queued pull request on GitHub, or discards it. */
  upstream_pr_resolve(args: { request_id: string; submit: boolean }): Promise<UpstreamPrStatus> {
    return this.transport.invoke<UpstreamPrStatus>("upstream_pr_resolve", args);
  }

  /** Access requests that wait for the user. */
  access_requests_pending(): Promise<AccessRequestView[]> {
    return this.transport.invoke<AccessRequestView[]>("access_requests_pending");
  }

  /** Allows an access request for `scope`, or denies it (`scope` is `null` then). */
  access_resolve(args: {
    request_id: string;
    approve: boolean;
    scope: GrantScope | null;
  }): Promise<AccessRequestView> {
    return this.transport.invoke<AccessRequestView>("access_resolve", args);
  }

  /** Browser takeover requests that wait for the user. */
  browser_takeovers_pending(): Promise<BrowserTakeoverView[]> {
    return this.transport.invoke<BrowserTakeoverView[]>("browser_takeovers_pending");
  }

  /** Opens the in-window browser popup in control mode for `request_id` (user-initiated). */
  browser_takeover_open(args: { request_id: string }): Promise<BrowserTakeoverView> {
    return this.transport.invoke<BrowserTakeoverView>("browser_takeover_open", args);
  }

  /** Cancels a pending or active browser takeover and resumes the Bot without changes. */
  browser_takeover_cancel(args: { request_id: string }): Promise<TakeoverResolution> {
    return this.transport.invoke<TakeoverResolution>("browser_takeover_cancel", args);
  }

  /** Bot requests to create or authorize managed MCP servers waiting for approval. */
  mcp_requests_pending(): Promise<McpRequestView[]> {
    return this.transport.invoke<McpRequestView[]>("mcp_requests_pending");
  }

  /** Approves or denies a pending MCP create/authorize request. */
  mcp_request_resolve(args: {
    request_id: string;
    approve: boolean;
    auth?: SetMcpAuthInput | null;
    user_note?: string | null;
  }): Promise<McpRequestView> {
    return this.transport.invoke<McpRequestView>("mcp_request_resolve", { payload: args });
  }

  /** Starts an OAuth 2.1 browser authorization flow for a pending MCP authorize request. */
  mcp_request_start_oauth(args: { request_id: string }): Promise<McpOAuthStartResult> {
    return this.transport.invoke<McpOAuthStartResult>("mcp_request_start_oauth", args);
  }

  /** Current live sandboxed browser tabs and initial JPEG render frame. */
  browser_live_state(): Promise<BrowserLiveSnapshot> {
    return this.transport.invoke<BrowserLiveSnapshot>("browser_live_state");
  }

  /** Gives the user interactive control of `tab_id` (pausing Bot automation). */
  browser_live_take_control(args: { tab_id: string }): Promise<BrowserLiveTab> {
    return this.transport.invoke<BrowserLiveTab>("browser_live_take_control", args);
  }

  /** Hands control of `tab_id` back to the Bot. */
  browser_live_release_control(args: {
    tab_id: string;
    cancelled?: boolean | null;
    user_note?: string | null;
  }): Promise<BrowserLiveState> {
    return this.transport.invoke<BrowserLiveState>("browser_live_release_control", args);
  }

  /** Forwards one interactive input event to a user-controlled browser tab. */
  browser_live_input(args: { tab_id: string; input: BrowserTakeoverInput }): Promise<void> {
    return this.transport.invoke<void>("browser_live_input", args);
  }

  /** Wakes a suspended browser tab (user clicked the grayed-out minimized icon). */
  browser_live_resume(args: { tab_id: string }): Promise<BrowserLiveState> {
    return this.transport.invoke<BrowserLiveState>("browser_live_resume", args);
  }

  /** Stops the running browser profile (or all running browsers when `profile_id` is omitted). */
  browser_live_stop(args?: { profile_id?: string | null }): Promise<BrowserLiveState> {
    return this.transport.invoke<BrowserLiveState>("browser_live_stop", { ...(args ?? {}) });
  }

  /** Fires whenever live sandboxed browser tabs open, navigate, change control, or stop. */
  onBrowserLiveState(cb: (state: BrowserLiveState) => void): Promise<() => void> {
    return this.transport.listen<BrowserLiveState>("bs://browser-live-state", cb);
  }

  /** Fires with each live JPEG render frame of a running sandboxed browser tab. */
  onBrowserLiveFrame(cb: (frame: BrowserLiveFrame) => void): Promise<() => void> {
    return this.transport.listen<BrowserLiveFrame>("bs://browser-live-frame", cb);
  }

  /** Fires when Core asks the main window to expand its in-window browser popup. */
  onBrowserLiveExpand(cb: (ev: BrowserLiveExpandEvent) => void): Promise<() => void> {
    return this.transport.listen<BrowserLiveExpandEvent>("bs://browser-live-expand", cb);
  }

  onWorldDelta(cb: (delta: WorldDelta) => void): Promise<() => void> {
    return this.transport.listen<WorldDelta>("bs://world-delta", cb);
  }

  /**
   * Fires with a full `WorldSnapshot` when Core's delta stream lagged and some deltas were
   * lost. Replace the world state with it; deltas after it apply on top.
   */
  onWorldResync(cb: (snapshot: WorldSnapshot) => void): Promise<() => void> {
    return this.transport.listen<WorldSnapshot>("bs://world-resync", cb);
  }

  onPowerThrottle(
    cb: (ev: PowerThrottleEvent) => void,
  ): Promise<() => void> {
    return this.transport.listen<PowerThrottleEvent>("bs://power-throttle", cb);
  }

  onSkinReload(cb: (ev: SkinReloadEvent) => void): Promise<() => void> {
    return this.transport.listen<SkinReloadEvent>("bs://skin-reload", cb);
  }

  /** Fires when Core reloads the available model catalog (on startup or from Settings). */
  onModelsUpdated(cb: () => void): Promise<() => void> {
    return this.transport.listen<unknown>("bs://models-updated", () => cb());
  }

  /** Fires during shutdown so the main skin flushes any debounced UI state immediately. */
  onUiStateFlush(cb: () => void): Promise<() => void> {
    return this.transport.listen<unknown>("bs://ui-state-flush", () => cb());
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
