// Slash commands in the composer: the `/` popup (when it opens, ranking, keys, mouse, ARIA),
// running a command instead of sending it, `/new`, group chats, and images in the draft.
import { fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import {
  MatchTier,
  completedDraft,
  matchCommand,
  parseSlashCommand,
  rankCommands,
  slashQuery,
} from "../src/components/chat/slash-commands.js";
import type { ChatCommandSpec } from "../src/index.js";
import { mountChat, settle, type MountedChat } from "./chat-fixture.js";
import { createTestSdk } from "./harness.js";

const DM = { mode: "dm", botId: "bot_main", projectId: "proj_acme" } as const;

const NEW_DESCRIPTION = "Start a new chat with this Bot (this one stays in the list)";
const LONG_DESCRIPTION =
  "Create or update a scheduled task that runs a prompt at a time you choose, every day or once";

const COMMANDS: ChatCommandSpec[] = [
  { name: "new", description: NEW_DESCRIPTION, takes_args: false },
  { name: "update-config", description: "Change a setting of the app", takes_args: false },
  { name: "setup-api-key", description: "Store an API key for a provider", takes_args: false },
  { name: "reload-skills", description: "Pick up skills that changed on disk", takes_args: false },
  {
    name: "schedule",
    description: LONG_DESCRIPTION,
    args_hint: "<when>",
    badge: "Personal",
    takes_args: true,
  },
  { name: "help", description: "Show help", takes_args: false },
];

/** A host with `commands` for direct chats, none for group chats, and a working `/new`. */
function commandHost(commands: ChatCommandSpec[] = COMMANDS) {
  const sdk = createTestSdk();
  sdk.transport.onInvoke("chat_commands_list", (args) =>
    args?.context === "direct" ? commands : [],
  );
  sdk.transport.onInvoke("chat_command_run", () => ({
    kind: "new_session",
    session_id: "sess_new_2",
    reused: false,
  }));
  sdk.transport.onInvoke("chat_history", (args) =>
    args?.session_id === "sess_new_2"
      ? { session_id: "sess_new_2", messages: [] }
      : {
          session_id: "sess_old_1",
          messages: [
            {
              msg_id: "ev_1",
              sender_kind: "user",
              sender_id: "user",
              sender_name: "You",
              body: "Earlier hello",
              created_at_ms: 1,
              mentions: [],
              task_callback: null,
            },
          ],
        },
  );
  sdk.transport.onInvoke("chat_send_message", () => ({
    session_id: "sess_old_1",
    final_state: "queued",
  }));
  sdk.transport.onInvoke("session_spawn_task", () => ({ session_id: "sess_task_1" }));
  return sdk;
}

function menu(chat: MountedChat): HTMLElement | null {
  return chat.container.querySelector('[data-testid="slash-menu"]');
}

function rows(chat: MountedChat): Array<string | null> {
  return Array.from(chat.container.querySelectorAll('[data-testid="slash-menu"] [role="option"]')).map(
    (row) => row.getAttribute("data-command"),
  );
}

function selected(chat: MountedChat): string | null {
  return (
    chat.container
      .querySelector('[data-testid="slash-menu"] [aria-selected="true"]')
      ?.getAttribute("data-command") ?? null
  );
}

function key(chat: MountedChat, name: string, init: Record<string, unknown> = {}): void {
  fireEvent.keyDown(chat.input(), { key: name, ...init });
}

async function mounted(sdk = commandHost(), props: Parameters<typeof mountChat>[1] = DM) {
  const chat = mountChat(sdk, props);
  await settle();
  return chat;
}

describe("slash command matching", () => {
  it("finds the query only while the caret is in the first word of a draft that starts with /", () => {
    expect(slashQuery("/", 1)).toBe("");
    expect(slashQuery("/ne", 3)).toBe("ne");
    expect(slashQuery("/new hello", 2)).toBe("new");
    expect(slashQuery("/new ", 5)).toBeNull();
    expect(slashQuery("say /new", 8)).toBeNull();
    expect(slashQuery("", 0)).toBeNull();
    expect(slashQuery("/new", 0)).toBeNull();
  });

  it("ranks name matches before description matches, by name within a tier", () => {
    const names = (query: string) => rankCommands(COMMANDS, query).map((m) => m.command.name);
    // Name prefix, name substring, then the descriptions "Pick up…" and "…or update…".
    expect(names("up")).toEqual(["update-config", "setup-api-key", "reload-skills", "schedule"]);
    expect(names("new")[0]).toBe("new");
    expect(names("")).toEqual([
      "help",
      "new",
      "reload-skills",
      "schedule",
      "setup-api-key",
      "update-config",
    ]);
    // Fuzzy: letters in order in the name, then in the description.
    expect(names("rsk")).toEqual(["reload-skills", "schedule"]);
    expect(names("zzz")).toEqual([]);

    const tier = (name: string, query: string) =>
      matchCommand(COMMANDS.find((c) => c.name === name)!, query)?.tier;
    expect(tier("new", "new")).toBe(MatchTier.ExactName);
    expect(tier("update-config", "upd")).toBe(MatchTier.NamePrefix);
    expect(tier("setup-api-key", "api")).toBe(MatchTier.NameWordPrefix);
    expect(tier("setup-api-key", "tup")).toBe(MatchTier.NameSubstring);
    expect(tier("setup-api-key", "sak")).toBe(MatchTier.NameFuzzy);
    expect(tier("reload-skills", "pick")).toBe(MatchTier.DescriptionSubstring);
    expect(tier("help", "shp")).toBe(MatchTier.DescriptionFuzzy);
    expect(matchCommand(COMMANDS[1]!, "UPD")?.highlight).toEqual([0, 1, 2]);
  });

  it("parses a message whose first word is a known command", () => {
    expect(parseSlashCommand("/new", COMMANDS)?.command.name).toBe("new");
    expect(parseSlashCommand("/schedule  every day ", COMMANDS)?.args).toBe("every day");
    expect(parseSlashCommand("/nope hi", COMMANDS)).toBeNull();
    expect(parseSlashCommand("hi /new", COMMANDS)).toBeNull();
    const schedule = COMMANDS[4]!;
    expect(completedDraft(schedule, "/sch")).toBe("/schedule ");
    expect(completedDraft(COMMANDS[0]!, "/ne")).toBe("/new");
  });
});

describe("<ChatPane> slash commands", () => {
  it("opens the popup on / at the start only, and closes it on a space or without the /", async () => {
    const chat = await mounted();
    expect(chat.callsOf("chat_commands_list")[0]).toMatchObject({
      context: "direct",
      bot_id: "bot_main",
      project_id: "proj_acme",
    });

    chat.type("/");
    expect(menu(chat)).toBeTruthy();
    expect(rows(chat)).toHaveLength(COMMANDS.length);
    chat.type("say /");
    expect(menu(chat)).toBeNull();
    chat.type("/new ");
    expect(menu(chat)).toBeNull();
    chat.type("/ne");
    expect(menu(chat)).toBeTruthy();
    chat.type("ne");
    expect(menu(chat)).toBeNull();
    // Nothing matches: no popup.
    chat.type("/zzz");
    expect(menu(chat)).toBeNull();
  });

  it("filters live by name and description, and the tooltip is the full description", async () => {
    const chat = await mounted();
    chat.type("/up");
    expect(rows(chat)).toEqual(["update-config", "setup-api-key", "reload-skills", "schedule"]);
    const schedule = chat.container.querySelector<HTMLElement>('[data-command="schedule"]')!;
    expect(schedule.getAttribute("title")).toBe(LONG_DESCRIPTION);
    expect(schedule.textContent).toContain("Personal");
    expect(schedule.textContent).toContain("<when>");
    // The typed part of the name is marked.
    const hits = Array.from(
      chat.container.querySelectorAll('[data-command="update-config"] .bs-slash-hit'),
    ).map((el) => el.textContent);
    expect(hits).toEqual(["/", "up"]);
  });

  it("moves with the arrows (wrapping), with aria-activedescendant on the textarea", async () => {
    const chat = await mounted();
    chat.type("/up");
    const input = chat.input();
    const list = menu(chat)!;
    expect(list.getAttribute("role")).toBe("listbox");
    expect(input.getAttribute("aria-controls")).toBe(list.id);
    expect(selected(chat)).toBe("update-config");
    const activeId = () => input.getAttribute("aria-activedescendant");
    expect(document.getElementById(activeId()!)?.getAttribute("data-command")).toBe("update-config");

    key(chat, "ArrowDown");
    expect(selected(chat)).toBe("setup-api-key");
    expect(document.getElementById(activeId()!)?.getAttribute("data-command")).toBe("setup-api-key");
    key(chat, "ArrowUp");
    key(chat, "ArrowUp");
    expect(selected(chat)).toBe("schedule");
    key(chat, "ArrowDown");
    expect(selected(chat)).toBe("update-config");
    // A new query starts at the top again.
    key(chat, "ArrowDown");
    chat.type("/upd");
    expect(selected(chat)).toBe("update-config");
  });

  it("completes with Tab, and Enter completes a command that needs text", async () => {
    const chat = await mounted();
    chat.type("/sch");
    key(chat, "Tab");
    expect(chat.input().value).toBe("/schedule ");
    expect(menu(chat)).toBeNull();

    chat.type("/ne");
    key(chat, "Tab");
    expect(chat.input().value).toBe("/new");
    expect(menu(chat)).toBeTruthy();

    chat.type("/sched");
    key(chat, "Enter");
    expect(chat.input().value).toBe("/schedule ");
    expect(chat.callsOf("chat_command_run")).toEqual([]);
    expect(chat.callsOf("chat_send_message")).toEqual([]);
  });

  it("Esc closes the popup and keeps the text; more typing opens it again", async () => {
    const chat = await mounted();
    chat.type("/ne");
    key(chat, "Escape");
    expect(menu(chat)).toBeNull();
    expect(chat.input().value).toBe("/ne");
    chat.type("/new");
    expect(menu(chat)).toBeTruthy();
    // A blur closes it too.
    fireEvent.blur(chat.input());
    expect(menu(chat)).toBeNull();
    fireEvent.focus(chat.input());
    expect(menu(chat)).toBeTruthy();
  });

  it("Enter runs the highlighted command: /new is not sent to the Bot and opens a new chat", async () => {
    const opened: string[] = [];
    const chat = await mounted(commandHost(), { ...DM, onSessionChange: (id) => opened.push(id) });
    await waitFor(() => expect(chat.container.textContent).toContain("Earlier hello"));
    expect(opened).toEqual(["sess_old_1"]);
    chat.type("/ne");
    key(chat, "Enter");
    await waitFor(() =>
      expect(chat.callsOf("chat_command_run")).toEqual([
        {
          name: "new",
          args: "",
          bot_id: "bot_main",
          project_id: "proj_acme",
          session_id: "sess_old_1",
        },
      ]),
    );
    expect(chat.callsOf("chat_send_message")).toEqual([]);
    await waitFor(() => expect(opened).toEqual(["sess_old_1", "sess_new_2"]));
    await waitFor(() => expect(chat.container.querySelector(".bs-empty-stage")).toBeTruthy());
    expect(chat.container.textContent).not.toContain("Earlier hello");
    expect(chat.input().value).toBe("");
    expect(chat.callsOf("chat_history").at(-1)).toMatchObject({ session_id: "sess_new_2" });

    // The next message goes to the new chat.
    chat.send("Hello again");
    await waitFor(() => expect(chat.callsOf("chat_send_message")).toHaveLength(1));
    expect(chat.callsOf("chat_send_message")[0]).toMatchObject({ session_id: "sess_new_2" });

    // The old chat was kept: reopening it shows its transcript, and a message goes to it.
    chat.setProps({ ...DM, sessionId: "sess_old_1" });
    await waitFor(() => expect(chat.container.textContent).toContain("Earlier hello"));
    expect(chat.container.textContent).not.toContain("Hello again");
    chat.send("Back in the old chat");
    await waitFor(() => expect(chat.callsOf("chat_send_message")).toHaveLength(2));
    expect(chat.callsOf("chat_send_message")[1]).toMatchObject({ session_id: "sess_old_1" });
  });

  it("a typed known command runs on Send; an unknown /word is sent as a message", async () => {
    const chat = await mounted();
    chat.send("/new");
    await waitFor(() => expect(chat.callsOf("chat_command_run")).toHaveLength(1));
    expect(chat.callsOf("chat_send_message")).toEqual([]);

    chat.send("/nope do this");
    await waitFor(() => expect(chat.callsOf("chat_send_message")).toHaveLength(1));
    expect(chat.callsOf("chat_send_message")[0]).toMatchObject({ body: "/nope do this" });
    expect(chat.callsOf("chat_command_run")).toHaveLength(1);
  });

  it("a refused command keeps the draft and shows the host's error", async () => {
    const sdk = commandHost();
    sdk.transport.onInvoke("chat_command_run", () => {
      throw new Error("invalid argument: /new takes no arguments");
    });
    const chat = await mounted(sdk);
    chat.send("/new please");
    await waitFor(() => expect(chat.container.textContent).toContain("/new takes no arguments"));
    expect(chat.input().value).toBe("/new please");
    expect(chat.callsOf("chat_send_message")).toEqual([]);
  });

  it("the mouse highlights on hover and runs on click", async () => {
    const chat = await mounted();
    chat.type("/");
    const help = chat.container.querySelector<HTMLElement>('[data-command="help"]')!;
    const fresh = chat.container.querySelector<HTMLElement>('[data-command="new"]')!;
    fireEvent.mouseEnter(fresh);
    expect(selected(chat)).toBe("new");
    fireEvent.mouseEnter(help);
    expect(selected(chat)).toBe("help");
    fireEvent.mouseEnter(fresh);
    fireEvent.click(fresh);
    await waitFor(() =>
      expect(chat.callsOf("chat_command_run")).toEqual([
        expect.objectContaining({ name: "new", args: "" }),
      ]),
    );
  });

  it("⌘Enter keeps starting a background Task while the popup is open", async () => {
    const chat = await mounted();
    chat.type("/help me plan");
    chat.input().setSelectionRange(2, 2);
    fireEvent.select(chat.input());
    expect(menu(chat)).toBeTruthy();
    key(chat, "Enter", { metaKey: true });
    await waitFor(() => expect(chat.callsOf("session_spawn_task")).toHaveLength(1));
    expect(chat.callsOf("chat_command_run")).toEqual([]);
  });

  it("a group chat has no commands and no popup", async () => {
    const sdk = commandHost();
    sdk.transport.onInvoke("group_chat_history", () => []);
    sdk.transport.onInvoke("group_chat_post", () => ({
      msg_id: "msg_1",
      woken_bots: [],
      woken_sessions: [],
      paused_for_turn_limit: false,
      consecutive_bot_turns: 0,
    }));
    const chat = await mounted(sdk, { mode: "group", projectId: "proj_acme" });
    expect(chat.callsOf("chat_commands_list")[0]).toMatchObject({ context: "group" });
    chat.type("/");
    expect(menu(chat)).toBeNull();
    chat.send("/new");
    await waitFor(() => expect(chat.callsOf("group_chat_post")).toHaveLength(1));
    expect(chat.callsOf("chat_command_run")).toEqual([]);
  });

  it("works with images in the draft: the popup opens and /new drops them", async () => {
    const chat = await mounted();
    const file = new File([new Uint8Array([0x89, 0x50, 0x4e, 0x47])], "a.png", { type: "image/png" });
    fireEvent.paste(chat.input(), {
      clipboardData: {
        items: [{ kind: "file", type: file.type, getAsFile: () => file }],
        files: [file],
        types: ["Files"],
        getData: () => "",
      },
    });
    const thumbs = () =>
      chat.container.querySelectorAll('[data-testid="composer-attachments"] [data-attachment-label]');
    expect(thumbs()).toHaveLength(1);
    expect(chat.input().value).toBe("[image 1]");

    chat.type("/ne");
    expect(menu(chat)).toBeTruthy();
    expect(thumbs()).toHaveLength(1);
    key(chat, "Enter");
    await waitFor(() => expect(chat.callsOf("chat_command_run")).toHaveLength(1));
    expect(chat.callsOf("chat_send_message")).toEqual([]);
    await waitFor(() => expect(thumbs()).toHaveLength(0));
    expect(chat.input().value).toBe("");
  });
});
