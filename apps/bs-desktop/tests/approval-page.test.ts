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

const SELF_UPDATE_VIEW = {
  request: {
    id: "sup_01j0000000000000000000000a",
    status: "pending_approval",
    summary: "Adds a <b>thing</b>",
    bot_id: "bot_main",
    branch: "bs/main/thing-1",
    commit: "abcdef0123456789abcdef0123456789abcdef01",
    base_build_id: "0.1.0+1111111-20261201T100000Z",
    base_commit: "1111111111111111111111111111111111111111",
    build_id: "0.1.0+abcdef0-debug-20261208T100000Z",
    build_seconds: 61,
    commits: [{ sha: "abcdef0", subject: "feat: add a thing" }],
    reverts: [{ sha: "2222222", subject: "fix: older fix" }],
    files: [
      { path: "crates/bs-sandbox/src/policy.rs", status: "M", additions: 3, deletions: 1 },
      { path: "docs/logo.png", status: "A", additions: null, deletions: null },
    ],
    flags: [
      {
        kind: "security",
        title: "Security code",
        paths: ["crates/bs-sandbox/src/policy.rs"],
      },
    ],
    warnings: ["The running build has 1 commit(s) that this update does not contain."],
    message: null,
  },
  diff: "--- a/x\n+++ b/x\n@@ -1 +1 @@\n-old\n+<script>new</script>",
  diff_truncated: false,
  log_tail: "Finished `dev` profile",
  needs_touch_id: true,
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
  it("shows a self-update with its sensitive areas, removed commits and diff as text", async () => {
    loadPage({ self_update_list: () => [SELF_UPDATE_VIEW] });
    await flush();
    const root = document.querySelector("#self-updates") as HTMLElement;
    expect(root.textContent).toContain("Self-update of Bot Swarm waiting for your approval");
    // The Bot's words and the diff are text, never markup.
    expect(root.querySelector(".su-summary b")).toBeNull();
    expect(root.querySelector(".su-summary")?.textContent).toContain("Adds a <b>thing</b>");
    expect(root.querySelector("pre.diff script")).toBeNull();
    expect(root.querySelector("pre.diff")?.textContent).toContain("<script>new</script>");
    expect(root.querySelector(".su-box.sensitive")?.textContent).toContain("Security code");
    expect(root.querySelector(".su-box.sensitive")?.textContent).toContain(
      "crates/bs-sandbox/src/policy.rs",
    );
    expect(root.querySelector(".su-box.warning")?.textContent).toContain("does not contain");
    expect(root.textContent).toContain("Commits of the running build that this update removes (1)");
    expect(root.textContent).toContain("fix: older fix");
    expect(root.textContent).toContain("(binary)");
    const [, approve] = buttonsOf("self-updates");
    expect(approve.textContent).toBe("Approve, install and restart (TouchID)");
  });

  it("keeps the self-update card with the result after an approval, and reloads after a reject", async () => {
    let items: unknown[] = [SELF_UPDATE_VIEW];
    const invoke = loadPage({
      self_update_list: () => items,
      self_update_resolve: (args) => {
        if (args?.approved) {
          return { status: "installed", restarting: true, message: "Installed build X. Bot Swarm restarts now." };
        }
        items = [];
        return { status: "rejected", restarting: false, message: "Rejected." };
      },
    });
    await flush();
    const [reject, approve] = buttonsOf("self-updates");
    approve.click();
    await flush();
    expect(invoke).toHaveBeenCalledWith("self_update_resolve", {
      request_id: SELF_UPDATE_VIEW.request.id,
      approved: true,
      note: null,
    });
    expect(document.querySelector("#self-updates .su-status.done")?.textContent).toContain(
      "Bot Swarm restarts now",
    );
    // The decision is made: the buttons stay off until the app restarts.
    expect(approve.disabled).toBe(true);
    expect(reject.disabled).toBe(true);
  });

  it("shows a failed self-update install and lets the user review again", async () => {
    let items: unknown[] = [SELF_UPDATE_VIEW];
    loadPage({
      self_update_list: () => items,
      self_update_resolve: (args) => {
        if (args?.approved) return Promise.reject("The install failed. Nothing changed.");
        items = [];
        return { status: "rejected", restarting: false, message: "Rejected." };
      },
    });
    await flush();
    const [reject, approve] = buttonsOf("self-updates");
    approve.click();
    await flush();
    const err = document.querySelector("#self-updates .cfg-error");
    expect(err?.textContent).toContain("The install failed. Nothing changed.");
    expect(approve.disabled).toBe(false);

    reject.click();
    await flush();
    expect(document.querySelector("#self-updates")?.children.length).toBe(0);
  });
});
