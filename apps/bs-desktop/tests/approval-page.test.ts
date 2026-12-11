// The trusted approval panel page (`trusted-assets/approval.html`) run in happy-dom with a
// fake Tauri bridge. It shows only the items whose keys Core names for the open slot. A
// decision disables its buttons while it runs and shows a failure with a "review again" hint
// instead of looking stuck (review-3 U8). A click cannot approve just after the panel moved.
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

/** The listener of `bs://approval-panel` that the page registered. */
let panelEvent: (event: { payload: { moved: boolean } }) => void = () => {};

/**
 * Loads the page. `keys` are the items Core names for the open slot; `busy` mirrors what the
 * page told Core with `approval_panel_set_busy`.
 */
function loadPage(handlers: Record<string, Handler>, keys: string[]) {
  let busy = false;
  const core: Record<string, Handler> = {
    approval_panel_view: () => ({ context: "Bot One · Project P", keys, busy }),
    approval_panel_set_busy: (args) => {
      busy = Boolean(args?.busy);
      return null;
    },
    approval_panel_set_height: () => null,
    ...handlers,
  };
  const invoke = vi.fn(async (cmd: string, args?: Record<string, unknown>) => {
    const h = core[cmd];
    return h ? h(args) : [];
  });
  (window as unknown as { __TAURI__: unknown }).__TAURI__ = {
    core: { invoke },
    event: {
      listen: (_name: string, cb: typeof panelEvent) => {
        panelEvent = cb;
        return Promise.resolve(() => {});
      },
    },
  };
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
};

const PACKAGE_KEY = `package:${PACKAGE_ITEM.req_id}`;
const CONFIG_KEY = `config:${CONFIG_ITEM.config_path}:${CONFIG_ITEM.sha256}`;
const SELF_UPDATE_KEY = `self-update:${SELF_UPDATE_VIEW.request.id}`;

const ACCESS_REQUEST = {
  id: "areq_1",
  session_id: "s1",
  bot_id: "b1",
  project_id: "p1",
  source: "bot",
  kind: "network_host",
  summary: "Network access to api.example.com",
  reason: "I need <b>docs</b>",
  status: "pending",
  grant_scope: null,
  scopes: ["once", "session", "bot"],
  created_at_ms: 1,
  resolved_at_ms: null,
};

function row(key: string): HTMLElement {
  return document.querySelector(`details.item[data-key="${key}"]`) as HTMLElement;
}

function buttonsOf(key: string) {
  return [...row(key).querySelectorAll(".actions button")] as HTMLButtonElement[];
}

afterEach(() => {
  document.body.innerHTML = "";
  document.body.className = "";
  vi.useRealTimers();
});

