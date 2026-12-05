import type { ReactNode } from "react";
import type { BotId, ProjectId } from "../../types.js";
import { ModelIndicator } from "./ModelIndicator.js";
import "./ModelPicker.css";
import { useModelOptions } from "./useModelOptions.js";

export interface ModelPickerProps {
  /** The Bot whose model shows. Without a Bot (a group chat) nothing shows. */
  botId?: BotId;
  projectId?: ProjectId;
  /** The chat pane. The model popover goes into it and is placed against it. */
  container: HTMLElement | null;
}

/**
 * Shows what a Bot runs and lets the user change it. Nothing shows until the host has
 * answered, and when it has nothing to say about the Bot.
 */
export function ModelPicker({ botId, projectId, container }: ModelPickerProps): ReactNode {
  const model = useModelOptions(botId, projectId);
  if (!model.options) return null;
  return (
    // The key gives each Bot its own indicator, so another Bot closes the popover.
    <ModelIndicator
      key={model.subject}
      options={model.options}
      container={container}
      onOpen={model.refresh}
      onPick={model.save}
    />
  );
}
