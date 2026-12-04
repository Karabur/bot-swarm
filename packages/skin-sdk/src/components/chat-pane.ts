import { BsElement } from "../base-element.js";
import { pendingConfigTrustNotice } from "../ipc.js";
import type {
  BotId,
  BotModelOptions,
  ChatMessage,
  ProjectId,
  SessionId,
  TaskCallbackEvent,
  WorldBot,
} from "../types.js";
import { clearElement, deepActiveElement, el } from "../utils/dom.js";
import { icon } from "../utils/icons.js";
import {
  PROJECT_WORKSPACE_TOPIC,
  canonicalChannelId,
  channelDisplayName,
  projectWorkspaceChannelId,
} from "../utils/channels.js";
import { renderSafeMarkdown } from "../utils/markdown.js";
import {
  MODEL_MENU_CSS,
  ModelMenu,
  type ModelPick,
  modelIndicatorParts,
  providerIcon,
} from "./model-menu.js";

const EXTRA_CSS = `
/* The model popover is placed against the pane. */
:host { position: relative; }
:host {
  height: 100%;
  display: flex;
  flex-direction: column;
  min-height: 0;
}
.bs-chat-shell {
  display: flex;
  flex-direction: column;
  height: 100%;
  min-height: 0;
  gap: 0;
}
.bs-chat-topbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 12px 24px;
  border-bottom: 1px solid var(--bs-border, rgba(255, 255, 255, 0.07));
  flex-shrink: 0;
}
.bs-chat-identity {
  display: flex;
  align-items: center;
  gap: 9px;
  min-width: 0;
}
.bs-chat-heading {
  font-size: 14px;
  font-weight: 600;
  margin: 0;
  color: var(--bs-text, #eceff4);
}
.bs-chat-role {
  font-size: 12px;
  color: var(--bs-text-muted, #8b95a7);
}
.bs-chat-scroll {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  /* The bottom padding keeps room for the action row of the last message. */
  padding: 20px 24px 28px;
  display: flex;
  flex-direction: column;
}
.bs-chat-column {
  width: 100%;
  max-width: 720px;
  margin: 0 auto;
  display: flex;
  flex-direction: column;
  gap: 14px;
  flex: 1;
}
.bs-empty-stage {
  margin: auto 0;
  padding: 28px 12px;
  display: flex;
  flex-direction: column;
  align-items: center;
  text-align: center;
  gap: 14px;
}
.bs-empty-monogram {
  width: 40px;
  height: 40px;
  border-radius: 11px;
  background: rgba(var(--bs-accent-rgb, 94, 139, 255), 0.14);
  border: 1px solid rgba(var(--bs-accent-rgb, 94, 139, 255), 0.28);
  color: var(--bs-accent, #5e8bff);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  font-weight: 700;
  font-size: 15px;
}
.bs-empty-title {
  font-size: 15px;
  font-weight: 600;
  color: var(--bs-text, #eceff4);
  margin: 0;
}
.bs-empty-sub {
  font-size: 12.5px;
  color: var(--bs-text-muted, #8b95a7);
  max-width: 420px;
  margin: -6px 0 0;
}
.bs-starter-row {
  display: flex;
  flex-wrap: wrap;
  justify-content: center;
  gap: 8px;
  margin-top: 4px;
}
.bs-starter-chip {
  appearance: none;
  background: rgba(var(--bs-tint-rgb, 255, 255, 255), 0.035);
  border: 1px solid var(--bs-border, rgba(255, 255, 255, 0.08));
  color: var(--bs-text, #eceff4);
  border-radius: 999px;
  padding: 6px 12px;
  font-size: 12px;
  font-family: inherit;
  cursor: pointer;
  transition: background 120ms ease, border-color 120ms ease;
}
.bs-starter-chip:hover {
  background: rgba(var(--bs-tint-rgb, 255, 255, 255), 0.07);
  border-color: var(--bs-border-strong, rgba(255, 255, 255, 0.16));
}
.bs-msg {
  position: relative;
  padding: 10px 14px;
  border-radius: 10px;
  background: transparent;
  border: 1px solid transparent;
  transition: background 120ms ease;
}
.bs-msg:hover {
  background: rgba(var(--bs-tint-rgb, 255, 255, 255), 0.025);
}
.bs-msg[data-sender-kind="user"] {
  align-self: flex-end;
  max-width: 85%;
  background: rgba(var(--bs-accent-rgb, 94, 139, 255), 0.13);
  border-color: rgba(var(--bs-accent-rgb, 94, 139, 255), 0.24);
}
.bs-msg[data-failed="true"] {
  border-color: var(--bs-danger, #f05a5a);
}
.bs-msg-failed {
  display: flex;
  align-items: center;
  justify-content: flex-end;
  gap: 8px;
  margin-top: 6px;
  font-size: 11px;
  color: var(--bs-danger, #f05a5a);
}
.bs-msg-head {
  display: flex;
  justify-content: flex-start;
  align-items: center;
  gap: 10px;
  margin-bottom: 3px;
}
.bs-msg-author {
  font-weight: 600;
  font-size: 12px;
  color: var(--bs-text, #eceff4);
}
.bs-msg[data-sender-kind="user"] .bs-msg-head {
  display: none;
}
.bs-msg-body {
  font-size: 13.5px;
  line-height: 1.55;
}
/* Right-click menu of a message (Spin off as Task, Copy). Placed against the pane. */
.bs-msg-menu {
  position: absolute;
  z-index: 20;
  min-width: 170px;
  padding: 4px;
  display: flex;
  flex-direction: column;
  background: var(--bs-surface-elevated, #212633);
  border: 1px solid var(--bs-border-strong, rgba(255, 255, 255, 0.14));
  border-radius: 8px;
  box-shadow: 0 10px 28px rgba(0, 0, 0, 0.32), 0 2px 6px rgba(0, 0, 0, 0.18);
}
.bs-msg-menu-item {
  appearance: none;
  display: flex;
  align-items: center;
  gap: 8px;
  width: 100%;
  padding: 6px 9px;
  border: none;
  border-radius: 5px;
  background: transparent;
  color: var(--bs-text, #eceff4);
  font-family: inherit;
  font-size: 12.5px;
  text-align: left;
  cursor: pointer;
}
.bs-msg-menu-item:hover,
.bs-msg-menu-item:focus-visible {
  background: rgba(var(--bs-accent-rgb, 94, 139, 255), 0.16);
  outline: none;
}
.bs-msg-delivery {
  margin-top: 4px;
  font-size: 10.5px;
  text-align: right;
  color: var(--bs-text-muted, #8b95a7);
}
/* "Bot is working" row below the last message. */
.bs-working {
  display: flex;
  align-items: center;
  gap: 9px;
  padding: 4px 14px;
  font-size: 12px;
  color: var(--bs-text-muted, #8b95a7);
}
.bs-working-dots {
  display: inline-flex;
  gap: 3px;
}
.bs-working-dots span {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: var(--bs-accent, #5e8bff);
  animation: bs-working-bounce 1.2s infinite ease-in-out;
}
.bs-working-dots span:nth-child(2) { animation-delay: 0.15s; }
.bs-working-dots span:nth-child(3) { animation-delay: 0.3s; }
@keyframes bs-working-bounce {
  0%, 80%, 100% { opacity: 0.3; transform: translateY(0); }
  40% { opacity: 1; transform: translateY(-3px); }
}
@media (prefers-reduced-motion: reduce) {
  .bs-working-dots span { animation: none; opacity: 0.7; }
}
/* Queue / Steer choice while the Bot is working. */
.bs-delivery-toggle {
  display: inline-flex;
  border: 1px solid var(--bs-border, rgba(255, 255, 255, 0.08));
  border-radius: 999px;
  padding: 2px;
  gap: 2px;
}
.bs-delivery-toggle button {
  appearance: none;
  border: none;
  background: transparent;
  color: var(--bs-text-muted, #8b95a7);
  border-radius: 999px;
  padding: 2px 9px;
  font-size: 11px;
  font-family: inherit;
  cursor: pointer;
}
.bs-delivery-toggle button[aria-pressed="true"] {
  background: rgba(var(--bs-accent-rgb, 94, 139, 255), 0.18);
  color: var(--bs-text, #eceff4);
}
.bs-ghost-action {
  background: var(--bs-surface, #1a1e28);
  white-space: nowrap;
  box-shadow: 0 1px 3px rgba(0, 0, 0, 0.12);
}
.bs-msg-actions .bs-ghost-action:hover {
  background: var(--bs-surface-elevated, #212633);
}
.bs-ghost-action {
  appearance: none;
  background: rgba(var(--bs-tint-rgb, 255, 255, 255), 0.05);
  border: 1px solid var(--bs-border, rgba(255, 255, 255, 0.08));
  color: var(--bs-text-muted, #8b95a7);
  border-radius: 6px;
  padding: 3px 8px;
  font-size: 11px;
  font-family: inherit;
  cursor: pointer;
}
.bs-ghost-action:hover {
  color: var(--bs-text, #eceff4);
  border-color: var(--bs-border-strong, rgba(255, 255, 255, 0.16));
}
.bs-callback-card {
  margin-top: 8px;
  padding: 10px 12px;
  border-radius: 8px;
  border: 1px solid var(--bs-border, rgba(255, 255, 255, 0.08));
  background: rgba(var(--bs-tint-rgb, 255, 255, 255), 0.03);
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.bs-composer-dock {
  flex-shrink: 0;
  padding: 8px 24px 18px;
}
.bs-composer-wrap {
  width: 100%;
  max-width: 720px;
  margin: 0 auto;
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.bs-composer-box {
  display: flex;
  flex-direction: column;
  gap: 6px;
  background: var(--bs-surface, #1a1e28);
  border: 1px solid var(--bs-border-strong, rgba(255, 255, 255, 0.12));
  border-radius: 12px;
  padding: 10px 12px 8px;
  transition: border-color 120ms ease, box-shadow 120ms ease;
}
.bs-composer-box:focus-within {
  border-color: rgba(var(--bs-accent-rgb, 94, 139, 255), 0.55);
  box-shadow: 0 0 0 3px rgba(var(--bs-accent-rgb, 94, 139, 255), 0.12);
}
.bs-composer-input {
  width: 100%;
  background: transparent;
  border: none;
  outline: none;
  color: var(--bs-text, #eceff4);
  font-family: var(--bs-font-sans, sans-serif);
  font-size: 13.5px;
  line-height: 1.45;
  resize: none;
  min-height: 22px;
  max-height: 150px;
  padding: 0;
}
.bs-composer-input::placeholder {
  color: var(--bs-text-muted, #8b95a7);
}
.bs-composer-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}
.bs-composer-hints {
  display: flex;
  align-items: center;
  gap: 5px;
  flex-wrap: wrap;
  min-width: 0;
}
/* In a narrow pane the hint shortens; the buttons keep their size. */
.bs-composer-hints > .bs-muted {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.bs-mention-pill {
  appearance: none;
  background: rgba(var(--bs-tint-rgb, 255, 255, 255), 0.04);
  border: 1px solid transparent;
  color: var(--bs-text-muted, #8b95a7);
  border-radius: 999px;
  padding: 2px 7px;
  font-size: 11px;
  font-family: inherit;
  cursor: pointer;
}
.bs-mention-pill:hover {
  background: rgba(var(--bs-tint-rgb, 255, 255, 255), 0.08);
  color: var(--bs-text, #eceff4);
}
.bs-composer-actions {
  display: flex;
  align-items: center;
  gap: 6px;
  flex: none;
  max-width: 100%;
}
.bs-task-shortcut-btn {
  appearance: none;
  background: transparent;
  border: 1px solid var(--bs-border, rgba(255, 255, 255, 0.08));
  color: var(--bs-text-muted, #8b95a7);
  border-radius: 7px;
  padding: 4px 9px;
  font-size: 11.5px;
  font-family: inherit;
  white-space: nowrap;
  cursor: pointer;
  transition: color 120ms ease, border-color 120ms ease, background 120ms ease;
}
.bs-task-shortcut-btn:hover {
  color: var(--bs-text, #eceff4);
  background: rgba(var(--bs-tint-rgb, 255, 255, 255), 0.05);
  border-color: var(--bs-border-strong, rgba(255, 255, 255, 0.16));
}
.bs-send-btn {
  appearance: none;
  flex: none;
  width: 30px;
  height: 30px;
  border-radius: 50%;
  border: none;
  background: var(--bs-accent, #5e8bff);
  color: #fff;
  font-size: 16px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  transition: opacity 120ms ease, transform 80ms ease;
}
.bs-send-btn:disabled {
  opacity: 0.35;
  cursor: default;
}
.bs-autocomplete {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
  padding: 6px 8px;
  border-radius: 8px;
  border: 1px solid var(--bs-border-strong, rgba(255, 255, 255, 0.14));
  background: var(--bs-surface-elevated, #212633);
}
`;

