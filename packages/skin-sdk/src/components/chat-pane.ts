import { BsElement } from "../base-element.js";
import type {
  BotId,
  ChatMessage,
  ProjectId,
  SessionId,
  TaskCallbackEvent,
  WorldBot,
} from "../types.js";
import { clearElement, el } from "../utils/dom.js";
import { renderSafeMarkdown } from "../utils/markdown.js";

const EXTRA_CSS = `
.bs-chat-shell { display: flex; flex-direction: column; gap: 10px; }
.bs-chat-list {
  display: flex;
  flex-direction: column;
  gap: 8px;
  max-height: 420px;
  overflow-y: auto;
  padding: 4px 0;
}
.bs-msg {
  padding: 8px 10px;
  border-radius: calc(var(--bs-radius, 8px) - 2px);
  border: 1px solid var(--bs-border, #2c3344);
  background: var(--bs-surface-elevated, #1f2430);
}
.bs-msg[data-sender-kind="user"] {
  border-color: var(--bs-accent, #5b8cff);
  background: rgba(91, 140, 255, 0.10);
}
.bs-msg-head {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 8px;
  margin-bottom: 4px;
}
.bs-msg-author { font-weight: 600; font-size: 12px; }
.bs-msg-actions { display: flex; gap: 6px; margin-top: 6px; }
.bs-callback-card {
  margin-top: 6px;
  padding: 8px;
  border-radius: 6px;
  border: 1px solid var(--bs-border, #2c3344);
  background: var(--bs-bg, #0f1117);
  display: flex;
  flex-direction: column;
  gap: 4px;
}
.bs-composer { position: relative; display: flex; flex-direction: column; gap: 6px; }
.bs-autocomplete {
  display: flex;
  flex-wrap: wrap;
  gap: 4px;
  padding: 6px;
  border-radius: 6px;
  border: 1px solid var(--bs-accent, #5b8cff);
  background: var(--bs-surface-elevated, #1f2430);
}
`;

export type ChatMode = "dm" | "group";

/** `<bs-chat-pane>` — 1:1 Bot DM & Group Chat with `@bot` autocomplete, Spin off as Task, and callback cards. */
export class BsChatPane extends BsElement {
  static readonly tagName = "bs-chat-pane";

  private _mode: ChatMode = "dm";
  private _botId?: BotId;
  private _projectId?: ProjectId;
  private _sessionId?: SessionId;
  private _channelId = "general";
  private _messages: ChatMessage[] = [];
  private draft = "";
  private mentionPrefix: string | null = null;
  private sending = false;
  private errorMsg: string | null = null;

  constructor() {
    super(EXTRA_CSS);
  }

  get mode(): ChatMode {
    return this._mode;
  }

  set mode(val: ChatMode) {
    this._mode = val;
    this.render();
  }

  get botId(): BotId | undefined {
    return this._botId;
  }

  set botId(val: BotId | undefined) {
    this._botId = val;
    this.render();
  }

  get projectId(): ProjectId | undefined {
    return this._projectId;
  }

  set projectId(val: ProjectId | undefined) {
    this._projectId = val;
    this.render();
  }

  get sessionId(): SessionId | undefined {
    return this._sessionId;
  }

  set sessionId(val: SessionId | undefined) {
    this._sessionId = val;
    this.render();
  }

  get channelId(): string {
    return this._channelId;
  }

  set channelId(val: string) {
    this._channelId = val;
    this.render();
  }

  get messages(): ChatMessage[] {
    return [...this._messages];
  }

  set messages(val: ChatMessage[]) {
    this._messages = [...val];
    this.render();
  }

  addMessage(msg: ChatMessage): void {
    this._messages = [...this._messages, msg];
    this.render();
  }

  appendTaskCallback(cb: TaskCallbackEvent): void {
    this.addMessage({
      msg_id: `cb_${cb.task_session_id}_${Date.now()}`,
      sender_kind: "system",
      sender_id: cb.task_session_id,
      sender_name: "Task Callback",
      body: cb.summary,
      created_at_ms: Date.now(),
      task_callback: cb,
    });
  }

