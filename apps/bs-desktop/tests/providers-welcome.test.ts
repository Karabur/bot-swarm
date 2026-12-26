// The welcome view on the trusted Providers & Sign-in page of Settings (review-3 U21): it explains the model,
// shows which agent CLIs are installed, lets the user pick one for the starter Bots, and shows
// first-run errors instead of hiding them.
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";

const PAGE = readFileSync(
  resolve(process.cwd(), "apps/bs-desktop/trusted-assets/providers.html"),
  "utf8",
);

const flush = async () => {
  for (let i = 0; i < 10; i += 1) await Promise.resolve();
  await new Promise((r) => setTimeout(r, 0));
};

function loadPage(handlers: Record<string, (args?: Record<string, unknown>) => unknown>) {
  const invoke = vi.fn(async (cmd: string, args?: Record<string, unknown>) => {
    const h = handlers[cmd];
    return h ? h(args) : null;
  });
  (window as unknown as { __TAURI__: unknown }).__TAURI__ = { core: { invoke } };
  const body = /<body>([\s\S]*)<\/body>/.exec(PAGE)?.[1] ?? "";
  const script = /<script>([\s\S]*)<\/script>/.exec(body)?.[1] ?? "";
  document.body.innerHTML = body.replace(/<script>[\s\S]*<\/script>/, "");
  new Function(script)();
  return invoke;
}

afterEach(() => {
  document.body.innerHTML = "";
});

describe("providers welcome view", () => {
  it("offers installed CLIs, shows first-run errors, and seeds on a pick", async () => {
    let record = {
      completed: false,
      seeded_harness: null as string | null,
      seeded_bots: [] as string[],
      errors: ["Could not write the sample workflow /x/code-review.yaml: denied"],
    };
    const invoke = loadPage({
      providers_status: () => [],
      onboarding_status: () => ({
        show_welcome: !record.completed,
        record,
        harnesses: [
          { harness: "claude", label: "Claude Code (claude)", installed: false, signed_in: false },
          { harness: "codex", label: "OpenAI Codex (codex)", installed: true, signed_in: false },
        ],
      }),
      onboarding_choose_harness: (args) => {
        record = {
          completed: true,
          seeded_harness: String(args?.harness),
          seeded_bots: ["bot_main", "bot_reviewer"],
          errors: [],
        };
        return record;
      },
    });
    await flush();
    const welcome = document.getElementById("welcome") as HTMLElement;
    expect(welcome.hidden).toBe(false);
    expect(welcome.textContent).toContain("Sessions");
    expect(document.getElementById("welcome-errors")?.textContent).toContain("sample workflow");

    const btn = (h: string) =>
      document.querySelector<HTMLButtonElement>(
        `[data-harness="${h}"] [data-action="choose-harness"]`,
      );
    expect(btn("claude")?.disabled).toBe(true);
    expect(btn("codex")?.disabled).toBe(false);
    btn("codex")?.click();
    await flush();
    expect(invoke).toHaveBeenCalledWith("onboarding_choose_harness", { harness: "codex" });
    expect(document.getElementById("welcome")?.hidden).toBe(true);
  });

  it("shows loaded models and refreshes them on click", async () => {
    const initialCatalog = {
      refreshed_at_ms: null as number | null,
      refreshing: false,
      providers: [
        {
          provider: "claude",
          label: "Claude Code (claude)",
          source: "builtin",
          refreshed_at_ms: null,
          error: null,
          models: [{ id: "claude-opus-5-5", label: "Claude Opus 5.5", efforts: ["low", "medium", "high"] }],
        },
      ],
    };
    const refreshedCatalog = {
      refreshed_at_ms: 1766670000000,
      refreshing: false,
      providers: [
        {
          provider: "claude",
          label: "Claude Code (claude)",
          source: "live",
          refreshed_at_ms: 1766670000000,
          error: null,
          models: [
            { id: "claude-opus-5-6", label: "Claude Opus 5.6", efforts: ["low", "medium", "high"] },
            { id: "claude-sonnet-5-5", label: "Claude Sonnet 5.5", efforts: ["low", "medium", "high"] },
          ],
        },
      ],
    };
    const invoke = loadPage({
      providers_status: () => [
        {
          provider: "claude",
          display_name: "Claude Code (claude)",
          kind: "cli",
          installed: true,
          signed_in: true,
          methods: [{ id: "setup_token", label: "Sign in with Claude (subscription)" }],
        },
      ],
      onboarding_status: () => ({ show_welcome: false, record: { completed: true }, harnesses: [] }),
      providers_models_status: () => initialCatalog,
      providers_refresh_models: () => refreshedCatalog,
    });
    await flush();

    const card = document.querySelector<HTMLElement>('.card[data-provider="claude"]');
    expect(card?.textContent).toContain("Claude Opus 5.5");

    const refreshBtn = document.querySelector<HTMLButtonElement>('[data-action="refresh-models"]');
    expect(refreshBtn).toBeTruthy();
    refreshBtn?.click();
    await flush();

    expect(invoke).toHaveBeenCalledWith("providers_refresh_models");
    expect(card?.textContent).toContain("Claude Opus 5.6");
    expect(card?.textContent).toContain("Claude Sonnet 5.5");
  });
});
