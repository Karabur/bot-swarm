import "./styles/theme.css";
import "./styles/base.css";

// Core: wire types, the IPC client and the World store.
export * from "./types.js";
export * from "./ipc.js";
export * from "./world-store.js";
export { UiStateStore, getUiStateStore, type UiStateSetOptions } from "./ui-state.js";
export * from "./utils/channels.js";
export { errorMessage } from "./utils/errors.js";
export { projectIdFromName } from "./utils/project-id.js";

// The skin: mount, context and drawer.
export * from "./sdk-context.js";
export { mountSkin, type MountSkinOptions, type SkinHandle } from "./mount.js";
export { DrawerProvider, useDrawer, type DrawerApi } from "./drawer/DrawerProvider.js";
export type { DrawerKind, DrawerRequest } from "./drawer/drawer-request.js";

// Hooks and small parts.
export { useLoad, type LoadState } from "./hooks/useLoad.js";
export { useDismiss } from "./hooks/useDismiss.js";
export { useBotChats, type BotChats } from "./hooks/useBotChats.js";
export { useStoredState, type StoredStateOptions } from "./hooks/useStoredState.js";
export { usePrefersReducedMotion } from "./hooks/usePrefersReducedMotion.js";
export { Icon, IconNodeSvg, ProviderLogo } from "./ui/Icon.js";
export {
  GENERAL_LABEL,
  ProjectIcon,
  ProjectMark,
  projectLetters,
  projectName,
} from "./ui/ProjectIcon.js";
export { BotFace, EveryoneFace } from "./ui/BotFace.js";
export { AnchoredPopover } from "./ui/AnchoredPopover.js";
export {
  Markdown,
  type MarkdownProps,
  type RenderImageRef,
  type RenderMention,
} from "./ui/Markdown.js";
export { ResizeHandle } from "./ui/ResizeHandle.js";
export { StatusDot } from "./ui/StatusDot.js";
export { ICONS, PROVIDER_LOGOS, type IconName, type IconNode } from "./utils/icons.js";
export {
  loadLucideCatalog,
  lucideKey,
  lucideName,
  searchLucideIcons,
  useLucideCatalog,
  useLucideIcon,
  type LucideCatalog,
  type LucideIcon,
} from "./utils/lucide-catalog.js";

// Panels.
export { CrewSidebar, type CrewSidebarProps } from "./components/crew/CrewSidebar.js";
export { Overview } from "./components/crew/Overview.js";
export { TopicPage, type TopicPageProps } from "./components/crew/TopicPage.js";
export { TopicHeader } from "./components/crew/TopicHeader.js";
export { StartBox, type StartBoxProps } from "./components/crew/StartBox.js";
export { BotProfile, type BotProfileProps } from "./components/crew/BotProfile.js";
export { useCrewTopics } from "./components/crew/useCrewTopics.js";
export type { CrewPlace, Door, OpenPlace, Topic, TopicSign } from "./components/crew/topics.js";
export {
  NoProjectDetails,
  ProjectDetails,
  contextItemView,
  type ContextItemView,
  type ProjectDetailsProps,
} from "./components/projects/ProjectDetails.js";
export { ProjectIconPicker } from "./components/projects/ProjectIconPicker.js";
export {
  ProjectDeleteDialog,
  type ProjectDeleteDialogProps,
} from "./components/projects/ProjectDeleteDialog.js";
export {
  ProjectCreateDialog,
  type ProjectCreateDialogProps,
} from "./components/project-create/ProjectCreateDialog.js";
export {
  PluginSettingsForm,
  type PluginSettingsFormProps,
} from "./components/PluginSettingsForm.js";
export { PackageManager } from "./components/packages/PackageManager.js";
export {
  CatalogLauncher,
  type CatalogLauncherProps,
} from "./components/catalog/CatalogLauncher.js";
export {
  ContextMountsManager,
  type ContextMountsManagerProps,
} from "./components/context-mounts/ContextMountsManager.js";
export {
  ProjectFilesView,
  type ProjectFilesViewProps,
} from "./components/files/ProjectFilesView.js";
export {
  FilePreview,
  FilePreviewContent,
  FilePreviewDialog,
  type FilePreviewContentProps,
  type FilePreviewDialogProps,
  type FilePreviewProps,
} from "./components/files/FilePreview.js";
export {
  ProjectFilesPopover,
  type ProjectFilesPopoverProps,
} from "./components/files/ProjectFilesPopover.js";
export {
  PROJECT_NOTES_MOUNT_ID,
  resolveRelativeFileUri,
} from "./components/files/files-utils.js";
export {
  BotWorkspaceEditor,
  type BotWorkspaceEditorProps,
} from "./components/bot-editor/BotWorkspaceEditor.js";
export {
  WorkflowDagView,
  type WorkflowDagViewProps,
} from "./components/dag/WorkflowDagView.js";
export {
  SessionInspector,
  type SessionInspectorProps,
} from "./components/inspector/SessionInspector.js";
export {
  ActiveSessionsRail,
  type ActiveSessionsRailProps,
} from "./components/rail/ActiveSessionsRail.js";
export { ChatPane, type ChatPaneProps } from "./components/chat/ChatPane.js";
export { BrowserLiveOverlay, BrowserMinimizedDock } from "./components/browser/BrowserLiveOverlay.js";
export { botForMention, type OpenBotChat } from "./components/chat/BotMention.js";
export {
  ApprovalPanel,
  DecisionReview,
  type ApprovalPanelProps,
  type DecisionRef,
} from "./components/approvals/ApprovalPanel.js";
export {
  approvalKey,
  useApprovalPanel,
  type ApprovalEntry,
  type ApprovalPanelState,
} from "./components/approvals/use-approval-panel.js";
export { ApprovalBadge } from "./components/approvals/ApprovalBadge.js";
export {
  approvalBelongsTo,
  countWaitingApprovals,
  useApprovals,
} from "./components/approvals/approvals-store.js";
export type { ChatDelivery, ChatMode, FocusMessage } from "./components/chat/conversation.js";