  private getMentionSuggestions(): WorldBot[] {
    if (this.mentionPrefix === null) return [];
    const needle = this.mentionPrefix.toLowerCase();
    return this.store.getBots(this._projectId).filter((b) => {
      const slug = b.id.replace(/^bot_/, "").toLowerCase();
      return (
        slug.startsWith(needle) || b.name.toLowerCase().startsWith(needle)
      );
    });
  }

  private updateMentionState(text: string): void {
    const match = /(?:^|\s)@([a-zA-Z0-9_-]*)$/.exec(text);
    this.mentionPrefix = match ? match[1] : null;
  }

  private applyMention(bot: WorldBot): void {
    const slug = bot.id.replace(/^bot_/, "");
    this.draft = this.draft.replace(
      /(?:^|\s)@([a-zA-Z0-9_-]*)$/,
      (full) => (full.startsWith(" ") ? " " : "") + `@${slug} `,
    );
    this.mentionPrefix = null;
    this.render();
    const input = this.root.querySelector<HTMLTextAreaElement>(
      '[data-field="chat-input"]',
    );
    input?.focus();
  }

  async sendCurrentDraft(): Promise<void> {
    const body = this.draft.trim();
    if (!body || this.sending) return;
    this.sending = true;
    this.errorMsg = null;
    this.mentionPrefix = null;

    const optimistic: ChatMessage = {
      msg_id: `local_${Date.now()}`,
      sender_kind: "user",
      sender_id: "user",
      sender_name: "You",
      body,
      created_at_ms: Date.now(),
    };
    this._messages = [...this._messages, optimistic];
    this.draft = "";
    this.render();

    try {
      if (this._mode === "group") {
        await this.client.group_chat_post({
          channel_id: this._channelId,
          project_id: this._projectId ?? null,
          body,
        });
      } else {
        const targetBot =
          this._botId ?? this.store.getBots(this._projectId)[0]?.id ?? "bot_main";
        const res = await this.client.chat_send_message({
          bot_id: targetBot,
          project_id: this._projectId ?? null,
          session_id: this._sessionId ?? null,
          body,
        });
        this._sessionId = res.session_id;
        if (res.reply) {
          this._messages = [...this._messages, res.reply];
        }
      }
      this.emitEvent("bs-message-sent", { body, mode: this._mode });
    } catch (err) {
      this.errorMsg = err instanceof Error ? err.message : String(err);
    } finally {
      this.sending = false;
      this.render();
    }
  }

  async spinOffTask(msg: ChatMessage): Promise<void> {
    this.errorMsg = null;
    const title = msg.body.split("\n")[0].slice(0, 64) || "Follow-up task";
    try {
      const session = await this.client.session_spawn_task({
        bot_id: this._botId ?? null,
        project_id: this._projectId ?? null,
        origin_session_id: this._sessionId ?? null,
        title,
        prompt: msg.body,
        isolate_worktree: true,
      });
      this.emitEvent("bs-task-spawned", { session });
    } catch (err) {
      this.errorMsg = err instanceof Error ? err.message : String(err);
      this.render();
    }
  }

