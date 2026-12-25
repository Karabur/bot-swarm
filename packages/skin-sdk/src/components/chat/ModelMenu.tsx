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
import { Icon, ProviderLogo } from "../../ui/Icon.js";
import { errorMessage } from "../../utils/errors.js";
import {
  currentModelIndex,
  defaultEffortFor,
  effortLabel,
  effortName,
  effortsFor,
  findProvider,
  modelRows,
  providerNote,
  resolvedEffort,
  resolvedModel,
  type ModelNote,
  type ModelPick,
  type ModelRow,
} from "./model-options.js";

export interface ModelMenuProps {
  options: BotModelOptions;
  onPick: (choice: ModelPick) => Promise<BotModelOptions | null>;
  className?: string;
  style?: CSSProperties;
  ref?: Ref<HTMLDivElement>;
}

/**
 * The model popover of the chat composer: provider row, model search, model list, note, and
 * reasoning levels. Stays open after a choice so the user can pick both model and effort.
 */
export function ModelMenu({ options, onPick, className, style, ref }: ModelMenuProps): ReactNode {
  const searchRef = useRef<HTMLInputElement>(null);
  const [tab, setTab] = useState(options.provider);
  const [query, setQuery] = useState("");
  const [busy, setBusy] = useState(false);
  const [saveNote, setSaveNote] = useState<ModelNote | null>(null);

  const provider: ModelProvider | undefined =
    findProvider(options, tab) ?? findProvider(options, options.provider) ?? options.providers[0];
  const onBotProvider = provider?.id === options.provider;
  const usable = !!provider && (provider.installed || onBotProvider);
  const activeModel = resolvedModel(options);
  const activeEffort = resolvedEffort(options, provider, activeModel);
  const rows = provider ? modelRows(options, provider, query) : [];
  const levels = provider && onBotProvider ? effortsFor(provider, activeModel) : [];
  const note = saveNote ?? (provider ? providerNote(options, provider) : null);

  const [active, setActive] = useState(() => (provider ? currentModelIndex(options, provider) : 0));
  const activeIndex = Math.max(0, Math.min(active, rows.length - 1));

  useEffect(() => searchRef.current?.focus(), []);

  async function save(choice: ModelPick): Promise<void> {
    setSaveNote(null);
    setBusy(true);
    try {
      const saved = await onPick(choice);
      if (saved?.pending_config_trust) {
        setSaveNote({ kind: "warning", text: pendingConfigTrustNotice(saved) });
      }
    } catch (err) {
      setSaveNote({ kind: "error", text: errorMessage(err) });
    } finally {
      setBusy(false);
    }
  }

  function pickModel(model: string): void {
    if (!provider || !usable || busy) return;
    const supported = effortsFor(provider, model);
    const effort =
      supported.length === 0
        ? null
        : activeEffort && supported.includes(activeEffort)
          ? activeEffort
          : defaultEffortFor(provider, model);
    void save({ provider: provider.id, model, effort });
  }

  function pickEffort(effort: ReasoningEffort): void {
    if (provider) void save({ provider: provider.id, model: activeModel, effort });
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
      className={className ? `bs-model-menu ${className}` : "bs-model-menu"}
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
      {note && (
        <div className="bs-model-note" role="status" data-kind={note.kind}>
          {note.text}
        </div>
      )}
      {levels.length > 0 && (
        <EffortBar
          levels={levels}
          current={activeEffort}
          disabled={busy}
          onPick={pickEffort}
        />
      )}
    </div>
  );
}

function ModelList({
  rows,
  activeIndex,
  disabled,
  onPick,
}: {
  rows: ModelRow[];
  activeIndex: number;
  disabled: boolean;
  onPick: (model: string) => void;
}): ReactNode {
  return (
    <div className="bs-model-list" role="group" aria-label="Model">
      {rows.map((row, index) => {
        const id = row.custom
          ? { "data-model-custom": row.model }
          : { "data-model-id": row.model };
        return (
          <button
            key={`${row.custom ? "typed" : "model"}:${row.model}`}
            type="button"
            className="bs-model-row"
            aria-pressed={row.checked}
            data-active={index === activeIndex}
            {...id}
            disabled={disabled}
            onClick={() => onPick(row.model)}
          >
            <span className="bs-model-row-label">{row.label}</span>
            <span className="bs-model-check">{row.checked && <Icon name="check" />}</span>
            {index < 9 && <span className="bs-model-key">⌘{index + 1}</span>}
          </button>
        );
      })}
      {rows.length === 0 && <div className="bs-model-empty">No model matches.</div>}
    </div>
  );
}

function EffortBar({
  levels,
  current,
  disabled,
  onPick,
}: {
  levels: ReasoningEffort[];
  current: ReasoningEffort | null;
  disabled: boolean;
  onPick: (effort: ReasoningEffort) => void;
}): ReactNode {
  return (
    <div className="bs-model-efforts" role="group" aria-label="Effort">
      <span className="bs-model-efforts-title">Effort</span>
      <div className="bs-model-effort-row">
        {levels.map((effort) => {
          const name = `${effortName(effort)} effort`;
          return (
            <button
              key={effort}
              type="button"
              className="bs-model-effort"
              title={name}
              aria-label={name}
              aria-pressed={current === effort}
              data-effort={effort}
              disabled={disabled}
              onClick={() => onPick(effort)}
            >
              {effortLabel(effort)}
            </button>
          );
        })}
      </div>
    </div>
  );
}
