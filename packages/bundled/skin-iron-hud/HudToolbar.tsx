import type { ReactNode, Ref } from "react";
import { useDrawer, useSkinClient, useWorld } from "@bot-swarm/skin-sdk";
import { CLASSIC_DASHBOARD_SKIN_ID, IRON_HUD_PLUGIN_ID } from "./skin-ids.js";

export interface HudToolbarProps {
  ref?: Ref<HTMLDivElement>;
  /** The user saved the settings of the HUD in the settings drawer. */
  onSettingsSaved: (values: Record<string, unknown>) => void;
}

/** The small toolbar under the helmet: move and hide the HUD, open panels, switch the skin. */
export function HudToolbar({ ref, onSettingsSaved }: HudToolbarProps): ReactNode {
  const world = useWorld();
  const client = useSkinClient();
  const drawer = useDrawer();

  const openTasks = (): void => {
    const task = world.getSessions({ kind: "task" }).at(0) ?? world.getSessions().at(0);
    if (task) drawer.open({ kind: "session_inspector", sessionId: task.id });
  };

  return (
    <div ref={ref} className="hud-popover" data-testid="hud-popover">
      {/* The HUD is frameless: this grip is its title bar (review-3 U11). */}
      <div
        className="hud-drag-handle"
        data-action="drag-hud"
        title="Drag to move the HUD"
        aria-hidden="true"
        onMouseDown={(ev) => {
          if (ev.button !== 0) return;
          ev.preventDefault();
          void client.skin_window_start_drag().catch(() => {});
        }}
      >
        ⠿
      </div>
      <HudAction
        label="Chat"
        action="open-chat"
        onClick={() =>
          drawer.open({ kind: "bot_chat", botId: world.getBots().at(0)?.id ?? "bot_main" })
        }
      />
      <HudAction
        label="Workflows"
        action="open-workflows"
        onClick={() =>
          drawer.open({ kind: "workflow_launcher", projectId: world.getProjects().at(0)?.id })
        }
      />
      <HudAction label="Tasks" action="open-tasks" onClick={openTasks} />
      {/* The way back to the full app from inside the HUD. The other ways to switch skins are
          the tray menu and the Command Palette. */}
      <HudAction
        label="Dashboard"
        action="switch-to-dashboard"
        title="Switch to the Classic Dashboard skin (all skins: tray menu → Switch Skin, or ⌘⇧Space)"
        onClick={() =>
          void client.skin_activate({ skin_id: CLASSIC_DASHBOARD_SKIN_ID }).catch(() => {})
        }
      />
      <HudAction
        label="⚙"
        action="open-hud-settings"
        title="Iron HUD settings"
        ariaLabel="Iron HUD settings"
        onClick={() =>
          drawer.open({
            kind: "plugin_settings",
            pluginId: IRON_HUD_PLUGIN_ID,
            title: "Iron HUD settings",
            onSaved: onSettingsSaved,
          })
        }
      />
      <HudAction
        label="✕"
        action="hide-hud"
        title="Hide the HUD (bring it back from the tray: Show Bot Swarm)"
        ariaLabel="Hide the HUD"
        onClick={() => void client.skin_window_hide().catch(() => {})}
      />
    </div>
  );
}

/** One button of the toolbar. */
function HudAction(props: {
  /** The text on the button. */
  label: string;
  /** The value of `data-action`. */
  action: string;
  title?: string;
  /** The accessible name, for a button whose label is a symbol. */
  ariaLabel?: string;
  onClick: () => void;
}): ReactNode {
  return (
    <button
      type="button"
      className="hud-action-btn"
      data-action={props.action}
      title={props.title}
      aria-label={props.ariaLabel}
      onClick={props.onClick}
    >
      {props.label}
    </button>
  );
}
