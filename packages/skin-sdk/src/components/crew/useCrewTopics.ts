import { useState } from "react";
import { notifyBotChatsChanged } from "../../hooks/useBotChats.js";
import { useCrewChats } from "../../hooks/useCrewChats.js";
import { useSkinClient, useWorld } from "../../sdk-context.js";
import { errorMessage } from "../../utils/errors.js";
import { useApprovals } from "../approvals/approvals-store.js";
import { crewTopics, type Topic } from "./topics.js";

/** Every topic of the crew, current. Call it one time in a skin and pass the result down. */
export function useCrewTopics(): Topic[] {
  return crewTopics(useWorld(), useCrewChats(), useApprovals());
}

/** Finishes a topic: it leaves the left side and stays in "Finished" on its page. */
export function useFinishTopic(): { finish: (topic: Topic) => void; error: string | null } {
  const client = useSkinClient();
  const [error, setError] = useState<string | null>(null);
  const finish = (topic: Topic): void => {
    setError(null);
    client.chat_finish({ session_id: topic.sessionId }).then(
      () => notifyBotChatsChanged(client, topic.botId),
      (err: unknown) => setError(`Cannot finish the topic: ${errorMessage(err)}`),
    );
  };
  return { finish, error };
}