export type ChatMode = "dm" | "group";

/** How a message sent while the Bot is working is delivered. */
export type ChatDelivery = "queue" | "steer";

/** Session states in which a Bot is still working on a chat turn. */
const BUSY_STATES = new Set(["queued", "thinking", "acting"]);

/** Words for the "working" row, by the Bot's current activity. */
const ACTIVITY_LABELS: Record<string, string> = {
  thinking: "Thinking",
  reading: "Reading files",
  editing: "Editing files",
  running_cli: "Running commands",
  testing: "Running tests",
  committing: "Committing",
  chatting: "Writing",
  waiting_human: "Waiting for you",
};

/** Makes optimistic message ids unique within one millisecond. */
let localMessageSeq = 0;

/** The message list counts as "at the bottom" within this many pixels of it. */
const FOLLOW_LATEST_SLACK_PX = 16;

/** The session and transcript of one conversation (one Bot DM or one group channel). */
interface Conversation {
  sessionId?: SessionId;
  messages: ChatMessage[];
  /** The stored history was requested (it is requested once per conversation). */
  historyLoaded?: boolean;
  historyError?: string;
  /** Streamed turns that the loaded history already holds as stored messages. */
  hiddenTurnIds: Set<string>;
  /** Newest `group_message` flow of the channel seen at the last load (group mode). */
  lastGroupFlowId?: string | null;
}