  protected render(): void {
    clearElement(this.bodyEl);
    const panel = el("div", { className: "bs-panel bs-chat-shell" });
    const titleText =
      this._mode === "group"
        ? `Group Chat · #${this._channelId}`
        : `Chat · ${this._botId ?? "Main Bot"}`;

    panel.appendChild(
      el("div", { className: "bs-header" }, [
        el("h3", { className: "bs-title", text: titleText }),
        el("span", { className: "bs-badge", text: this._mode.toUpperCase() }),
      ]),
    );

    const list = el("div", { className: "bs-chat-list" });
    if (this._messages.length === 0) {
      list.appendChild(
        el("div", {
          className: "bs-muted",
          text: "No messages yet. Type @ to mention a bot.",
        }),
      );
    }

    for (const msg of this._messages) {
      const msgEl = el("div", {
        className: "bs-msg",
        attrs: {
          "data-msg-id": msg.msg_id,
          "data-sender-kind": msg.sender_kind,
        },
      });
      msgEl.appendChild(
        el("div", { className: "bs-msg-head" }, [
          el("span", {
            className: "bs-msg-author",
            text: msg.sender_name ?? msg.sender_id,
          }),
          el("span", {
            className: "bs-muted",
            text: msg.streaming ? "streaming..." : msg.sender_kind,
          }),
        ]),
      );

      const bodyContainer = el("div", { className: "bs-msg-body" });
      bodyContainer.appendChild(renderSafeMarkdown(msg.body));
      msgEl.appendChild(bodyContainer);

      if (msg.task_callback) {
        const cb = msg.task_callback;
        msgEl.appendChild(
          el("div", { className: "bs-callback-card", attrs: { "data-task-callback": cb.task_session_id } }, [
            el("div", { className: "bs-row" }, [
              el("span", { className: `bs-dot bs-dot-${cb.status}` }),
              el("strong", { text: cb.title }),
              el("span", { className: "bs-badge", text: cb.status }),
            ]),
            cb.worktree_branch
              ? el("span", {
                  className: "bs-muted",
                  text: `Branch: ${cb.worktree_branch}`,
                })
              : null,
            el("div", { className: "bs-row" }, [
              el("button", {
                className: "bs-btn",
                text: "Inspect Session",
                attrs: { type: "button", "data-action": "inspect-callback" },
                onClick: () => {
                  this.emitEvent("bs-inspect-session", {
                    sessionId: cb.task_session_id,
                  });
                },
              }),
            ]),
          ]),
        );
      }

      if (!msg.task_callback) {
        msgEl.appendChild(
          el("div", { className: "bs-msg-actions" }, [
            el("button", {
              className: "bs-btn",
              text: "Spin off as Task",
              attrs: {
                type: "button",
                "data-action": "spin-off-task",
                "data-msg-id": msg.msg_id,
              },
              onClick: () => void this.spinOffTask(msg),
            }),
          ]),
        );
      }

      list.appendChild(msgEl);
    }
    panel.appendChild(list);

    const composer = el("div", { className: "bs-composer" });
    const suggestions = this.getMentionSuggestions();
    if (suggestions.length > 0) {
      const ac = el("div", {
        className: "bs-autocomplete",
        attrs: { "data-testid": "mention-autocomplete" },
      });
      for (const bot of suggestions) {
        const slug = bot.id.replace(/^bot_/, "");
        ac.appendChild(
          el("button", {
            className: "bs-btn",
            text: `@${slug} (${bot.name})`,
            attrs: { type: "button", "data-mention-bot": bot.id },
            onClick: () => this.applyMention(bot),
          }),
        );
      }
      composer.appendChild(ac);
    }

    const input = el("textarea", {
      className: "bs-textarea",
      attrs: {
        placeholder:
          this._mode === "group"
            ? "Message group chat (use @bot to wake specific bots)..."
            : "Message bot...",
        "data-field": "chat-input",
      },
    });
    input.value = this.draft;
    input.addEventListener("input", () => {
      this.draft = input.value;
      const hadSuggestions = this.mentionPrefix !== null;
      this.updateMentionState(this.draft);
      if (hadSuggestions || this.mentionPrefix !== null) {
        this.render();
        const nextInput = this.root.querySelector<HTMLTextAreaElement>(
          '[data-field="chat-input"]',
        );
        if (nextInput) {
          nextInput.focus();
          nextInput.setSelectionRange(this.draft.length, this.draft.length);
        }
      }
    });
    input.addEventListener("keydown", (ev) => {
      if (ev.key === "Enter" && !ev.shiftKey) {
        ev.preventDefault();
        void this.sendCurrentDraft();
      }
    });

    composer.appendChild(input);
    composer.appendChild(
      el("div", { className: "bs-row" }, [
        el("button", {
          className: "bs-btn bs-btn-primary",
          text: this.sending ? "Sending..." : "Send",
          attrs: { type: "button", "data-action": "send-chat" },
          onClick: () => void this.sendCurrentDraft(),
        }),
      ]),
    );
    panel.appendChild(composer);

    if (this.errorMsg) {
      panel.appendChild(el("div", { className: "bs-error", text: this.errorMsg }));
    }

    this.bodyEl.appendChild(panel);
  }
}
