import type { ReactNode } from "react";
import {
  Icon,
  useDrawer,
  useSkinClient,
  type IconName,
  type ProjectId,
} from "@bot-swarm/skin-sdk";

/** One row of icon-only utility buttons at the bottom of the sidebar. */
export function SidebarFooter({ projectId }: { projectId?: ProjectId }): ReactNode {
  const client = useSkinClient();
  const drawer = useDrawer();
  return (
    <footer className="dash-sidebar-footer">
      {/* Settings is a window of Core; the skin does not render settings itself. */}
      <ToolButton
        label="Settings"
        action="open-settings"
        icon="settings"
        onClick={() => void client.settings_open_window().catch(() => {})}
      />
      <ToolButton
        label="Workflows"
        action="open-workflows"
        icon="zap"
        onClick={() => drawer.open({ kind: "workflow_launcher", projectId })}
      />
      <ToolButton
        label="Context"
        action="open-context"
        icon="folder-plus"
        onClick={() =>
          drawer.open({ kind: "context_manager", projectId: projectId ?? "proj_workspace" })
        }
      />
      <ToolButton
        label="Extensions"
        action="open-packages"
        icon="blocks"
        onClick={() => drawer.open({ kind: "package_manager" })}
      />
    </footer>
  );
}

/** An icon-only button. The label is its tooltip and its accessible name. */
function ToolButton(props: {
  label: string;
  action: string;
  icon: IconName;
  onClick: () => void;
}): ReactNode {
  return (
    <button
      type="button"
      className="dash-tool-btn"
      data-action={props.action}
      title={props.label}
      aria-label={props.label}
      onClick={props.onClick}
    >
      <Icon name={props.icon} className="" />
    </button>
  );
}
