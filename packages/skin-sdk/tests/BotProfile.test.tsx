// The profile of a Bot on the right side, and the picker of its face.
import { act, fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { describeRoutine } from "../src/components/bot-editor/triggers.js";
import { BotProfile } from "../src/components/crew/BotProfile.js";
import type { AccessGrantView, BotWorkspaceFiles, TriggerSpec } from "../src/types.js";
import { faceOf, drawnFace } from "../src/ui/BotFace.js";
import { crewSdk } from "./crew-fixture.js";
import { callsOf, hostResult, need, renderWithSdk } from "./harness.js";

async function renderProfile(botId = "bot_writer") {
  const sdk = crewSdk();
  const files: BotWorkspaceFiles = {
    ...hostResult<BotWorkspaceFiles>("bot_read_workspace"),
    bot_id: botId,
    soul_md: "Kind and short.",
    recent_memories: [
      { file_name: "2-style.md", content: "# House style\n\nShort sentences." },
      { file_name: "1-name.md", content: "The user is called Anton" },
    ],
  };
  sdk.transport.onInvoke("bot_read_workspace", () => structuredClone(files));
  sdk.transport.onInvoke("bot_save_workspace", (args) => {
    files.soul_md = String(args?.soul_md);
    return { bot_id: botId, sha256: "aa", workspace_path: "/w", pending_config_trust: false };
  });
  const grant = hostResult<AccessGrantView[]>("bot_grants_list")[0]!;
  let grants: AccessGrantView[] = [
    { ...grant, id: "own", scope: "bot", scope_id: botId, summary: "Read files in /notes" },
    { ...grant, id: "topic", scope: "session", scope_id: "sess_post", summary: "Connect to a.example" },
    { ...grant, id: "all", scope: "global", scope_id: "", summary: "Connect to b.example" },
  ];
  sdk.transport.onInvoke("bot_grants_list", () => grants);
  sdk.transport.onInvoke("bot_grant_take_back", (args) => {
    grants = grants.filter((g) => g.id !== args?.grant_id);
    return true;
  });
  const onOpenDetails = vi.fn();
  const topics = [
    {
      botId,
      projectId: "proj_beta",
      sessionId: "sess_post",
      title: "Draft the announcement",
      lastText: null,
      lastFromUser: false,
      sign: null,
      busy: false,
      updatedAt: 1,
      finished: false,
    },
  ];
  const view = renderWithSdk(<BotProfile botId={botId} topics={topics} onOpenDetails={onOpenDetails} />, sdk);
  await waitFor(() => expect(view.container.querySelector("[data-grant]")).not.toBeNull());
  await waitFor(() => expect(view.container.querySelector("[data-memory]")).not.toBeNull());
  return {
    ...view,
    sdk,
    onOpenDetails,
    click: (selector: string) => fireEvent.click(need(view.container, selector)),
    row: (selector: string) => view.container.querySelector(selector),
  };
}

describe("<BotProfile>", () => {
  it("reads like a page about a person, in plain words", async () => {
    const page = await renderProfile();
    const text = page.container.textContent ?? "";
    for (const part of ["Who they are", "How they work", "Projects", "What they remember", "What they may do"]) {
      expect(text).toContain(part);
    }
    expect(text).toContain("Every weekday at 9:00");
    expect(need(page.container, '[data-grant="topic"]').textContent).toContain("Draft the announcement");
    page.click('[data-action="open-bot-details"]');
    expect(page.onOpenDetails).toHaveBeenCalledWith("bot_writer");
  });

  it("changes a text in place, keeps the rest of the workspace, and keeps a text that is not saved", async () => {
    const page = await renderProfile();
    page.click('[aria-label="Edit: Who they are"]');
    const area = () => need<HTMLTextAreaElement>(page.container, 'textarea[aria-label="Who they are"]');
    expect(area().value).toBe("Kind and short.");
    fireEvent.change(area(), { target: { value: "Kind, short and exact." } });

    // Another profile and back: the text is still in the field.
    page.rerender(<BotProfile botId="bot_main" topics={[]} />);
    page.rerender(<BotProfile botId="bot_writer" topics={[]} />);
    await waitFor(() => expect(area().value).toBe("Kind, short and exact."));

    page.click('[data-action="save-text"]');
    await waitFor(() => expect(page.row("textarea")).toBeNull());
    const [saved] = callsOf(page.sdk, "bot_save_workspace");
    const files = hostResult<BotWorkspaceFiles>("bot_read_workspace");
    expect(saved).toMatchObject({ bot_id: "bot_writer", soul_md: "Kind, short and exact.", agents_md: files.agents_md });
    expect((saved?.manifest as { triggers: unknown[] }).triggers).toEqual(files.manifest.triggers);
    await waitFor(() => expect(page.container.textContent).toContain("Kind, short and exact."));
  });

  it("changes the name and the job", async () => {
    const page = await renderProfile();
    page.click('[data-action="edit-names"]');
    fireEvent.change(need(page.container, '[data-field="bot-name"]'), { target: { value: "Editor" } });
    fireEvent.submit(need(page.container, "form"));
    await waitFor(() => expect(callsOf(page.sdk, "bot_save_workspace")).toHaveLength(1));
    expect(callsOf(page.sdk, "bot_save_workspace")[0]?.manifest).toMatchObject({ name: "Editor" });
  });

  it("asks one time before it forgets a memory for good", async () => {
    const page = await renderProfile();
    const forget = () => need<HTMLButtonElement>(page.container, '[data-memory="2-style.md"] [data-action="forget"]');
    fireEvent.click(forget());
    expect(callsOf(page.sdk, "bot_memory_forget")).toEqual([]);
    expect(forget().textContent).toBe("Forget for good?");
    fireEvent.blur(forget());
    expect(forget().textContent).toBe("Forget");
    fireEvent.click(forget());
    await act(async () => fireEvent.click(forget()));
    expect(callsOf(page.sdk, "bot_memory_forget")).toEqual([{ bot_id: "bot_writer", file_name: "2-style.md" }]);
  });

  it("takes back a permission of the Bot, but not one of every Bot", async () => {
    const page = await renderProfile();
    expect(page.row('[data-grant="all"] [data-action="take-back"]')).toBeNull();
    page.click('[data-grant="own"] [data-action="take-back"]');
    await waitFor(() => expect(page.row('[data-grant="own"]')).toBeNull());
    expect(callsOf(page.sdk, "bot_grant_take_back")).toEqual([{ bot_id: "bot_writer", grant_id: "own" }]);
  });

  it("adds the Bot to a Project and removes it", async () => {
    const page = await renderProfile();
    page.click('[data-action="add-to-project"]');
    fireEvent.click(need(document.body, '[data-add-project="proj_acme"]'));
    await waitFor(() =>
      expect(callsOf(page.sdk, "project_attach_bot")).toEqual([{ project_id: "proj_acme", bot_id: "bot_writer" }]),
    );
    page.click('[data-on-project="proj_beta"] [data-action="leave-project"]');
    await waitFor(() =>
      expect(callsOf(page.sdk, "project_detach_bot")).toEqual([{ project_id: "proj_beta", bot_id: "bot_writer" }]),
    );
  });

  it("chooses a face that shows everywhere at once, and brings back the drawn one", async () => {
    const page = await renderProfile();
    const shape = () => page.container.querySelector('[data-face="bot_writer"] [data-head]')?.getAttribute("style");
    page.click('[data-action="pick-face"]');
    const picker = page.getByRole("dialog", { name: "Face of Writer" });
    expect(need<HTMLButtonElement>(picker, '[data-action="default-face"]').disabled).toBe(true);
    const drawn = drawnFace({ id: "bot_writer" });
    const color = drawn.color === 4 ? 5 : 4;
    fireEvent.click(need(picker, `[data-face-choice="color:${color}"]`));
    expect(shape()).toContain(`--bs-face-${color}`);
    expect(callsOf(page.sdk, "crew_set_face")).toEqual([{ bot_id: "bot_writer", face: { ...drawn, color } }]);
    fireEvent.click(need(picker, '[data-action="default-face"]'));
    expect(shape()).toContain(`--bs-face-${drawn.color}`);
    expect(callsOf(page.sdk, "crew_set_face").at(-1)).toEqual({ bot_id: "bot_writer", face: null });
  });
});

describe("faceOf", () => {
  it("keeps the cap for the coordinator, and draws a face for numbers it does not know", () => {
    const bot = { id: "bot_a" };
    expect(faceOf(bot, { shape: 1, look: 2, color: 3 })).toEqual({ shape: 1, look: 2, color: 3 });
    expect(faceOf(bot, { shape: 1, look: 0, color: 3 })).toEqual(drawnFace(bot));
    expect(faceOf(bot, { shape: 99, look: 2, color: 3 })).toEqual(drawnFace(bot));
    expect(faceOf({ ...bot, coordinator: true }, { shape: 1, look: 5, color: 3 })).toEqual({ shape: 1, look: 0, color: 3 });
  });
});

describe("describeRoutine", () => {
  const timer = (over: object) =>
    describeRoutine({ kind: "timer", action: { session_prompt: "x" }, ...over } as TriggerSpec);
  it("says when a routine runs, in plain words", () => {
    expect(timer({ cron: "0 9 * * 1" })).toBe("Every Monday at 9:00");
    expect(timer({ cron: "5 18 * * *" })).toBe("Every day at 18:05");
    expect(timer({ cron: "30 7 * * 1,3,5" })).toBe("Every Monday, Wednesday and Friday at 7:30");
    expect(timer({ cron: "*/5 * * * *" })).toBe("On the schedule */5 * * * *");
    expect(timer({ interval_sec: 7200 })).toBe("Every 2 hours");
    expect(timer({ interval_sec: 900 })).toBe("Every 15 minutes");
  });
});