function newConversation(): Conversation {
  return { messages: [], hiddenTurnIds: new Set() };
}

/**
 * Stored history first, then the pane's own messages that the history does not hold: a send
 * still in flight, a failed send, or a streamed turn not stored yet. An optimistic message
 * that the host stored meanwhile (same text, stored no earlier than 2 s before it was sent)
 * is dropped.
 */
function mergeHistory(
  history: ChatMessage[],
  current: ChatMessage[],
  hiddenTurnIds: Set<string>,
): ChatMessage[] {
  const ids = new Set(history.map((m) => m.msg_id));
  const storedUser = history.filter((m) => m.sender_kind === "user");
  const rest = current.filter((m) => {
    if (ids.has(m.msg_id) || hiddenTurnIds.has(m.msg_id)) return false;
    if (
      m.msg_id.startsWith("local_") &&
      !m.failed &&
      storedUser.some((h) => h.body === m.body && h.created_at_ms >= m.created_at_ms - 2000)
    ) {
      return false;
    }
    return true;
  });
  return [...history, ...rest];
}

/** `<bs-chat-pane>` — full-height minimalist conversation & command bar with 1-keystroke task spin-off. */
export class BsChatPane extends BsElement {
  static readonly tagName = "bs-chat-pane";

  private _mode: ChatMode = "dm";
  private _botId?: BotId;
  private _projectId?: ProjectId;
  private _channelId = "workspace";
  /**
   * Conversations keyed by mode, Project and Bot (or channel). Switching Bot or Project swaps
   * the session and transcript, so Bot A's messages never show or send under Bot B
   * (review-3 U4).
   */
  private conversations = new Map<string, Conversation>();
  private conv: Conversation = newConversation();
  private convKey = this.conversationKey();
  private draft = "";
  private mentionPrefix: string | null = null;
  private sending = false;
  private errorMsg: string | null = null;
  /** Queue (after the current reply) or Steer (interrupt and redirect) while the Bot works. */
  private delivery: ChatDelivery = "queue";
  /** How each message sent while the Bot was working was delivered, by message id. */
  private deliveredAs = new Map<string, ChatDelivery>();
  /** The open right-click menu of a message, if any (outside `bodyEl`, like the model menu). */
  private msgMenuEl: HTMLElement | null = null;
  private readonly onPointerDownOutsideMsgMenu = (ev: Event): void => {
    if (this.msgMenuEl && !ev.composedPath().includes(this.msgMenuEl)) this.closeMessageMenu();
  };
  private readonly onMsgMenuKey = (ev: KeyboardEvent): void => {
    if (ev.key === "Escape") {
      ev.preventDefault();
      this.closeMessageMenu();
    }
  };
  private historyScheduled = false;
  private historyForce = false;
  /**
   * The message list follows the latest message while it is at the bottom. When the user
   * scrolls up to read, it stays where it is until the user scrolls back to the bottom.
   */
  private followLatest = true;
  /**
   * What each Bot runs (provider, model, reasoning level), by conversation key. `null`: the
   * host gave nothing (an older host, or a Bot of another Node), so no indicator shows.
   */
  private modelOptions = new Map<string, BotModelOptions | null>();
  private modelLoading = new Set<string>();
  private readonly modelMenu: ModelMenu;
  private readonly onPointerDownOutsideMenu = (ev: Event): void => {
    const path = ev.composedPath();
    const inside = path.some(
      (node) =>
        node === this.modelMenu.element ||
        (node instanceof HTMLElement && node.dataset.action === "open-model-menu"),
    );
    if (!inside) this.modelMenu.close();
  };

  constructor() {
    super(EXTRA_CSS + MODEL_MENU_CSS);
    this.modelMenu = new ModelMenu({
      pick: (choice) => void this.applyModelPick(choice),
      closed: () => {
        document.removeEventListener("pointerdown", this.onPointerDownOutsideMenu, true);
        const indicator = this.modelIndicator();
        indicator?.setAttribute("aria-expanded", "false");
        // Focus goes back to where the popover came from, unless it went elsewhere already.
        if (deepActiveElement() === null || this.modelMenu.element.contains(deepActiveElement())) {
          indicator?.focus();
        }
      },
    });
    // Outside `bodyEl`: a render does not build the popover again (see `ModelMenu`).
    this.root.appendChild(this.modelMenu.element);
  }

  get mode(): ChatMode {
    return this._mode;
  }

  set mode(val: ChatMode) {
    this._mode = val;
    this.switchConversation();
  }

  get botId(): BotId | undefined {
    return this._botId;
  }

  set botId(val: BotId | undefined) {
    this._botId = val;
    this.switchConversation();
  }

  get projectId(): ProjectId | undefined {
    return this._projectId;
  }

  set projectId(val: ProjectId | undefined) {
    // The previous Project's group chat follows the switch to the new Project's.
    if (this._projectId && this._channelId === projectWorkspaceChannelId(this._projectId)) {
      this._channelId = PROJECT_WORKSPACE_TOPIC;
    }
    this._projectId = val;
    this.switchConversation();
  }

  get sessionId(): SessionId | undefined {
    return this.conv.sessionId;
  }

  set sessionId(val: SessionId | undefined) {
    this.conv.sessionId = val;
    this.render();
  }

  /**
   * The group chat channel: `proj:<project>:workspace` for a Project's group chat (review-3
   * U24). A legacy short name (`workspace`, `group`) is resolved with the current Project.
   */
  get channelId(): string {
    return canonicalChannelId(this._channelId, this._projectId);
  }

  /** Short name shown to the user (`#workspace`). */
  private channelLabel(): string {
    return channelDisplayName(this.channelId);
  }

  set channelId(val: string) {
    this._channelId = val;
    this.switchConversation();
  }

  get messages(): ChatMessage[] {
    return [...this.conv.messages];
  }

  set messages(val: ChatMessage[]) {
    this.conv.messages = [...val];
    this.render();
  }

  private conversationKey(): string {
    const target = this._mode === "group" ? `#${this.channelId}` : (this._botId ?? "");
    return JSON.stringify([this._mode, this._projectId ?? null, target]);
  }

  /** Swaps in the conversation of the current mode, Project and Bot (or channel). */
  private switchConversation(): void {
    const key = this.conversationKey();
    if (key !== this.convKey) {
      this.conversations.set(this.convKey, this.conv);
      this.convKey = key;
      this.conv = this.conversations.get(key) ?? newConversation();
      this.conversations.set(key, this.conv);
      this.errorMsg = null;
      this.mentionPrefix = null;
      // Another conversation opens at its latest message.
      this.followLatest = true;
      this.modelMenu.close();
    }
    if (!this.conv.historyLoaded) this.scheduleHistoryLoad();
    this.scheduleModelOptionsLoad();
    this.render();
  }

