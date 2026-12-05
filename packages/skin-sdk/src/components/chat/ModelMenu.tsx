import {
  useEffect,
  useRef,
  useState,
  type CSSProperties,
  type KeyboardEvent,
  type ReactNode,
  type Ref,
} from "react";
import { pendingConfigTrustNotice } from "../../ipc.js";
import type { BotModelOptions, ModelProvider, ReasoningEffort } from "../../types.js";
import { ProviderLogo } from "../../ui/Icon.js";
import { errorMessage } from "../../utils/errors.js";
import { EffortBar } from "./EffortBar.js";
import { ModelList } from "./ModelList.js";
import {
  currentModelIndex,
  effortsFor,
  findProvider,
  modelRows,
  providerNote,
  type ModelNote,
  type ModelPick,
} from "./model-options.js";
import { useIsMounted } from "../../hooks/useIsMounted.js";

export interface ModelMenuProps {
  /** What the Bot runs and can run. New options keep the open provider and the search text. */
  options: BotModelOptions;
  /**
   * Saves the user's choice. Resolves to what the Bot runs after the save, and rejects when
   * the host refuses the change.
   */
  onPick: (choice: ModelPick) => Promise<BotModelOptions | null>;
  /** The place of the popover in the chat pane. */
  style?: CSSProperties;
  ref?: Ref<HTMLDivElement>;
}

/**
 * The model popover of the chat composer. From top to bottom: a row of providers, a model
 * search, the provider's models, a note, and one row with the reasoning levels of the Bot's
 * model. It stays open after a choice, so the user can set the model and then its level.
 */
export function ModelMenu({ options, onPick, style, ref }: ModelMenuProps): ReactNode {
  const isMounted = useIsMounted();
  const searchRef = useRef<HTMLInputElement>(null);
  const [tab, setTab] = useState(options.provider);
  const [query, setQuery] = useState("");
  const [busy, setBusy] = useState(false);
  /** What the last save left to say: a wait for approval, or the host's refusal. */
  const [saveNote, setSaveNote] = useState<ModelNote | null>(null);

  const provider: ModelProvider | undefined =
    findProvider(options, tab) ?? findProvider(options, options.provider) ?? options.providers[0];
  const onBotProvider = provider?.id === options.provider;
  // A Bot stays on its provider even when the CLI is gone; another provider needs its CLI.
  const usable = !!provider && (provider.installed || onBotProvider);
  const rows = provider ? modelRows(options, provider, query) : [];
  const levels = provider && onBotProvider ? effortsFor(provider, options.model ?? null) : [];
  const note = saveNote ?? (provider ? providerNote(options, provider) : null);

  /** The row that Enter picks. It starts at the Bot's model. */
  const [active, setActive] = useState(() => (provider ? currentModelIndex(options, provider) : 0));
  const activeIndex = Math.max(0, Math.min(active, rows.length - 1));

  useEffect(() => searchRef.current?.focus(), []);

  async function save(choice: ModelPick): Promise<void> {
    setSaveNote(null);
    setBusy(true);
    try {
      const saved = await onPick(choice);
      if (isMounted() && saved?.pending_config_trust) {
        setSaveNote({ kind: "warning", text: pendingConfigTrustNotice(saved) });
      }
    } catch (err) {
      if (isMounted()) setSaveNote({ kind: "error", text: errorMessage(err) });
    } finally {
      if (isMounted()) setBusy(false);
    }
  }

  function pickModel(model: string | null): void {
    if (!provider || !usable || busy) return;
    // Keep the reasoning level when the new model has it.
    const kept = options.effort ?? null;
    const effort = kept && effortsFor(provider, model).includes(kept) ? kept : null;
    void save({ provider: provider.id, model, effort });
  }

  function pickEffort(effort: ReasoningEffort | null): void {
    if (provider) void save({ provider: provider.id, model: options.model ?? null, effort });
  }

  function openTab(next: ModelProvider): void {
    setTab(next.id);
    setQuery("");
    setActive(currentModelIndex(options, next));
    searchRef.current?.focus();
  }

  function onKeyDown(ev: KeyboardEvent<HTMLDivElement>): void {
    if ((ev.metaKey || ev.ctrlKey) && /^[1-9]$/.test(ev.key)) {
      const row = rows[Number(ev.key) - 1];
      if (row) {
        ev.preventDefault();
        pickModel(row.model);
      }
      return;
    }
    // Arrow keys and Enter work the model list from the search field.
    if (ev.target !== searchRef.current) return;
    if (ev.key === "ArrowDown" || ev.key === "ArrowUp") {
      ev.preventDefault();
      if (rows.length === 0) return;
      const step = ev.key === "ArrowDown" ? 1 : rows.length - 1;
      setActive((activeIndex + step) % rows.length);
    } else if (ev.key === "Enter") {
      ev.preventDefault();
      const row = rows[activeIndex];
      if (row) pickModel(row.model);
    }
  }

  return (
    <div
      ref={ref}
      className="bs-model-menu"
      role="dialog"
      aria-label="Model and reasoning"
      data-testid="model-menu"
      style={style}
      onKeyDown={onKeyDown}
    >
      <div className="bs-model-providers" role="group" aria-label="Provider">
        {options.providers.map((p) => {
          const title = p.installed ? p.label : `${p.label} (not installed)`;
          return (
            <button
              key={p.id}
              type="button"
              className="bs-model-provider"
              title={title}
              aria-label={title}
              aria-pressed={p.id === provider?.id}
              data-model-provider={p.id}
              data-installed={p.installed}
              onClick={() => openTab(p)}
            >
              <ProviderLogo providerId={p.id} className="bs-model-icon" />
              <span>{p.label}</span>
            </button>
          );
        })}
      </div>
      <input
        ref={searchRef}
        type="text"
        className="bs-model-search"
        placeholder="Search models…"
        aria-label="Search models"
        data-field="model-search"
        autoComplete="off"
        spellCheck={false}
        value={query}
        onChange={(ev) => {
          setQuery(ev.target.value);
          setActive(0);
        }}
      />
      <ModelList
        rows={rows}
        activeIndex={activeIndex}
        disabled={busy || !usable}
        onPick={pickModel}
      />
      <div className="bs-model-note" role="status" data-kind={note?.kind ?? "info"} hidden={!note}>
        {note?.text}
      </div>
      <EffortBar
        levels={levels}
        current={options.effort ?? null}
        providerLabel={provider?.label ?? ""}
        disabled={busy}
        onPick={pickEffort}
      />
    </div>
  );
}
