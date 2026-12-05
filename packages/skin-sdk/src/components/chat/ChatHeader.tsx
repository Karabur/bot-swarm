import type { ReactNode } from "react";
import { useWorld } from "../../sdk-context.js";
import { StatusDot } from "../../ui/StatusDot.js";
import { activeBot, chatHeading } from "./chat-status.js";
import type { ChatTarget } from "./conversation.js";

export interface ChatHeaderProps {
  target: ChatTarget;
}

/** The top bar of the chat pane: who the conversation is with. */
export function ChatHeader({ target }: ChatHeaderProps): ReactNode {
  const world = useWorld();
  const bot = activeBot(world, target);
  const group = target.mode === "group";
  const botCount = world.getBots(target.projectId).length;
  const role = group
    ? `${botCount} ${botCount === 1 ? "Bot" : "Bots"} listening`
    : (bot?.role ?? "");

  return (
    <header className="bs-chat-topbar">
      <div className="bs-chat-identity">
        {!group && <StatusDot state={bot?.state ?? "idle"} />}
        <h3 className="bs-chat-heading">{chatHeading(world, target)}</h3>
        {role && <span className="bs-chat-role">{role}</span>}
      </div>
    </header>
  );
}
