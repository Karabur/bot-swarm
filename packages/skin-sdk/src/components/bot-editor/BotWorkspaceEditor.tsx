import { useState, type ReactNode } from "react";
import type { BotId, MemoryEntrySummary } from "../../types.js";
import { TriggerEditor } from "./TriggerEditor.js";
import { draftForKind } from "./triggers.js";
import { useBotWorkspace, type WorkspaceFile } from "./useBotWorkspace.js";
import "./BotWorkspaceEditor.css";

export interface BotWorkspaceEditorProps {
  /**
   * The Bot whose workspace is edited. When this changes while edits are unsaved, the editor
   * keeps its Bot and asks first: Save / Discard / Keep editing.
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
        <div className="bs-dirty-guard" role="alertdialog" data-testid="dirty-guard">
          <span>
            {`Unsaved changes to ${state.botId}. Save them before opening ${state.pendingBotId}?`}
          </span>
          <button
            type="button"
            className="bs-btn bs-btn-primary"
            data-action="guard-save"
            onClick={() => void save()}
          >
            Save
          </button>
          <button
            type="button"
            className="bs-btn"
            data-action="guard-discard"
            onClick={() => dispatch({ type: "discard" })}
          >
            Discard
          </button>
          <button
            type="button"
            className="bs-btn"
            data-action="guard-keep"
            onClick={() => dispatch({ type: "keepEditing" })}
          >
            Keep editing
          </button>
        </div>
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

function MemoryList({ entries }: { entries: MemoryEntrySummary[] }): ReactNode {
  if (entries.length === 0) return <div className="bs-muted">No memory files yet.</div>;
  return entries.map((entry) => (
    <div key={entry.file_name} className="bs-memory-item">
      <div className="bs-title">{entry.file_name}</div>
      <pre className="bs-md-pre">{entry.content}</pre>
    </div>
  ));
}
