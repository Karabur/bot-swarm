import { act } from "@testing-library/react";
import type { ApprovalsState, BotId, ProjectId } from "../src/types.js";
import { createTestSdk, type TestSdk } from "./harness.js";
import { twoProjectSnapshot } from "./projects-fixture.js";

export interface ChatRow {
  session_id: string;
  project_id: string | null;
  title: string;
  last_text?: string | null;
  last_from_user?: boolean;
  created_at_ms: number;
  updated_at_ms: number;
  finished_at_ms?: number | null;
}

export function chat(session_id: string, project_id: string | null, title: string, at: number, finished = false): ChatRow {
  return {
    session_id,
    project_id,
    title,
    created_at_ms: at,
    updated_at_ms: at,
    finished_at_ms: finished ? at : null,
  };
}

/**
 * Two Projects, three Bots and no running work. Main has two topics in Acme Billing, one in
 * General and a finished one; Writer has one in Beta Launch and one in Acme Billing.
 * `chat_command_run` (`/new`), `chat_finish` and `chat_rename` change the lists as the host does.
 */
export function crewSdk(): TestSdk {
  const sdk = createTestSdk();
  act(() => sdk.store.loadSnapshot({ ...twoProjectSnapshot(), sessions: [], subagents: [], recent_flows: [] }));
  const chats: Record<BotId, ChatRow[]> = {
    bot_main: [
      chat("sess_tax", "proj_acme", "Fix the tax rounding", 50),
      chat("sess_sdk", "proj_acme", "Upgrade the SDK", 20),
      chat("sess_free", null, "Plan my day", 60),
      chat("sess_old", "proj_acme", "Remove old exports", 5, true),
    ],
    bot_writer: [
      chat("sess_post", "proj_beta", "Draft the announcement", 40),
      chat("sess_doc", "proj_acme", "Billing guide", 30),
    ],
  };
  Object.assign(chats.bot_main![0]!, { last_text: "The rounding is fixed.", last_from_user: false });
  Object.assign(chats.bot_main![1]!, { last_text: "Use the new version", last_from_user: true });
  sdk.transport.onInvoke("chat_list", (args) => chats[String(args?.bot_id)] ?? []);
  sdk.transport.onInvoke("chat_history", (args) => ({ session_id: args?.session_id ?? null, messages: [] }));
  sdk.transport.onInvoke("chat_command_run", (args) => {
    const bot = String(args?.bot_id);
    const made = chat("sess_new", (args?.project_id as ProjectId | null) ?? null, "New chat", 99);
    chats[bot] = [made, ...(chats[bot] ?? [])];
    return { kind: "new_session", session_id: made.session_id, reused: false };
  });
  sdk.transport.onInvoke("chat_finish", (args) => {
    for (const row of Object.values(chats).flat()) {
      if (row.session_id === args?.session_id) row.finished_at_ms = 100;
    }
    return null;
  });
  sdk.transport.onInvoke("chat_rename", (args) => {
    for (const row of Object.values(chats).flat()) {
      if (row.session_id === args?.session_id) row.title = String(args.title) || "Automatic title";
    }
    return null;
  });
  return sdk;
}

/** The host says what waits for the user's decision. */
export function announceWaiting(sdk: TestSdk, owners: Array<[BotId | null, ProjectId | null]>): void {
  const waiting = owners.map(([bot_id, project_id], n) => ({
    key: `config:${n}`,
    kind: "config" as const,
    bot_id,
    project_id,
  }));
  act(() => sdk.transport.emitEvent("bs://approvals", { waiting } satisfies ApprovalsState));
}
