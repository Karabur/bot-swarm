import { useState, type ReactNode } from "react";
import type { BotId } from "../../types.js";
import { MemoryList } from "./MemoryList.js";
import { TriggerEditor } from "./TriggerEditor.js";
import { UnsavedGuard } from "./UnsavedGuard.js";
import { draftForKind } from "./triggers.js";
import { useBotWorkspace } from "./useBotWorkspace.js";
import type { WorkspaceFile } from "./workspace-reducer.js";
import "./BotWorkspaceEditor.css";

export interface BotWorkspaceEditorProps {
  /**
   * The Bot whose workspace is edited. When this changes while edits are unsaved, the editor
   * keeps its Bot and asks first: Save / Discard / Keep editing (review-3 U12).
   */
  botId: BotId;
  /** `true` at the first unsaved edit, `false` when the edits are saved or dropped. */
  onDirtyChange?: (dirty: boolean) => void;
  /** Core took a save of the workspace of `botId`. */
  onSaved?: (botId: BotId) => void;
}

type EditorTab = WorkspaceFile | "triggers" | "memory";

/** Edit `SOUL.md`, `AGENTS.md`, `bot.toml` and `[[triggers]]` of a Bot, and view its `memory/`. */
export function BotWorkspaceEditor(props: BotWorkspaceEditorProps): ReactNode {
  const { state, dispatch, save } = useBotWorkspace(props);
  const [activeTab, setActiveTab] = useState<EditorTab>("soul");
  const [triggerDraft, setTriggerDraft] = useState(() => draftForKind("timer"));

  const tabs: Array<{ id: EditorTab; label: string }> = [
    { id: "soul", label: "SOUL.md" },
    { id: "agents", label: "AGENTS.md" },
    { id: "toml", label: "bot.toml" },
    { id: "triggers", label: `Triggers (${state.triggers.length})` },
    { id: "memory", label: `memory/ (${state.memories.length})` },
  ];

  const tabBody = (): ReactNode => {
    if (state.loading) return <div className="bs-muted">Loading workspace...</div>;
    if (activeTab === "triggers") {
      return (
        <TriggerEditor
          triggers={state.triggers}
          locked={state.tomlHandEdited}
          draft={triggerDraft}
          onDraftChange={setTriggerDraft}
          onAdd={(trigger) => dispatch({ type: "addTrigger", trigger })}
          onRemove={(index) => dispatch({ type: "removeTrigger", index })}
        />
      );
    }
    if (activeTab === "memory") return <MemoryList entries={state.memories} />;
    return (
      <textarea
        key={activeTab}
        className="bs-textarea bs-editor-area"
        data-editor-tab={activeTab}
        value={state.files[activeTab]}
        onChange={(event) => dispatch({ type: "edit", file: activeTab, text: event.target.value })}
      />
    );
  };

  return (
    <div className="bs-root bs-panel bs-col bs-bot-editor">
      <div className="bs-header">
        <h3 className="bs-title">
          {state.botId ? `Bot Workspace · ${state.botId}` : "Bot Workspace Editor"}
        </h3>
        <button
          type="button"
          className="bs-btn bs-btn-primary"
          data-action="save-workspace"
          onClick={() => void save()}
        >
          {state.saving ? "Saving..." : "Save Workspace"}
        </button>
      </div>

      {state.pendingBotId !== null && (
        <UnsavedGuard
          botId={state.botId}
          targetBotId={state.pendingBotId}
          onSave={() => void save()}
          onDiscard={() => dispatch({ type: "discard" })}
          onKeepEditing={() => dispatch({ type: "keepEditing" })}
        />
      )}

      <div className="bs-tabs">
        {tabs.map((tab) => (
          <button
            key={tab.id}
            type="button"
            className="bs-btn bs-tab"
            data-tab={tab.id}
            data-active={activeTab === tab.id}
            onClick={() => setActiveTab(tab.id)}
          >
            {tab.label}
          </button>
        ))}
      </div>

      {tabBody()}
      {state.error && <div className="bs-error">{state.error}</div>}
      {state.status && <div className="bs-muted">{state.status}</div>}
    </div>
  );
}