  protected onConnect(): void {
    if (!this.conv.historyLoaded) this.scheduleHistoryLoad();
    this.scheduleModelOptionsLoad();
  }

  /** As `scheduleHistoryLoad`: only the conversation that stays after a batch of changes. */
  private scheduleModelOptionsLoad(): void {
    queueMicrotask(() => this.loadModelOptions());
  }

  protected onDisconnect(): void {
    this.modelMenu.close();
    this.closeMessageMenu();
  }

  /**
   * Whether the Bot (DM) or any Bot of the Project (group) is working now, and what to show.
   * In a DM the Bot works while its chat session is queued or running a turn.
   */
  workingStatus(): { busy: boolean; label: string } {
    if (this._mode === "group") {
      const working = this.store
        .getBots(this._projectId)
        .filter((b) => b.state === "working");
      if (working.length === 0) return { busy: false, label: "" };
      const names = working.map((b) => b.name);
      const who =
        names.length <= 2 ? names.join(" and ") : `${names.length} Bots`;
      return { busy: true, label: `${who} ${names.length === 1 ? "is" : "are"} working` };
    }
    const sessionId = this.conv.sessionId;
    const session = sessionId ? this.store.getSession(sessionId) : undefined;
    const turnOpen = sessionId
      ? this.store.getSessionTurns(sessionId).some((t) => !t.finished)
      : false;
    const busy =
      turnOpen ||
      (session ? BUSY_STATES.has(session.state) : false) ||
      (this.sending && this._mode === "dm");
    if (!busy) return { busy: false, label: "" };
    const name = this.resolveActiveBot()?.name ?? "Bot";
    const activity = session?.activity ?? "thinking";
    const what =
      session?.state === "queued" && !turnOpen
        ? "Starting"
        : (ACTIVITY_LABELS[activity] ?? "Working");
    return { busy: true, label: `${name} · ${what}…` };
  }

  /** Steering is possible in a DM whose session is running a turn now. */
  private canSteer(): boolean {
    return this._mode === "dm" && !!this.conv.sessionId && this.workingStatus().busy;
  }

  /** Sets how the next message is delivered while the Bot works (Queue or Steer). */
  setDelivery(delivery: ChatDelivery): void {
    this.delivery = delivery;
    this.render();
    this.focusInput();
  }

  private closeMessageMenu(): void {
    if (!this.msgMenuEl) return;
    this.msgMenuEl.remove();
    this.msgMenuEl = null;
    document.removeEventListener("pointerdown", this.onPointerDownOutsideMsgMenu, true);
    document.removeEventListener("keydown", this.onMsgMenuKey, true);
  }

  /** Opens the right-click menu of `msg` at viewport point (`x`, `y`). */
  openMessageMenu(msg: ChatMessage, x: number, y: number): void {
    this.closeMessageMenu();
    const item = (
      action: string,
      label: string,
      iconName: Parameters<typeof icon>[0] | null,
      run: () => void,
    ): HTMLButtonElement =>
      el(
        "button",
        {
          className: "bs-msg-menu-item",
          attrs: {
            type: "button",
            role: "menuitem",
            "data-action": action,
            "data-msg-id": msg.msg_id,
          },
          onClick: () => {
            this.closeMessageMenu();
            run();
          },
        },
        [iconName ? icon(iconName) : null, label],
      );
    const menu = el(
      "div",
      {
        className: "bs-msg-menu",
        attrs: { role: "menu", "data-testid": "message-menu" },
      },
      [
        item("spin-off-task", "Spin off as Task", "arrow-up-right", () => {
          void this.spinOffTask(msg);
        }),
        item("copy-message", "Copy text", null, () => {
          void navigator.clipboard?.writeText(msg.body).catch(() => {});
        }),
      ],
    );
    this.root.appendChild(menu);
    this.msgMenuEl = menu;
    // Placed against the pane, kept inside it.
    const pane = this.getBoundingClientRect();
    const w = menu.offsetWidth || 180;
    const h = menu.offsetHeight || 72;
    const left = Math.max(4, Math.min(x - pane.left, pane.width - w - 4));
    const top = Math.max(4, Math.min(y - pane.top, pane.height - h - 4));
    menu.style.left = `${Math.round(left)}px`;
    menu.style.top = `${Math.round(top)}px`;
    document.addEventListener("pointerdown", this.onPointerDownOutsideMsgMenu, true);
    document.addEventListener("keydown", this.onMsgMenuKey, true);
    menu.querySelector<HTMLButtonElement>("button")?.focus();
  }

  /** The Bot whose model the composer shows: the Bot of a direct chat. */
  private modelBotId(): BotId | undefined {
    if (this._mode !== "dm") return undefined;
    return this._botId ?? this.resolveActiveBot()?.id;
  }

  private modelIndicator(): HTMLButtonElement | null {
    return this.root.querySelector<HTMLButtonElement>('[data-action="open-model-menu"]');
  }

  /** Reads what the current Bot runs, once per conversation (`force` reads it again). */
  private loadModelOptions(force = false): void {
    const botId = this.modelBotId();
    const key = this.convKey;
    if (!botId || !this.isConnected || this.modelLoading.has(key)) return;
    if (this.modelOptions.has(key) && !force) return;
    this.modelLoading.add(key);
    void this.client
      .bot_model_options({ bot_id: botId, project_id: this._projectId ?? null })
      .then(
        (options) => {
          this.modelOptions.set(key, options ?? null);
          if (options && key === this.convKey && this.modelMenu.isOpen) {
            this.modelMenu.setOptions(options);
          }
        },
        () => {
          // No indicator is better than a wrong one. A forced refresh keeps what it had.
          if (!this.modelOptions.has(key)) this.modelOptions.set(key, null);
        },
      )
      .finally(() => {
        this.modelLoading.delete(key);
        if (key === this.convKey) this.render();
      });
  }

  private toggleModelMenu(): void {
    if (this.modelMenu.isOpen) {
      this.modelMenu.close();
      return;
    }
    const options = this.modelOptions.get(this.convKey);
    if (!options) return;
    this.modelMenu.open(options);
    document.addEventListener("pointerdown", this.onPointerDownOutsideMenu, true);
    this.placeModelMenu();
    // The list of installed CLIs and the Bot's settings can have changed since the first read.
    this.loadModelOptions(true);
  }

  /** Puts the open popover above the indicator, inside the pane. */
  private placeModelMenu(): void {
    if (!this.modelMenu.isOpen) return;
    const indicator = this.modelIndicator();
    if (!indicator) {
      this.modelMenu.close();
      return;
    }
    indicator.setAttribute("aria-expanded", "true");
    const pane = this.getBoundingClientRect();
    const anchor = indicator.getBoundingClientRect();
    const style = this.modelMenu.element.style;
    // Its right edge is the indicator's; in a narrow pane it moves right to stay inside.
    const room = pane.width - this.modelMenu.element.offsetWidth - 8;
    const right = Math.min(pane.right - anchor.right, room);
    style.right = `${Math.max(8, Math.round(right))}px`;
    style.bottom = `${Math.max(8, Math.round(pane.bottom - anchor.top + 6))}px`;
  }

