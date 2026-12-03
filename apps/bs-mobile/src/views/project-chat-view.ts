import {
  escapeHtml,
  extractMentions,
  formatTime,
  renderSafeMarkdown,
  slugFromBot,
  type MobileStore,
  WORKSPACE_CHANNEL,
} from "../state.js";
import { errorText, markView, rerenderIfShown } from "./view-utils.js";

export interface ProjectChatDraft {
  composerText: string;
  spinOffMsgId: string | null;
  spinOffTitle: string;
  spinOffPrompt: string;
  spinOffBotId: string;
  spinOffUseWorktree: boolean;
  /** A send is in flight; the Send button is disabled and the draft is kept until it succeeds. */
  sending: boolean;
  sendError: string | null;
  /** A spin-off is in flight; the form stays open until it succeeds. */
  spinOffPending: boolean;
  spinOffError: string | null;
}

export function createProjectChatDraft(): ProjectChatDraft {
  return {
    composerText: "",
    spinOffMsgId: null,
    spinOffTitle: "",
    spinOffPrompt: "",
    spinOffBotId: "",
    spinOffUseWorktree: true,
    sending: false,
    sendError: null,
    spinOffPending: false,
    spinOffError: null,
  };
}

function deriveTaskTitle(body: string): string {
  const firstLine = body.split("\n")[0]?.trim() ?? "Spawned task";
  if (!firstLine) {
    return "Spawned task";
  }
  return firstLine.length > 64 ? `${firstLine.slice(0, 61)}...` : firstLine;
}

