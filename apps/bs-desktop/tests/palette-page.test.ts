// The trusted Command Palette (`trusted-assets/palette.html`) run in happy-dom with a fake
// Tauri bridge (review-3 U16): Escape closes it, it closes after an action, errors show, and
// a workflow with required inputs asks for them instead of launching with `{}`.
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";

const PAGE = readFileSync(
  resolve(process.cwd(), "apps/bs-desktop/trusted-assets/palette.html"),
  "utf8",
);

type Handler = (args?: Record<string, unknown>) => unknown;

const flush = async () => {
  for (let i = 0; i < 10; i += 1) await Promise.resolve();
  await new Promise((r) => setTimeout(r, 0));
};

const CATALOGS = [
  {
    descriptor: {
      catalog_id: "workflows",
      plugin_id: "plugin-workflows",
      title: "Workflows",
      launch_schema: [
        { name: "project_id", label: "Project", kind: "project", required: false },
        {
          name: "isolate_worktree",
          label: "Isolate",
          kind: "boolean",
          required: false,
          default: true,
        },
      ],
    },
    items: [
      { id: "nightly", title: "Nightly check", inputs: [] },
      {
        id: "review",
        title: "Code review",
        inputs: [{ name: "pr_url", label: "PR URL", kind: "text", required: true }],
      },
    ],
  },
];

const SNAPSHOT = {
  projects: [{ id: "proj_a", name: "Acme" }],
  bots: [{ id: "bot_main", name: "Main", state: "idle", project_id: "proj_a" }],
};

async function loadPage(handlers: Record<string, Handler>) {
  const invoke = vi.fn(async (cmd: string, args?: Record<string, unknown>) => {
    const h = handlers[cmd];
    return h ? h(args) : null;
  });
  (window as unknown as { __TAURI__: unknown }).__TAURI__ = { core: { invoke } };
  const body = /<body>([\s\S]*)<\/body>/.exec(PAGE)?.[1] ?? "";
  const script = /<script>([\s\S]*)<\/script>/.exec(body)?.[1] ?? "";
  document.body.innerHTML = body.replace(/<script>[\s\S]*<\/script>/, "");
  new Function(script)();
  await flush();
  return invoke;
}

const BASE: Record<string, Handler> = {
  catalog_list: () => CATALOGS,
  skin_list_available: () => [],
  world_get_snapshot: () => SNAPSHOT,
  skin_trust_status: () => null,
};

function typeQuery(text: string) {
  const q = document.getElementById("query") as HTMLInputElement;
  q.value = text;
  q.dispatchEvent(new Event("input"));
}

function key(k: string) {
  window.dispatchEvent(new KeyboardEvent("keydown", { key: k }));
}

const calls = (invoke: ReturnType<typeof vi.fn>, cmd: string) =>
  invoke.mock.calls.filter((c) => c[0] === cmd);

afterEach(() => {
  document.body.innerHTML = "";
});

describe("command palette", () => {
  it("Escape hides the palette", async () => {
    const invoke = await loadPage({ ...BASE });
    key("Escape");
    await flush();
    expect(calls(invoke, "palette_hide").length).toBe(1);
  });

  it("launches a workflow without required inputs with its defaults, then closes", async () => {
    const invoke = await loadPage({ ...BASE, catalog_launch: () => ({ session_id: "s1" }) });
    typeQuery("nightly");
    key("Enter");
    await flush();
    const launch = calls(invoke, "catalog_launch")[0]?.[1];
    expect(launch).toMatchObject({
      catalog_id: "workflows",
      item_id: "nightly",
      params: { isolate_worktree: true },
    });
    expect(calls(invoke, "palette_hide").length).toBe(1);
  });

  it("asks for required inputs before launching", async () => {
    const invoke = await loadPage({ ...BASE, catalog_launch: () => ({ session_id: "s1" }) });
    typeQuery("code review");
    key("Enter");
    await flush();
    expect(calls(invoke, "catalog_launch").length).toBe(0);
    const form = document.getElementById("form") as HTMLFormElement;
    expect(form.hidden).toBe(false);

    // Submitting empty shows an error and does not launch.
    form.dispatchEvent(new Event("submit", { cancelable: true }));
    await flush();
    expect(calls(invoke, "catalog_launch").length).toBe(0);
    expect(document.getElementById("error")?.textContent).toContain("PR URL");

    (form.elements.namedItem("pr_url") as HTMLInputElement).value = "https://x/pr/1";
    form.dispatchEvent(new Event("submit", { cancelable: true }));
    await flush();
    expect(calls(invoke, "catalog_launch")[0]?.[1]).toMatchObject({
      item_id: "review",
      params: { pr_url: "https://x/pr/1", isolate_worktree: true },
    });
    expect(calls(invoke, "palette_hide").length).toBe(1);
  });

  it("shows a failed action and stays open", async () => {
    const invoke = await loadPage({
      ...BASE,
      catalog_launch: () => {
        throw new Error("workflow `nightly` failed to start");
      },
    });
    typeQuery("nightly");
    key("Enter");
    await flush();
    expect(document.getElementById("error")?.textContent).toContain("failed to start");
    expect(calls(invoke, "palette_hide").length).toBe(0);
  });

  it("messages a bot from an inline form with the host's argument names", async () => {
    const invoke = await loadPage({ ...BASE, chat_send_message: () => ({ session_id: "s" }) });
    typeQuery("message main");
    key("Enter");
    await flush();
    const form = document.getElementById("form") as HTMLFormElement;
    (form.elements.namedItem("body") as HTMLTextAreaElement).value = "hello";
    form.dispatchEvent(new Event("submit", { cancelable: true }));
    await flush();
    expect(calls(invoke, "chat_send_message")[0]?.[1]).toEqual({
      bot_id: "bot_main",
      project_id: "proj_a",
      session_id: null,
      body: "hello",
    });
    // Escape in a form goes back to the list first.
    await loadPage({ ...BASE });
    typeQuery("message main");
    key("Enter");
    await flush();
    key("Escape");
    await flush();
    expect((document.getElementById("form") as HTMLFormElement).hidden).toBe(true);
  });
});
