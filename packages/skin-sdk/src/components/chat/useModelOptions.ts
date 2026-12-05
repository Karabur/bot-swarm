import { useEffect, useState } from "react";
import { useSkinClient } from "../../sdk-context.js";
import type { BotId, BotModelOptions, ProjectId } from "../../types.js";
import type { ModelPick } from "./model-options.js";
import { useIsMounted } from "../../hooks/useIsMounted.js";

export interface ModelOptionsState {
  /** Names the Bot in its Project. `null` without a Bot. */
  subject: string | null;
  /**
   * What the Bot runs (provider, model, reasoning level) and what it can run. `null`: not
   * read yet, or the host gave nothing (an older host, or a Bot of another Node).
   */
  options: BotModelOptions | null;
  /** Reads the options again. `options` stay in place until the answer arrives. */
  refresh: () => void;
  /** Saves the user's choice for the Bot. Resolves to what the Bot runs after the save. */
  save: (choice: ModelPick) => Promise<BotModelOptions | null>;
}

/**
 * What a Bot runs, read from the host when the Bot changes. The hook remembers the answer
 * for each Bot, so the Bot the user comes back to shows its model at once.
 */
export function useModelOptions(botId?: BotId, projectId?: ProjectId): ModelOptionsState {
  const client = useSkinClient();
  const isMounted = useIsMounted();
  const subject = botId ? JSON.stringify([projectId ?? null, botId]) : null;
  const [known, setKnown] = useState<Record<string, BotModelOptions | null>>({});
  const [reads, setReads] = useState(0);

  useEffect(() => {
    if (!botId || !subject) return;
    let cancelled = false;
    client.bot_model_options({ bot_id: botId, project_id: projectId ?? null }).then(
      (options) => {
        if (!cancelled) setKnown((prev) => ({ ...prev, [subject]: options ?? null }));
      },
      () => {
        // No indicator is better than a wrong one. A failed `refresh` keeps what it had.
      },
    );
    return () => {
      cancelled = true;
    };
  }, [client, subject, reads]);

  async function save(choice: ModelPick): Promise<BotModelOptions | null> {
    if (!botId || !subject) return null;
    const options = await client.bot_set_model({
      bot_id: botId,
      project_id: projectId ?? null,
      provider: choice.provider,
      model: choice.model,
      effort: choice.effort,
    });
    if (options && isMounted()) setKnown((prev) => ({ ...prev, [subject]: options }));
    return options ?? null;
  }

  return {
    subject,
    options: subject ? (known[subject] ?? null) : null,
    refresh: () => setReads((n) => n + 1),
    save,
  };
}
