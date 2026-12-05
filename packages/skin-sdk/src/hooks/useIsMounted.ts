import { useCallback, useEffect, useRef } from "react";

/**
 * Returns a function that says whether the component is still on the page. Code that waited
 * for the host asks it before it sets state:
 *
 *   const isMounted = useIsMounted();
 *   const saved = await client.bot_set_model(args);
 *   if (isMounted()) setOptions(saved);
 */
export function useIsMounted(): () => boolean {
  const mounted = useRef(false);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);
  return useCallback(() => mounted.current, []);
}