describe("approval panel", () => {
  it("shows only the items of the open slot, as closed rows, with the context from Core", async () => {
    const other = { ...PACKAGE_ITEM, req_id: "01J0000000000000000000000X" };
    const invoke = loadPage(
      {
        approval_list_pending: () => [PACKAGE_ITEM, other],
        config_trust_list_pending: () => [CONFIG_ITEM],
      },
      [PACKAGE_KEY],
    );
    await flush();
    const rows = [...document.querySelectorAll("details.item")] as HTMLDetailsElement[];
    expect(rows.map((r) => r.dataset.key)).toEqual([PACKAGE_KEY]);
    expect(rows[0].open).toBe(false);
    expect(rows[0].querySelector(".item-kind")?.textContent).toBe("Package change");
    expect(rows[0].querySelector(".item-title")?.textContent).toContain("local.skin-x");
    expect(document.getElementById("context")?.textContent).toBe("Bot One · Project P");
    // The page tells Core how high its content is.
    expect(invoke).toHaveBeenCalledWith("approval_panel_set_height", expect.anything());
  });

  it("keeps a row and its note when the list changes, and drops a row that no longer waits", async () => {
    const keys = [PACKAGE_KEY];
    let configs: unknown[] = [];
    loadPage(
      { approval_list_pending: () => [PACKAGE_ITEM], config_trust_list_pending: () => configs },
      keys,
    );
    await flush();
    const note = row(PACKAGE_KEY).querySelector("textarea") as HTMLTextAreaElement;
    note.value = "half a thought";

    configs = [CONFIG_ITEM];
    keys.push(CONFIG_KEY);
    panelEvent({ payload: { moved: false } });
    await flush();
    expect(row(CONFIG_KEY)).not.toBeNull();
    expect((row(PACKAGE_KEY).querySelector("textarea") as HTMLTextAreaElement).value).toBe(
      "half a thought",
    );

    keys.splice(0, 1);
    panelEvent({ payload: { moved: false } });
    await flush();
    expect(row(PACKAGE_KEY)).toBeNull();
    expect(row(CONFIG_KEY)).not.toBeNull();
  });

  it("ignores an approve click just after the panel moved, and takes it after it settled", async () => {
    vi.useFakeTimers();
    const invoke = loadPage(
      { approval_list_pending: () => [PACKAGE_ITEM], approval_resolve: () => ({ status: "approved" }) },
      [PACKAGE_KEY],
    );
    await vi.advanceTimersByTimeAsync(10);
    const [, approve] = buttonsOf(PACKAGE_KEY);

    panelEvent({ payload: { moved: true } });
    await vi.advanceTimersByTimeAsync(10);
    expect(document.body.classList.contains("settling")).toBe(true);
    approve.click();
    await vi.advanceTimersByTimeAsync(10);
    expect(invoke).not.toHaveBeenCalledWith("approval_resolve", expect.anything());

    await vi.advanceTimersByTimeAsync(800);
    expect(document.body.classList.contains("settling")).toBe(false);
    approve.click();
    await vi.advanceTimersByTimeAsync(10);
    expect(invoke).toHaveBeenCalledWith("approval_resolve", expect.objectContaining({ approved: true }));
  });

  it("does not approve from the keyboard", async () => {
    loadPage({ approval_list_pending: () => [PACKAGE_ITEM] }, [PACKAGE_KEY]);
    await flush();
    const [reject, approve] = buttonsOf(PACKAGE_KEY);
    for (const key of ["Enter", " "]) {
      const onApprove = new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true });
      approve.dispatchEvent(onApprove);
      expect(onApprove.defaultPrevented).toBe(true);
      const onReject = new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true });
      reject.dispatchEvent(onReject);
      expect(onReject.defaultPrevented).toBe(false);
    }
  });

  it("disables the buttons while resolving and shows a failed approval with a review-again hint", async () => {
    const pending = deferred<unknown>();
    let listCalls = 0;
    const invoke = loadPage(
      {
        approval_list_pending: () => {
          listCalls += 1;
          return [PACKAGE_ITEM];
        },
        approval_resolve: () => pending.promise,
      },
      [PACKAGE_KEY],
    );
    await flush();
    expect(listCalls).toBe(1);
    const [reject, approve] = buttonsOf(PACKAGE_KEY);
    expect(approve.textContent).toBe("Approve (TouchID)");

    approve.click();
    await flush();
    expect(reject.disabled).toBe(true);
    expect(approve.disabled).toBe(true);
    expect(invoke).toHaveBeenCalledWith("approval_panel_set_busy", { busy: true });
    expect(invoke).toHaveBeenCalledWith("approval_resolve", {
      req_id: PACKAGE_ITEM.req_id,
      approved: true,
      note: null,
    });

    // The list changes while the decision runs (or the TouchID prompt moves the focus): the
    // card is not rebuilt.
    panelEvent({ payload: { moved: false } });
    await flush();
    expect(listCalls).toBe(1);
    expect(approve.isConnected).toBe(true);

    pending.reject("TouchID authentication was cancelled");
    await flush();
    const err = row(PACKAGE_KEY).querySelector(".cfg-error");
    expect(err?.textContent).toContain("TouchID authentication was cancelled");
    expect(err?.textContent).toContain("review it again");
    expect(approve.isConnected).toBe(true);
    expect(approve.disabled).toBe(false);
    expect(reject.disabled).toBe(false);

    // "Review again" reloads the list and ends the busy state.
    (row(PACKAGE_KEY).querySelector("button.review-again") as HTMLButtonElement).click();
    await flush();
    expect(listCalls).toBe(2);
    expect(invoke).toHaveBeenCalledWith("approval_panel_set_busy", { busy: false });
  });

  it("reloads the list after a successful decision", async () => {
    let items: unknown[] = [PACKAGE_ITEM];
    loadPage(
      {
        approval_list_pending: () => items,
        approval_resolve: () => {
          items = [];
          return { status: "rejected" };
        },
      },
      [PACKAGE_KEY],
    );
    await flush();
    buttonsOf(PACKAGE_KEY)[0].click();
    await flush();
    expect(row(PACKAGE_KEY)).toBeNull();
    expect(document.querySelector("#items")?.textContent).toContain("Nothing waits here.");
  });

  it("shows a failed config trust decision with the hint and enables the buttons again", async () => {
    loadPage(
      {
        config_trust_list_pending: () => [CONFIG_ITEM],
        config_trust_resolve: () => Promise.reject("the file changed since it was shown"),
      },
      [CONFIG_KEY],
    );
    await flush();
    const [, trust] = buttonsOf(CONFIG_KEY);
    trust.click();
    await flush();
    const err = row(CONFIG_KEY).querySelector(".cfg-error:not(:empty)");
    expect(err?.textContent).toContain("the file changed since it was shown");
    expect(err?.textContent).toContain("review it again");
    expect(trust.disabled).toBe(false);
  });

  it("shows a failed workflow decision with the hint", async () => {
    loadPage(
      {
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
      },
      ["workflow:r1/st"],
    );
    await flush();
    const [deny] = buttonsOf("workflow:r1/st");
    deny.click();
    await flush();
    const err = row("workflow:r1/st").querySelector(".cfg-error");
    expect(err?.textContent).toContain("step is no longer waiting");
    expect(err?.textContent).toContain("Review again");
    expect(deny.disabled).toBe(false);
  });

  it("shows an access request with the Bot's reason as text, and answers it with the chosen scope", async () => {
    let requests: unknown[] = [ACCESS_REQUEST];
    const invoke = loadPage(
      {
        access_requests_pending: () => requests,
        access_resolve: () => {
          requests = [];
          return { ...ACCESS_REQUEST, status: "approved" };
        },
      },
      ["access:areq_1"],
    );
    await flush();
    const item = row("access:areq_1");
    expect(item.querySelector(".item-kind")?.textContent).toBe("Access request");
    expect(item.textContent).toContain("Network access to api.example.com");
    expect(item.querySelector("blockquote b")).toBeNull();
    expect(item.querySelector("blockquote")?.textContent).toBe("I need <b>docs</b>");
    const select = item.querySelector("select") as HTMLSelectElement;
    expect([...select.options].map((o) => o.value)).toEqual(["once", "session", "bot"]);
    select.value = "session";
    const [, allow] = buttonsOf("access:areq_1");
    allow.click();
    await flush();
    expect(invoke).toHaveBeenCalledWith("access_resolve", {
      request_id: "areq_1",
      approve: true,
      scope: "session",
    });
    expect(row("access:areq_1")).toBeNull();
  });

  it("shows a self-update with its sensitive areas, removed commits and diff as text", async () => {
    loadPage({ self_update_list: () => [SELF_UPDATE_VIEW] }, [SELF_UPDATE_KEY]);
    await flush();
    const root = row(SELF_UPDATE_KEY);
    expect(root.querySelector(".item-kind")?.textContent).toBe("Self-update");
    // The Bot's words and the diff are text, never markup.
    expect(root.querySelector(".item-title b")).toBeNull();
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
    const [, approve] = buttonsOf(SELF_UPDATE_KEY);
    expect(approve.textContent).toBe("Approve, install and restart");
  });

  it("keeps the self-update card with the result after an approval, although it no longer waits", async () => {
    const keys = [SELF_UPDATE_KEY];
    const invoke = loadPage(
      {
        self_update_list: () => [SELF_UPDATE_VIEW],
        self_update_resolve: () => ({
          status: "installed",
          restarting: true,
          message: "Installed build X. Bot Swarm restarts now.",
        }),
      },
      keys,
    );
    await flush();
    const [reject, approve] = buttonsOf(SELF_UPDATE_KEY);
    approve.click();
    await flush();
    expect(invoke).toHaveBeenCalledWith("self_update_resolve", {
      request_id: SELF_UPDATE_VIEW.request.id,
      approved: true,
      note: null,
    });
    // Core no longer lists the request, and the panel stays busy: the card stays.
    keys.length = 0;
    panelEvent({ payload: { moved: false } });
    await flush();
    expect(row(SELF_UPDATE_KEY).querySelector(".su-status.done")?.textContent).toContain(
      "Bot Swarm restarts now",
    );
    expect(invoke).not.toHaveBeenCalledWith("approval_panel_set_busy", { busy: false });
    // The decision is made: the buttons stay off until the app restarts.
    expect(approve.disabled).toBe(true);
    expect(reject.disabled).toBe(true);
  });

  it("shows a failed self-update install as the end, with no second decision", async () => {
    const keys = [SELF_UPDATE_KEY];
    loadPage(
      {
        self_update_list: () => [SELF_UPDATE_VIEW],
        self_update_resolve: () => ({
          status: "closed",
          restarting: false,
          message:
            "This self-update no longer waits for a decision. It was approved, but the install failed. Nothing changed.",
        }),
      },
      keys,
    );
    await flush();
    const [reject, approve] = buttonsOf(SELF_UPDATE_KEY);
    approve.click();
    await flush();
    // Core no longer lists the request, and the panel stays busy: the card stays.
    keys.length = 0;
    panelEvent({ payload: { moved: false } });
    await flush();
    const root = row(SELF_UPDATE_KEY);
    expect(root.querySelector(".cfg-error")?.textContent).toContain("the install failed");
    expect(root.querySelector(".review-hint")).toBeNull();
    expect(root.querySelector(".su-status")?.textContent).toBe("");
    expect(approve.disabled).toBe(true);
    expect(reject.disabled).toBe(true);
  });
});
