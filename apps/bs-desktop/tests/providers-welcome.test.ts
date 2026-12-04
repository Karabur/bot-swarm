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
});
