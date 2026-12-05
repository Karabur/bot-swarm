import { useEffect, useReducer, type Dispatch } from "react";
import { pendingConfigTrustNotice, type BotSaveResult } from "../../ipc.js";
import { useSkinClient } from "../../sdk-context.js";
import { errorMessage } from "../../utils/errors.js";
import type { BotWorkspaceEditorProps } from "./BotWorkspaceEditor.js";
import { useDirtyChange } from "../../hooks/useDirtyChange.js";
import {
  initialWorkspaceState,
  workspaceReducer,
  type WorkspaceAction,
  type WorkspaceState,
} from "./workspace-reducer.js";

export interface BotWorkspace {
  state: WorkspaceState;
  dispatch: Dispatch<WorkspaceAction>;
  /** Saves the files in the editor. A Bot switch that waited for this save follows it. */
  save: () => Promise<void>;
}

function saveStatus(res: BotSaveResult): string {
  if (res.pending_config_trust) return pendingConfigTrustNotice(res);
  return res.sha256 ? `Saved & trusted (${res.sha256.slice(0, 12)})` : "Workspace saved.";
}

/** The state of the Bot workspace editor: reads the workspace of the Bot and saves it. */
export function useBotWorkspace(props: BotWorkspaceEditorProps): BotWorkspace {
  const client = useSkinClient();
  const [state, dispatch] = useReducer(workspaceReducer, props.botId, initialWorkspaceState);

  // The parent asked for another Bot. The reducer switches, or asks first when edits are unsaved.
  if (props.botId !== state.requestedBotId) {
    dispatch({ type: "request", botId: props.botId });
  }

  useEffect(() => {
    if (!state.botId) return;
    let cancelled = false;
    client.bot_read_workspace({ bot_id: state.botId }).then(
      (files) => {
        if (!cancelled) dispatch({ type: "loaded", files });
      },
      (err: unknown) => {
        if (!cancelled) dispatch({ type: "loadFailed", error: errorMessage(err) });
      },
    );
    return () => {
      cancelled = true;
    };
  }, [client, state.botId, state.loadAttempt]);

  useDirtyChange(state.dirty, props.onDirtyChange);

  const save = async (): Promise<void> => {
    const { botId, projectId, files } = state;
    if (!botId) return;
    dispatch({ type: "saveStarted" });
    try {
      const res = await client.bot_save_workspace({
        bot_id: botId,
        project_id: projectId,
        soul_md: files.soul,
        agents_md: files.agents,
        bot_toml: files.toml,
      });
      dispatch({ type: "saved", status: saveStatus(res) });
    } catch (err) {
      dispatch({ type: "saveFailed", error: errorMessage(err) });
      return;
    }
    props.onSaved?.(botId);
  };

  return { state, dispatch, save };
}