  /** Saves the user's choice for the current Bot and shows the result. */
  private async applyModelPick(choice: ModelPick): Promise<void> {
    const botId = this.modelBotId();
    const key = this.convKey;
    if (!botId) return;
    this.modelMenu.setNote(null);
    this.modelMenu.setBusy(true);
    try {
      const options = await this.client.bot_set_model({
        bot_id: botId,
        project_id: this._projectId ?? null,
        provider: choice.provider,
        model: choice.model,
        effort: choice.effort,
      });
      if (options) {
        this.modelOptions.set(key, options);
        if (key === this.convKey) {
          this.modelMenu.setOptions(options);
          if (options.pending_config_trust) {
            this.modelMenu.setNote({ kind: "warning", text: pendingConfigTrustNotice(options) });
          }
        }
      }
    } catch (err) {
      this.modelMenu.setNote({
        kind: "error",
        text: err instanceof Error ? err.message : String(err),
      });
    } finally {
      this.modelMenu.setBusy(false);
      if (key === this.convKey) this.render();
    }
  }

  /**
   * Loads stored messages once the current batch of property changes is done (a skin sets
   * `mode`, `projectId` and `botId` one after another; only the final conversation loads).
   */
  private scheduleHistoryLoad(force = false): void {
    if (force) this.historyForce = true;
    if (this.historyScheduled) return;
    this.historyScheduled = true;
    queueMicrotask(() => {
      this.historyScheduled = false;
      const forced = this.historyForce;
      this.historyForce = false;
      if (!this.isConnected || (this.conv.historyLoaded && !forced)) return;
      void this.loadHistory();
    });
  }

  /**
   * Loads the stored transcript of the current conversation (review-3 U5): a Bot's direct chat
   * (which also resumes its session after a restart) or a group channel with the Bots' answers.
   * Messages already in the pane that the history does not hold are kept after it.
   */
  async loadHistory(): Promise<void> {
    const conv = this.conv;
    conv.historyLoaded = true;
    try {
      let history: ChatMessage[] | undefined;
      if (this._mode === "group") {
        conv.lastGroupFlowId = this.latestGroupFlowId();
        history = await this.client.group_chat_history({
          channel_id: this.channelId,
          project_id: this._projectId ?? null,
        });
      } else {
        const botId = this._botId ?? this.store.getBots(this._projectId)[0]?.id;
        if (!botId) {
          conv.historyLoaded = false;
          return;
        }
        const res = await this.client.chat_history({
          bot_id: botId,
          project_id: this._projectId ?? null,
          session_id: conv.sessionId ?? null,
        });
        history = res?.messages;
        if (res?.session_id && !conv.sessionId) conv.sessionId = res.session_id;
        // Turns this pane already saw streaming are in the history now; don't show them twice.
        if (conv.sessionId) {
          for (const turn of this.store.getSessionTurns(conv.sessionId)) {
            if (turn.finished) conv.hiddenTurnIds.add(`turn_${turn.turn_id}`);
          }
        }
      }
      if (!Array.isArray(history)) return;
      conv.historyError = undefined;
      conv.messages = mergeHistory(history, conv.messages, conv.hiddenTurnIds);
    } catch (err) {
      conv.historyLoaded = false;
      conv.historyError = err instanceof Error ? err.message : String(err);
    } finally {
      // The pane may have been removed while the request was in flight; it renders again
      // from connectedCallback if it comes back.
      if (conv === this.conv && this.isConnected) {
        this.syncStreamingTurns();
        this.render();
      }
    }
  }

  focusInput(): void {
    this.root
      .querySelector<HTMLTextAreaElement>('[data-field="chat-input"]')
      ?.focus();
  }

  addMessage(msg: ChatMessage): void {
    this.conv.messages = [...this.conv.messages, msg];
    this.render();
  }

  /** Mirrors streamed agent turns of the active DM session into the message list. */
  protected onStoreUpdate(): void {
    this.syncStreamingTurns();
    this.refreshGroupOnNewMessage();
    this.render();
  }

  /** Reloads the group channel when the host reports a new message in it (a Bot's answer). */
  private refreshGroupOnNewMessage(): void {
    if (this._mode !== "group") return;
    const latest = this.store
      .getRecentFlows({ kind: "group_message", entityId: this.channelId, limit: 1 })
      .at(0);
    // `undefined` until the first history load has noted the latest message flow.
    if (this.conv.lastGroupFlowId === undefined) return;
    if (!latest || latest.id === this.conv.lastGroupFlowId) return;
    this.conv.lastGroupFlowId = latest.id;
    this.scheduleHistoryLoad(true);
  }

  private latestGroupFlowId(): string | null {
    return (
      this.store
        .getRecentFlows({ kind: "group_message", entityId: this.channelId, limit: 1 })
        .at(0)?.id ?? null
    );
  }

  private syncStreamingTurns(): void {
    const sessionId = this.conv.sessionId;
    if (this._mode !== "dm" || !sessionId) return;
    const turns = this.store.getSessionTurns(sessionId);
    if (turns.length === 0) return;
    const botName = this.resolveActiveBot()?.name ?? this._botId ?? "Bot";
    let changed = false;
    const next = [...this.conv.messages];
    for (const turn of turns) {
      const msgId = `turn_${turn.turn_id}`;
      if (this.conv.hiddenTurnIds.has(msgId)) continue;
      const failed = turn.final_state === "failed" || turn.final_state === "cancelled";
      const body =
        turn.assistant_text ||
        (turn.finished ? "" : turn.thinking_text ? "_Thinking…_" : "");
      const msg: ChatMessage = {
        msg_id: msgId,
        sender_kind: failed ? "system" : "bot",
        sender_id: this._botId ?? "bot",
        sender_name: failed ? `${botName} (${turn.final_state})` : botName,
        body,
        created_at_ms: turn.started_at_ms,
        streaming: !turn.finished,
      };
      const idx = next.findIndex((m) => m.msg_id === msgId);
      if (idx === -1) {
        next.push(msg);
        changed = true;
      } else if (
        next[idx].body !== msg.body ||
        next[idx].streaming !== msg.streaming ||
        next[idx].sender_name !== msg.sender_name
      ) {
        next[idx] = msg;
        changed = true;
      }
    }
    if (changed) {
      this.conv.messages = next;
    }
  }

  appendTaskCallback(cb: TaskCallbackEvent): void {
    this.addMessage({
      msg_id: `cb_${cb.task_session_id}_${Date.now()}`,
      sender_kind: "system",
      sender_id: cb.task_session_id,
      sender_name: "Task Completed",
      body: cb.summary,
      created_at_ms: Date.now(),
      task_callback: cb,
    });
  }

