import type { ProjectDeleteResult } from "../ipc.js";
import type { BotId, ProjectId, SelectedProjectFile, SessionId } from "../types.js";

/** What a skin asks the drawer to show. `kind` selects the panel; the other fields are its inputs. */
export type DrawerRequest =
  | { kind: "bot_chat"; botId: BotId; projectId?: ProjectId; sessionId?: SessionId }
  | { kind: "session_inspector"; sessionId: SessionId }
  | { kind: "workflow_launcher"; projectId?: ProjectId; catalogId?: string }
  | { kind: "bot_editor"; botId: BotId }
  | { kind: "context_manager"; projectId: ProjectId }
  | { kind: "project_files"; projectId: ProjectId; file?: SelectedProjectFile }
  | { kind: "package_manager" }
  | {
      kind: "plugin_settings";
      /** The plugin or skin whose `[settings]` the form edits. */
      pluginId: string;
      title?: string;
      onSaved?: (values: Record<string, unknown>) => void;
    }
  | { kind: "project_create"; onCreated?: (projectId: ProjectId) => void }
  | { kind: "project_delete"; projectId: ProjectId; onDeleted?: (result: ProjectDeleteResult) => void };

export type DrawerKind = DrawerRequest["kind"];

/** The title in the header of the drawer. */
export function drawerTitle(request: DrawerRequest): string {
  switch (request.kind) {
    case "bot_chat":
      return `Chat · ${request.botId}`;
    case "session_inspector":
      return `Session · ${request.sessionId}`;
    case "workflow_launcher":
      return "Workflows & Catalogs";
    case "bot_editor":
      return `Edit Bot · ${request.botId}`;
    case "context_manager":
      return `Context Mounts · ${request.projectId}`;
    case "project_files":
      return `Files · ${request.projectId}`;
    case "package_manager":
      return "Packages & Overlay";
    case "plugin_settings":
      return request.title ?? `Settings · ${request.pluginId}`;
    case "project_create":
      return "New Project";
    case "project_delete":
      return "Delete Project";
  }
}

const WIDE_KINDS: ReadonlySet<DrawerKind> = new Set([
  "session_inspector",
  "workflow_launcher",
  "project_files",
]);

/** Panels with much content get a wider drawer. */
export function isWideDrawer(kind: DrawerKind): boolean {
  return WIDE_KINDS.has(kind);
}
