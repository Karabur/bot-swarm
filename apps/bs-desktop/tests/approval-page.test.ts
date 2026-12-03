// The trusted approval page (`trusted-assets/approval.html`) run in happy-dom with a fake
// Tauri bridge: a decision disables its buttons while it runs and shows a failure with a
// "review again" hint instead of looking stuck (review-3 U8).
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";

const PAGE = readFileSync(
  resolve(process.cwd(), "apps/bs-desktop/trusted-assets/approval.html"),
  "utf8",
);

type Handler = (args?: Record<string, unknown>) => unknown;

function deferred<T>() {
  let resolveFn!: (v: T) => void;
  let rejectFn!: (e: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolveFn = res;
    rejectFn = rej;
  });
  return { promise, resolve: resolveFn, reject: rejectFn };
}

const flush = async () => {
  for (let i = 0; i < 10; i += 1) await Promise.resolve();
  await new Promise((r) => setTimeout(r, 0));
};

function loadPage(handlers: Record<string, Handler>) {
  const invoke = vi.fn(async (cmd: string, args?: Record<string, unknown>) => {
    const h = handlers[cmd];
    return h ? h(args) : [];
  });
  (window as unknown as { __TAURI__: unknown }).__TAURI__ = { core: { invoke } };
  const body = /<body>([\s\S]*)<\/body>/.exec(PAGE)?.[1] ?? "";
  const script = /<script>([\s\S]*)<\/script>/.exec(body)?.[1] ?? "";
  document.body.innerHTML = body.replace(/<script>[\s\S]*<\/script>/, "");
  new Function(script)();
  return invoke;
}

const PACKAGE_ITEM = {
  req_id: "01J00000000000000000000000",
  target_package_id: "local.skin-x",
  rationale: "change colors",
  diff_text: "+a\n-b",
  permission_delta: {},
  requires_touchid: true,
  bot_id: null,
  session_id: null,
  created_at_ms: 1,
};

const CONFIG_ITEM = {
  kind: "bot",
  project_id: "p1",
  bot_id: "b1",
  name: "Bot One",
  config_path: "/x/bot.toml",
  sha256: "abc",
  previously_trusted: true,
  trigger_count: 0,
  context_mount_count: 0,
  parse_error: null,
  content: "name = 'Bot One'",
};

function buttonsOf(rootId: string) {
  return [...document.querySelectorAll(`#${rootId} .actions button`)] as HTMLButtonElement[];
}

afterEach(() => {
  document.body.innerHTML = "";
});

describe("approval page decisions", () => {
  it("disables the buttons while resolving and shows a failed approval with a review-again hint", async () => {
    const pending = deferred<unknown>();
    let listCalls = 0;
    const invoke = loadPage({
      approval_list_pending: () => {
        listCalls += 1;
        return [PACKAGE_ITEM];
      },
      approval_resolve: () => pending.promise,
    });
    await flush();
    expect(listCalls).toBe(1);
    const [reject, approve] = buttonsOf("queue");
    expect(approve.textContent).toBe("Approve (TouchID)");

    approve.click();
    await flush();
    expect(reject.disabled).toBe(true);
    expect(approve.disabled).toBe(true);
    expect(invoke).toHaveBeenCalledWith("approval_resolve", {
      req_id: PACKAGE_ITEM.req_id,
      approved: true,
      note: null,
    });

    // The TouchID prompt takes the focus and gives it back: the card is not rebuilt.
    window.dispatchEvent(new Event("focus"));
    await flush();
    expect(listCalls).toBe(1);

    pending.reject("TouchID authentication was cancelled");
    await flush();
    const err = document.querySelector("#queue .cfg-error");
    expect(err?.textContent).toContain("TouchID authentication was cancelled");
    expect(err?.textContent).toContain("review it again");
    expect(approve.isConnected).toBe(true);
    expect(approve.disabled).toBe(false);
    expect(reject.disabled).toBe(false);

    // "Review again" reloads the queue.
    (document.querySelector("#queue button.review-again") as HTMLButtonElement).click();
    await flush();
    expect(listCalls).toBe(2);
  });

  it("reloads the queue after a successful decision", async () => {
    let items: unknown[] = [PACKAGE_ITEM];
    loadPage({
      approval_list_pending: () => items,
      approval_resolve: () => {
        items = [];
        return { status: "rejected" };
      },
    });
    await flush();
    buttonsOf("queue")[0].click();
    await flush();
    expect(document.querySelector("#queue")?.textContent).toContain("No pending package changes.");
  });

  it("shows a failed config trust decision with the hint and enables the buttons again", async () => {
    loadPage({
      config_trust_list_pending: () => [CONFIG_ITEM],
      config_trust_resolve: () => Promise.reject("the file changed since it was shown"),
    });
    await flush();
    const [, trust] = buttonsOf("config-trust");
    trust.click();
    await flush();
    const err = document.querySelector("#config-trust .cfg-error");
    expect(err?.textContent).toContain("the file changed since it was shown");
    expect(err?.textContent).toContain("review it again");
    expect(trust.disabled).toBe(false);
  });

  it("shows a failed workflow decision with the hint", async () => {
    loadPage({
      workflow_approvals_list: () => [
        {
          session_id: "s1",
          step_id: "st",
          workflow_id: "wf",
          run_id: "r1",
          prompt: "ok?",
          project_id: null,
          bot_id: null,
          waiting_since_ms: 1,
        },
      ],
      workflow_approval_resolve: () => Promise.reject("step is no longer waiting"),
    });
    await flush();
    const [deny] = buttonsOf("workflow-approvals");
    deny.click();
    await flush();
    const err = document.querySelector("#workflow-approvals .cfg-error");
    expect(err?.textContent).toContain("step is no longer waiting");
    expect(err?.textContent).toContain("Review again");
    expect(deny.disabled).toBe(false);
  });
});