  private resolveActiveBot(): WorldBot | undefined {
    const bots = this.store.getBots(this._projectId);
    if (this._botId) {
      return bots.find((b) => b.id === this._botId) ?? this.store.getBots().find((b) => b.id === this._botId);
    }
    return bots[0];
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
    if (/(?:^|\s)@([a-zA-Z0-9_-]*)$/.test(this.draft)) {
      this.draft = this.draft.replace(
        /(?:^|\s)@([a-zA-Z0-9_-]*)$/,
        (full) => (full.startsWith(" ") ? " " : "") + `@${slug} `,
      );
    } else {
      const sep = this.draft.length > 0 && !this.draft.endsWith(" ") ? " " : "";
      this.draft = `${this.draft}${sep}@${slug} `;
    }
    this.mentionPrefix = null;
    this.render();
    const input = this.root.querySelector<HTMLTextAreaElement>(
      '[data-field="chat-input"]',
    );
    if (input) {
      input.focus();
      input.setSelectionRange(this.draft.length, this.draft.length);
    }
  }

  async sendCurrentDraft(): Promise<void> {
    const body = this.draft.trim();
    if (!body || this.sending) return;
    this.draft = "";
    if (this.canSteer() && this.delivery === "steer") {
      await this.steerBody(body);
      return;
    }
    await this.sendBody(body, true);
  }

  /**
   * Sends `body` as a steering instruction: the Bot stops its current reply and continues with
   * the instruction. A failed steer keeps the message as not sent; Retry sends it as a normal
   * (queued) message.
   */
  private async steerBody(body: string): Promise<void> {
    const sessionId = this.conv.sessionId;
    if (!sessionId) return;
    this.sending = true;
    this.errorMsg = null;
    this.mentionPrefix = null;
    const now = Date.now();
    const optimistic: ChatMessage = {
      msg_id: `local_${now}_${++localMessageSeq}`,
      sender_kind: "user",
      sender_id: "user",
      sender_name: "You",
      body,
      created_at_ms: now,
    };
    const conv = this.conv;
    conv.messages = [...conv.messages, optimistic];
    this.deliveredAs.set(optimistic.msg_id, "steer");
    this.followLatest = true;
    this.render();
    try {
      await this.client.session_steer({ session_id: sessionId, instruction: body });
      this.emitEvent("bs-message-sent", { body, mode: this._mode, delivery: "steer" });
    } catch (err) {
      conv.messages = conv.messages.map((m) =>
        m.msg_id === optimistic.msg_id ? { ...m, failed: true } : m,
      );
      if (conv === this.conv) {
        this.errorMsg = err instanceof Error ? err.message : String(err);
        if (!this.draft.trim()) this.draft = body;
      }
    } finally {
      this.sending = false;
      this.render();
      this.focusInput();
    }
  }

  /** Sends a failed message again (review-3 U23). */
  async retryMessage(msgId: string): Promise<void> {
    if (this.sending) return;
    const msg = this.conv.messages.find((m) => m.msg_id === msgId && m.failed);
    if (!msg) return;
    this.conv.messages = this.conv.messages.filter((m) => m !== msg);
    // The draft was restored with the same text when the send failed; Retry replaces it.
    if (this.draft.trim() === msg.body) this.draft = "";
    await this.sendBody(msg.body, false);
  }

  private async sendBody(body: string, restoreDraftOnFailure: boolean): Promise<void> {
    this.sending = true;
    this.errorMsg = null;
    this.mentionPrefix = null;

    const now = Date.now();
    const optimistic: ChatMessage = {
      msg_id: `local_${now}_${++localMessageSeq}`,
      sender_kind: "user",
      sender_id: "user",
      sender_name: "You",
      body,
      created_at_ms: now,
    };
    // The reply belongs to the conversation the message was sent from, even if the user
    // switches Bot or Project before the host answers.
    const conv = this.conv;
    const mode = this._mode;
    const projectId = this._projectId;
    if (mode === "dm" && this.workingStatus().busy) {
      this.deliveredAs.set(optimistic.msg_id, "queue");
    }
    conv.messages = [...conv.messages, optimistic];
    // The user's own message and the reply to it must be in view.
    this.followLatest = true;
    this.render();

    try {
      if (mode === "group") {
        const res = await this.client.group_chat_post({
          channel_id: this.channelId,
          project_id: projectId ?? null,
          body,
        });
        // The stored message replaces the optimistic one; the woken Bots answer in the
        // channel, and the pane reloads it when their messages arrive (review-3 U5).
        if (res?.msg_id) {
          conv.messages = conv.messages.map((m) =>
            m.msg_id === optimistic.msg_id ? { ...m, msg_id: res.msg_id } : m,
          );
        }
        if (conv === this.conv) this.scheduleHistoryLoad(true);
      } else {
        const targetBot =
          this._botId ?? this.store.getBots(projectId)[0]?.id ?? "bot_main";
        const res = await this.client.chat_send_message({
          bot_id: targetBot,
          project_id: projectId ?? null,
          session_id: conv.sessionId ?? null,
          body,
        });
        conv.sessionId = res.session_id;
        // Replies normally stream in as `session_output_delta` / `session_turn_finished`
        // World deltas (rendered via `onStoreUpdate`); older hosts may still return `reply`.
        if (res.reply) {
          conv.messages = [...conv.messages, res.reply];
        }
        if (conv === this.conv) this.syncStreamingTurns();
      }
      this.emitEvent("bs-message-sent", { body, mode });
    } catch (err) {
      // Keep the message visible as not sent, with Retry, and give the text back (U23).
      conv.messages = conv.messages.map((m) =>
        m.msg_id === optimistic.msg_id ? { ...m, failed: true } : m,
      );
      if (conv === this.conv) {
        this.errorMsg = err instanceof Error ? err.message : String(err);
        if (restoreDraftOnFailure && !this.draft.trim()) this.draft = body;
      }
    } finally {
      this.sending = false;
      this.render();
      this.focusInput();
    }
  }

  async spawnDraftAsTask(overridePrompt?: string): Promise<void> {
    const prompt = (overridePrompt ?? this.draft).trim();
    if (!prompt) return;
    this.errorMsg = null;
    if (!overridePrompt) {
      this.draft = "";
    }
    const title = prompt.split("\n")[0].slice(0, 64) || "Background task";
    try {
      const res = await this.client.session_spawn_task({
        bot_id: this._botId ?? this.store.getBots(this._projectId)[0]?.id ?? "bot_main",
        project_id: this._projectId ?? null,
        origin_session_id: this.conv.sessionId ?? null,
        title,
        distilled_brief: prompt,
        isolate_worktree: true,
      });
      this.emitEvent("bs-task-spawned", { sessionId: res.session_id });
      this.render();
    } catch (err) {
      this.errorMsg = err instanceof Error ? err.message : String(err);
      this.render();
    }
  }