export function renderProjectChatView(
  container: HTMLElement,
  store: MobileStore,
  draft: ProjectChatDraft = createProjectChatDraft(),
): void {
  const state = store.getState();
  const nodes = state.snapshot.nodes;
  const projects = store.getProjectsForNode(state.selectedNodeId);
  const bots = store.getBotsForScope(
    state.selectedNodeId,
    state.selectedProjectId,
  );
  const messages = store.getChannelMessages(
    state.selectedNodeId,
    state.selectedProjectId,
    state.selectedChannel,
  );

  const nodeOptions = nodes
    .map(
      (n) =>
        `<option value="${escapeHtml(n.id)}" ${n.id === state.selectedNodeId ? "selected" : ""}>${escapeHtml(n.name)}</option>`,
    )
    .join("");

  const projectOptions =
    projects.length === 0
      ? `<option value="">No Project</option>`
      : projects
          .map(
            (p) =>
              `<option value="${escapeHtml(p.id)}" ${p.id === state.selectedProjectId ? "selected" : ""}>${escapeHtml(p.name)}</option>`,
          )
          .join("");

  const channelTabsHtml = [
    `<button type="button" class="pill-btn ${state.selectedChannel === WORKSPACE_CHANNEL ? "active" : ""}" data-action="select-channel" data-channel-id="${WORKSPACE_CHANNEL}">#${WORKSPACE_CHANNEL}</button>`,
    ...bots.map(
      (bot) =>
        `<button type="button" class="pill-btn ${state.selectedChannel === bot.id ? "active" : ""}" data-action="select-channel" data-channel-id="${escapeHtml(bot.id)}">@${escapeHtml(bot.name)}</button>`,
    ),
  ].join("");

  const mentionPillsHtml = bots
    .map((bot) => {
      const slug = slugFromBot(bot);
      return `<button type="button" class="mention-pill" data-action="insert-mention" data-bot-slug="${escapeHtml(slug)}">@${escapeHtml(slug)}</button>`;
    })
    .join("");

  const messagesHtml =
    messages.length === 0
      ? `<div class="card" data-role="chat-empty"><p class="muted" style="margin:0">No messages in this channel yet. Mention a Bot or send a prompt below.</p></div>`
      : messages
          .map((msg) => {
            const isUser = msg.sender_kind === "human";
            const isSpinning = draft.spinOffMsgId === msg.msg_id;
            const spinOffBotOptions = bots
              .map(
                (b) =>
                  `<option value="${escapeHtml(b.id)}" ${b.id === draft.spinOffBotId ? "selected" : ""}>${escapeHtml(b.name)}</option>`,
              )
              .join("");

            return `
              <article class="chat-message ${isUser ? "chat-message-user" : ""}" data-message-id="${escapeHtml(msg.msg_id)}">
                <div class="row-between" style="margin-bottom:4px">
                  <div class="row">
                    <strong>${escapeHtml(msg.sender_id)}</strong>
                    <span class="badge">${escapeHtml(msg.sender_kind)}</span>
                  </div>
                  <span class="muted">${escapeHtml(formatTime(msg.created_at_ms))}</span>
                </div>
                <div class="chat-body" data-role="message-body">${renderSafeMarkdown(msg.body)}</div>
                <div class="row" style="justify-content:flex-end;margin-top:8px">
                  <button
                    type="button"
                    class="btn btn-sm"
                    data-action="spin-off-msg"
                    data-msg-id="${escapeHtml(msg.msg_id)}"
                  >
                    Spin off as Task
                  </button>
                </div>
                ${
                  isSpinning
                    ? `
                      <form class="card stack" style="margin-top:8px;margin-bottom:0" data-form="spin-off-task">
                        <strong>Spin off Parallel Task</strong>
                        <div>
                          <label class="field-label">Task Title</label>
                          <input type="text" class="input" data-role="spinoff-title" value="${escapeHtml(draft.spinOffTitle)}" />
                        </div>
                        <div>
                          <label class="field-label">Prompt</label>
                          <textarea class="textarea" data-role="spinoff-prompt">${escapeHtml(draft.spinOffPrompt)}</textarea>
                        </div>
                        <div>
                          <label class="field-label">Target Bot</label>
                          <select class="select" data-role="spinoff-bot">
                            ${spinOffBotOptions || `<option value="${escapeHtml(draft.spinOffBotId || "bot_main")}">bot_main</option>`}
                          </select>
                        </div>
                        <label class="row" style="font-size:13px">
                          <input type="checkbox" data-role="spinoff-worktree" ${draft.spinOffUseWorktree ? "checked" : ""} />
                          Isolate in Git Worktree
                        </label>
                        ${draft.spinOffError ? `<div class="error-banner" data-role="spinoff-error">${escapeHtml(draft.spinOffError)}</div>` : ""}
                        <div class="row-between">
                          <button type="button" class="btn btn-sm" data-action="cancel-spin-off" ${draft.spinOffPending ? "disabled" : ""}>Cancel</button>
                          <button type="submit" class="btn btn-primary btn-sm" data-action="confirm-spin-off" ${draft.spinOffPending ? "disabled" : ""}>${draft.spinOffPending ? "Spawning…" : "Spawn Task"}</button>
                        </div>
                      </form>
                    `
                    : ""
                }
              </article>
            `;
          })
          .join("");

  markView(container, "chat");
  const rerender = (): void =>
    rerenderIfShown(container, "chat", () => renderProjectChatView(container, store, draft));

  container.innerHTML = `
    <div class="card" style="padding:10px 12px">
      <div class="row-between" style="gap:8px">
        <div class="row" style="flex:1;min-width:0">
          ${
            nodes.length > 1
              ? `<select class="select" data-role="node-select" aria-label="Select node" style="max-width:42%">${nodeOptions}</select>`
              : ""
          }
          <select class="select" data-role="project-select" aria-label="Select Project">
            ${projectOptions}
          </select>
        </div>
        <button
          type="button"
          class="btn btn-primary btn-sm"
          data-action="open-catalog"
          ${!state.selectedNodeId ? "disabled" : ""}
        >
          + Run...
        </button>
      </div>
    </div>

    <div class="channel-tabs" data-role="channel-tabs">
      ${channelTabsHtml}
    </div>

    ${
      bots.length > 0
        ? `<div class="mention-bar" data-role="mention-pills">${mentionPillsHtml}</div>`
        : ""
    }

    <div class="stack" data-role="message-list">
      ${messagesHtml}
    </div>

    <form class="card stack" style="margin-top:10px" data-form="chat-composer">
      <textarea
        class="textarea"
        data-role="chat-input"
        placeholder="Message ${state.selectedChannel === WORKSPACE_CHANNEL ? `#${WORKSPACE_CHANNEL}` : `@${escapeHtml(bots.find((b) => b.id === state.selectedChannel)?.name ?? state.selectedChannel)}`} (@ to mention a Bot)…"
      >${escapeHtml(draft.composerText)}</textarea>
      ${draft.sendError ? `<div class="error-banner" data-role="send-error">Not sent: ${escapeHtml(draft.sendError)}. Your message is kept; tap Send to retry.</div>` : ""}
      <div class="row-between">
        <span class="muted">Tap a Bot above to mention it</span>
        <button
          type="submit"
          class="btn btn-primary btn-sm"
          data-action="send-chat"
          ${!state.selectedNodeId || draft.sending ? "disabled" : ""}
        >
          ${draft.sending ? "Sending…" : "Send"}
        </button>
      </div>
    </form>
  `;

  container
    .querySelector<HTMLSelectElement>('[data-role="node-select"]')
    ?.addEventListener("change", async (ev) => {
      const target = ev.currentTarget as HTMLSelectElement;
      await store.selectNode(target.value);
    });

  container
    .querySelector<HTMLSelectElement>('[data-role="project-select"]')
    ?.addEventListener("change", async (ev) => {
      const target = ev.currentTarget as HTMLSelectElement;
      await store.selectProject(target.value || null);
    });

  container
    .querySelector('[data-action="open-catalog"]')
    ?.addEventListener("click", () => {
      store.openModal("catalog");
    });

  container
    .querySelectorAll<HTMLButtonElement>('[data-action="select-channel"]')
    .forEach((btn) => {
      btn.addEventListener("click", async () => {
        const channelId = btn.dataset.channelId;
        if (channelId) {
          await store.selectChannel(channelId);
        }
      });
    });

  container
    .querySelectorAll<HTMLButtonElement>('[data-action="insert-mention"]')
    .forEach((btn) => {
      btn.addEventListener("click", () => {
        const slug = btn.dataset.botSlug;
        if (!slug) {
          return;
        }
        const prefix =
          draft.composerText.length > 0 && !/\s$/.test(draft.composerText)
            ? " "
            : "";
        draft.composerText = `${draft.composerText}${prefix}@${slug} `;
        const input = container.querySelector<HTMLTextAreaElement>(
          '[data-role="chat-input"]',
        );
        if (input) {
          input.value = draft.composerText;
          input.focus();
        }
      });
    });

  const chatInput = container.querySelector<HTMLTextAreaElement>(
    '[data-role="chat-input"]',
  );
  chatInput?.addEventListener("input", () => {
    draft.composerText = chatInput.value;
  });

  container
    .querySelector('[data-form="chat-composer"]')
    ?.addEventListener("submit", async (ev) => {
      ev.preventDefault();
      if (draft.sending) {
        return;
      }
      const body = (chatInput?.value ?? draft.composerText).trim();
      if (!body) {
        return;
      }
      const mentions = extractMentions(body);
      // Keep the draft until the node has the message: a failed send must not lose it.
      draft.composerText = chatInput?.value ?? draft.composerText;
      draft.sending = true;
      draft.sendError = null;
      rerender();
      try {
        await store.sendChatMessage(body, mentions);
        // Clear only what was sent; text typed while sending stays.
        if (draft.composerText.trim() === body) {
          draft.composerText = "";
        }
      } catch (err) {
        draft.sendError = errorText(err);
      } finally {
        draft.sending = false;
        rerender();
      }
    });

  container
    .querySelectorAll<HTMLButtonElement>('[data-action="spin-off-msg"]')
    .forEach((btn) => {
      btn.addEventListener("click", () => {
        const msgId = btn.dataset.msgId;
        const msg = messages.find((m) => m.msg_id === msgId);
        if (!msg) {
          return;
        }
        draft.spinOffMsgId = msg.msg_id;
        draft.spinOffTitle = deriveTaskTitle(msg.body);
        draft.spinOffPrompt = msg.body;
        draft.spinOffBotId =
          (msg.sender_kind === "bot"
            ? bots.find((b) => b.id === msg.sender_id)?.id
            : undefined) ??
          (state.selectedChannel !== WORKSPACE_CHANNEL ? state.selectedChannel : undefined) ??
          bots[0]?.id ??
          "bot_main";
        draft.spinOffUseWorktree = true;
        draft.spinOffPending = false;
        draft.spinOffError = null;
        renderProjectChatView(container, store, draft);
      });
    });

  container
    .querySelector('[data-action="cancel-spin-off"]')
    ?.addEventListener("click", () => {
      draft.spinOffMsgId = null;
      draft.spinOffError = null;
      renderProjectChatView(container, store, draft);
    });

  const spinTitle = container.querySelector<HTMLInputElement>(
    '[data-role="spinoff-title"]',
  );
  spinTitle?.addEventListener("input", () => {
    draft.spinOffTitle = spinTitle.value;
  });

  const spinPrompt = container.querySelector<HTMLTextAreaElement>(
    '[data-role="spinoff-prompt"]',
  );
  spinPrompt?.addEventListener("input", () => {
    draft.spinOffPrompt = spinPrompt.value;
  });

  const spinBot = container.querySelector<HTMLSelectElement>(
    '[data-role="spinoff-bot"]',
  );
  spinBot?.addEventListener("change", () => {
    draft.spinOffBotId = spinBot.value;
  });

  const spinWorktree = container.querySelector<HTMLInputElement>(
    '[data-role="spinoff-worktree"]',
  );
  spinWorktree?.addEventListener("change", () => {
    draft.spinOffUseWorktree = spinWorktree.checked;
  });

  container
    .querySelector('[data-form="spin-off-task"]')
    ?.addEventListener("submit", async (ev) => {
      ev.preventDefault();
      if (draft.spinOffPending) {
        return;
      }
      const title = (spinTitle?.value ?? draft.spinOffTitle).trim() || "Spawned task";
      const prompt = (spinPrompt?.value ?? draft.spinOffPrompt).trim();
      const botId = spinBot?.value ?? draft.spinOffBotId;
      const useWorktree = spinWorktree?.checked ?? draft.spinOffUseWorktree;
      // The form stays open until the node has the task, so a failure keeps the inputs.
      draft.spinOffPending = true;
      draft.spinOffError = null;
      rerender();
      try {
        await store.spinOffTask({
          title,
          prompt,
          botId,
          useWorktree,
        });
        draft.spinOffMsgId = null;
      } catch (err) {
        draft.spinOffError = errorText(err);
      } finally {
        draft.spinOffPending = false;
        rerender();
      }
    });
}
