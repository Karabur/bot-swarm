import type { ReactNode } from "react";
import { BotWorkspaceEditor } from "../components/bot-editor/BotWorkspaceEditor.js";
import { CatalogLauncher } from "../components/catalog/CatalogLauncher.js";
import { ChatPane } from "../components/chat/ChatPane.js";
import { ContextMountsManager } from "../components/context-mounts/ContextMountsManager.js";
import { ProjectFilesView } from "../components/files/ProjectFilesView.js";
import { SessionInspector } from "../components/inspector/SessionInspector.js";
import { PackageManager } from "../components/packages/PackageManager.js";
import { PluginSettingsForm } from "../components/PluginSettingsForm.js";
import { ProjectCreateDialog } from "../components/project-create/ProjectCreateDialog.js";
import { ProjectDeleteDialog } from "../components/projects/ProjectDeleteDialog.js";
import type { DrawerRequest } from "./drawer-request.js";

export interface DrawerPanelProps {
  request: DrawerRequest;
  /** The panel started or stopped holding unsaved edits. */
  onDirtyChange: (dirty: boolean) => void;
  /** The panel finished its work: close the drawer without a question. */
  onDone: () => void;
}

/** The SDK component that a drawer request asks for. */
export function DrawerPanel({ request, onDirtyChange, onDone }: DrawerPanelProps): ReactNode {
  switch (request.kind) {
    case "bot_chat":
      return (
        <ChatPane
          mode="dm"
          botId={request.botId}
          projectId={request.projectId}
          sessionId={request.sessionId}
        />
      );
    case "session_inspector":
      return <SessionInspector sessionId={request.sessionId} />;
    case "workflow_launcher":
      return <CatalogLauncher projectId={request.projectId} initialCatalogId={request.catalogId} />;
    case "bot_editor":
      return <BotWorkspaceEditor botId={request.botId} onDirtyChange={onDirtyChange} />;
    case "context_manager":
      return <ContextMountsManager projectId={request.projectId} />;
    case "project_files":
      return <ProjectFilesView projectId={request.projectId} selectedFile={request.file} />;
    case "package_manager":
      return <PackageManager />;
    case "plugin_settings":
      return <PluginSettingsForm pluginId={request.pluginId} onSaved={request.onSaved} />;
    case "project_create":
      return (
        <ProjectCreateDialog
          onCreated={request.onCreated}
          onDirtyChange={onDirtyChange}
          onDone={onDone}
          onCancel={onDone}
        />
      );
    case "project_delete":
      return (
        <ProjectDeleteDialog
          projectId={request.projectId}
          onDeleted={request.onDeleted}
          onDone={onDone}
          onCancel={onDone}
        />
      );
  }
}
