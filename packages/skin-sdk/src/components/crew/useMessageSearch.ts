import { useEffect, useState } from "react";
import { useSkinClient } from "../../sdk-context.js";
import type { MessageHit } from "../../types.js";

/** The search reads all messages: it waits until the user stops typing for this long. */
const WAIT_MS = 200;
/** One letter is in nearly every message. */
const MIN_CHARS = 2;

/** The messages with the words of `query`, for the search. Empty until the host answers. */
export function useMessageSearch(query: string): MessageHit[] {
  const client = useSkinClient();
  const [found, setFound] = useState<{ query: string; hits: MessageHit[] }>({ query: "", hits: [] });
  useEffect(() => {
    if (query.length < MIN_CHARS) return;
    let cancelled = false;
    const timer = setTimeout(() => {
      client.crew_search_messages({ query }).then(
        (hits) => {
          if (!cancelled) setFound({ query, hits: Array.isArray(hits) ? hits : [] });
        },
        // The other results stay; the next letter asks again.
        () => {},
      );
    }, WAIT_MS);
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
  }, [client, query]);
  // While the user types on, the last results stay, so the list does not jump.
  return found.query && query.startsWith(found.query) ? found.hits : [];
}