  async spinOffTask(msg: ChatMessage): Promise<void> {
    this.errorMsg = null;
    const title = msg.body.split("\n")[0].slice(0, 64) || "Follow-up task";
    try {
      const res = await this.client.session_spawn_task({
        bot_id: this._botId ?? null,
        project_id: this._projectId ?? null,
        origin_session_id: this.conv.sessionId ?? null,
        title,
        distilled_brief: msg.body,
        isolate_worktree: true,
      });
      this.emitEvent("bs-task-spawned", { sessionId: res.session_id });
    } catch (err) {
      this.errorMsg = err instanceof Error ? err.message : String(err);
      this.render();
    }
  }

  protected render(): void {
    const prevInput = this.root.querySelector<HTMLTextAreaElement>(
      '[data-field="chat-input"]',
    );
    // Not `this.root.activeElement`: with focus in another shadow tree (an open drawer's
    // dialog) happy-dom's getter throws, and a browser gives the same answer either way.
    const hadFocus = !!prevInput && deepActiveElement() === prevInput;
    const caret = prevInput?.selectionStart ?? this.draft.length;
    // A render builds the list again, so it must put the scroll position back.
    const prevScrollTop = this.root.querySelector(".bs-chat-scroll")?.scrollTop ?? 0;
    clearElement(this.bodyEl);
    const panel = el("div", { className: "bs-panel bs-chat-shell" });
    const activeBot = this.resolveActiveBot();
    const bots = this.store.getBots(this._projectId);

    const heading =
      this._mode === "group"
        ? `# ${this.channelLabel()}`
        : (activeBot?.name ?? this._botId ?? "Main Coordinator");
    const roleLabel =
      this._mode === "group"
        ? `${bots.length} ${bots.length === 1 ? "Bot" : "Bots"} listening`
        : (activeBot?.role ?? "");

    panel.appendChild(
      el("header", { className: "bs-chat-topbar" }, [
        el("div", { className: "bs-chat-identity" }, [
          this._mode === "group"
            ? null
            : el("span", {
                className: `bs-dot bs-dot-${activeBot?.state ?? "idle"}`,
              }),
          el("h3", { className: "bs-chat-heading", text: heading }),
          roleLabel
            ? el("span", { className: "bs-chat-role", text: roleLabel })
            : null,
        ]),
      ]),
    );

    const scrollArea = el("div", { className: "bs-chat-scroll" });
    const col = el("div", { className: "bs-chat-column" });

    if (this.conv.messages.length === 0) {
      const monogram = (heading.replace(/^#\s*/, "")[0] ?? "B").toUpperCase();
      col.appendChild(
        el("div", { className: "bs-empty-stage" }, [
          el("div", { className: "bs-empty-monogram", text: monogram }),
          el("p", {
            className: "bs-empty-title",
            text:
              this._mode === "group"
                ? `Collaborate in #${this.channelLabel()}`
                : `Ask ${heading} anything`,
          }),
          el("p", {
            className: "bs-empty-sub",
            text: "Press Enter to chat instantly, or ⌘Enter to spin off a parallel background task.",
          }),
          el("div", { className: "bs-starter-row" }, [
            el("button", {
              className: "bs-starter-chip",
              text: "Summarize project status",
              attrs: { type: "button" },
              onClick: () => {
                this.draft = "Summarize the current project status and next priorities.";
                void this.sendCurrentDraft();
              },
            }),
            el(
              "button",
              {
                className: "bs-starter-chip bs-with-icon",
                attrs: { type: "button" },
                onClick: () => {
                  void this.spawnDraftAsTask("Audit repository health and test coverage");
                },
              },
              [icon("zap"), "Audit codebase in background task"],
            ),
          ]),
        ]),
      );
    }

    const working = this.workingStatus();
    for (const msg of this.conv.messages) {
      // A reply that has no text yet shows as the "working" row below instead.
      if (msg.streaming && !msg.body.trim()) continue;
      const menuable = !msg.failed && !msg.task_callback && !!msg.body.trim();
      const msgEl = el("div", {
        className: "bs-msg",
        attrs: {
          "data-msg-id": msg.msg_id,
          "data-sender-kind": msg.sender_kind,
          ...(msg.failed ? { "data-failed": "true" } : {}),
          ...(menuable
            ? { tabindex: "0", "aria-haspopup": "menu" }
            : {}),
        },
      });
      if (menuable) {
        msgEl.addEventListener("contextmenu", (ev) => {
          ev.preventDefault();
          this.openMessageMenu(msg, ev.clientX, ev.clientY);
        });
        msgEl.addEventListener("keydown", (ev) => {
          if (ev.key === "ContextMenu" || (ev.key === "F10" && ev.shiftKey)) {
            ev.preventDefault();
            const r = msgEl.getBoundingClientRect();
            this.openMessageMenu(msg, r.left + 12, r.bottom);
          }
        });
      }
      // In a direct chat every reply is from the same Bot: no name above each message.
      const showAuthor = !(this._mode === "dm" && msg.sender_kind === "bot");
      if (showAuthor) {
        msgEl.appendChild(
          el("div", { className: "bs-msg-head" }, [
            el("span", {
              className: "bs-msg-author",
              text: msg.sender_name ?? msg.sender_id,
            }),
          ]),
        );
      }

      const bodyContainer = el("div", { className: "bs-msg-body" });
      bodyContainer.appendChild(renderSafeMarkdown(msg.body));
      msgEl.appendChild(bodyContainer);

      if (msg.failed) {
        msgEl.appendChild(
          el("div", { className: "bs-msg-failed" }, [
            el("span", { text: "Not sent" }),
            el("button", {
              className: "bs-ghost-action",
              text: "Retry",
              attrs: {
                type: "button",
                "data-action": "retry-send",
                "data-msg-id": msg.msg_id,
                ...(this.sending ? { disabled: "disabled" } : {}),
              },
              onClick: () => void this.retryMessage(msg.msg_id),
            }),
          ]),
        );
      } else if (msg.task_callback) {
        const cb = msg.task_callback;
        msgEl.appendChild(
          el(
            "div",
            {
              className: "bs-callback-card",
              attrs: { "data-task-callback": cb.task_session_id },
            },
            [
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
                el(
                  "button",
                  {
                    className: "bs-ghost-action bs-with-icon",
                    attrs: { type: "button", "data-action": "inspect-callback" },
                    onClick: () => {
                      this.emitEvent("bs-inspect-session", {
                        sessionId: cb.task_session_id,
                      });
                    },
                  },
                  ["Inspect Task", icon("arrow-right")],
                ),
              ]),
            ],
          ),
        );
      } else {
        const how = this.deliveredAs.get(msg.msg_id);
        // "Queued" only while the reply before it is still running.
        if (how === "steer" || (how === "queue" && working.busy)) {
          msgEl.appendChild(
            el("div", {
              className: "bs-msg-delivery",
              attrs: { "data-delivery": how },
              text: how === "steer" ? "Steered the current reply" : "Queued · sent after the current reply",
            }),
          );
        }
      }

      col.appendChild(msgEl);
    }

    if (working.busy) {
      col.appendChild(
        el(
          "div",
          {
            className: "bs-working",
            attrs: { role: "status", "aria-live": "polite", "data-testid": "bot-working" },
          },
          [
            el("span", { className: "bs-working-dots", attrs: { "aria-hidden": "true" } }, [
              el("span"),
              el("span"),
              el("span"),
            ]),
            el("span", { text: working.label }),
          ],
        ),
      );
    }

    scrollArea.appendChild(col);
    panel.appendChild(scrollArea);

    const composerDock = el("div", { className: "bs-composer-dock" });
    const composerWrap = el("div", { className: "bs-composer-wrap" });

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
      composerWrap.appendChild(ac);
    }

    const steerable = this.canSteer();
    const composerBox = el("div", { className: "bs-composer-box" });
    const input = el("textarea", {
      className: "bs-composer-input",
      attrs: {
        rows: "1",
        placeholder:
          this._mode === "group"
            ? `Message #${this.channelLabel()} (@ to mention a Bot)…`
            : steerable
              ? this.delivery === "steer"
                ? `Steer ${heading}: interrupts and redirects the current reply…`
                : `Queue a message: ${heading} reads it after the current reply…`
              : `Message ${heading}…`,
        "data-field": "chat-input",
      },
    });
    input.value = this.draft;

    const autoSize = (ta: HTMLTextAreaElement): void => {
      ta.style.height = "auto";
      ta.style.height = `${Math.min(150, Math.max(22, ta.scrollHeight))}px`;
    };

    input.addEventListener("input", () => {
      this.draft = input.value;
      autoSize(input);
      const sendBtn = this.root.querySelector<HTMLButtonElement>(
        '[data-action="send-chat"]',
      );
      if (sendBtn) {
        sendBtn.disabled = !this.draft.trim() || this.sending;
      }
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
      if (ev.key === "Enter" && (ev.metaKey || ev.ctrlKey)) {
        ev.preventDefault();
        void this.spawnDraftAsTask();
        return;
      }
      if (ev.key === "Enter" && !ev.shiftKey) {
        ev.preventDefault();
        void this.sendCurrentDraft();
      }
    });

    const quickMentions = el("div", { className: "bs-composer-hints" });
    if (this._mode === "group") {
      for (const bot of bots.slice(0, 4)) {
        const slug = bot.id.replace(/^bot_/, "");
        quickMentions.appendChild(
          el("button", {
            className: "bs-mention-pill",
            text: `@${slug}`,
            attrs: { type: "button", title: `Mention ${bot.name}` },
            onClick: () => this.applyMention(bot),
          }),
        );
      }
    } else if (steerable) {
      const opt = (value: ChatDelivery, label: string, title: string): HTMLButtonElement =>
        el("button", {
          text: label,
          attrs: {
            type: "button",
            "data-delivery": value,
            "aria-pressed": String(this.delivery === value),
            title,
          },
          onClick: () => this.setDelivery(value),
        });
      quickMentions.appendChild(
        el(
          "div",
          {
            className: "bs-delivery-toggle",
            attrs: { role: "group", "aria-label": "While the Bot is working", "data-testid": "delivery-toggle" },
          },
          [
            opt("queue", "Queue", "Send after the current reply ends"),
            opt("steer", "Steer", "Interrupt the current reply and redirect it now"),
          ],
        ),
      );
    } else {
      quickMentions.appendChild(
        el("span", {
          className: "bs-muted",
          attrs: { style: "font-size: 11px;" },
          text: "↵ send · ⌘↵ background task",
        }),
      );
    }

    const modelOptions = this.modelBotId() ? this.modelOptions.get(this.convKey) : null;
    let modelIndicator: HTMLButtonElement | null = null;
    if (modelOptions) {
      const parts = modelIndicatorParts(modelOptions);
      modelIndicator = el(
        "button",
        {
          className: "bs-model-indicator",
          attrs: {
            type: "button",
            "data-action": "open-model-menu",
            "aria-haspopup": "dialog",
            "aria-expanded": String(this.modelMenu.isOpen),
            title: parts.title,
            "aria-label": parts.title,
          },
          onClick: () => this.toggleModelMenu(),
        },
        [
          providerIcon(parts.providerId),
          el("span", { className: "bs-model-indicator-name", text: parts.model }),
          parts.effort
            ? el("span", { className: "bs-model-indicator-effort", text: parts.effort })
            : null,
        ],
      );
    }

    const actions = el("div", { className: "bs-composer-actions" }, [
      modelIndicator,
      el(
        "button",
        {
          className: "bs-task-shortcut-btn bs-with-icon",
          attrs: {
            type: "button",
            "data-action": "spawn-draft-task",
            title: "Run prompt as an isolated background Task (⌘Enter)",
          },
          onClick: () => void this.spawnDraftAsTask(),
        },
        [icon("zap"), "Task"],
      ),
      el(
        "button",
        {
          className: "bs-send-btn",
          attrs: {
            type: "button",
            "data-action": "send-chat",
            title: steerable
              ? this.delivery === "steer"
                ? "Steer the current reply (Enter)"
                : "Queue message (Enter)"
              : "Send message (Enter)",
            "aria-label": steerable
              ? this.delivery === "steer"
                ? "Steer the current reply"
                : "Queue message"
              : "Send message",
            ...(this.sending ? { disabled: "disabled" } : {}),
          },
          onClick: () => void this.sendCurrentDraft(),
        },
        [icon("arrow-up")],
      ),
    ]);

    composerBox.append(
      input,
      el("div", { className: "bs-composer-bar" }, [quickMentions, actions]),
    );
    composerWrap.appendChild(composerBox);

    if (this.errorMsg) {
      composerWrap.appendChild(
        el("div", { className: "bs-error", text: this.errorMsg }),
      );
    }
    if (this.conv.historyError) {
      composerWrap.appendChild(
        el("div", {
          className: "bs-muted",
          attrs: { "data-testid": "history-error" },
          text: `Earlier messages could not be loaded: ${this.conv.historyError}`,
        }),
      );
    }

    composerDock.appendChild(composerWrap);
    panel.appendChild(composerDock);
    this.bodyEl.appendChild(panel);

    // Follow the latest message, or stay where the user scrolled to (see `followLatest`).
    scrollArea.scrollTop = this.followLatest ? scrollArea.scrollHeight : prevScrollTop;
    scrollArea.addEventListener(
      "scroll",
      () => {
        // A list that a render took out of the page reports nothing useful.
        if (!scrollArea.isConnected) return;
        const fromBottom =
          scrollArea.scrollHeight - scrollArea.scrollTop - scrollArea.clientHeight;
        this.followLatest = fromBottom <= FOLLOW_LATEST_SLACK_PX;
      },
      { passive: true },
    );
    if (hadFocus) {
      input.focus();
      input.setSelectionRange(caret, caret);
    }
    // The composer was built again: the open popover follows its new indicator.
    this.placeModelMenu();
  }
}
