import { useCallback, useEffect, useRef, useState } from "react";

const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** Call `fn` again and again - never twice at once, and not while the tab is
 *  in the background. `fn` has to be the same function on every render. */
export function usePoll<T>(fn: () => Promise<T>, everyMs = 2000) {
  const [data, setData] = useState<T | null>(null);
  const [error, setError] = useState<string | null>(null);
  const now = useRef(() => {});

  useEffect(() => {
    let timer = 0;
    let running = false;
    let again = false;
    let stopped = false;
    const poll = async () => {
      window.clearTimeout(timer);
      if (running) {
        again = true; // the running request may have missed what just changed
        return;
      }
      running = true;
      do {
        again = false;
        try {
          const result = await fn();
          if (stopped) return;
          setData(result);
          setError(null);
        } catch (e) {
          if (stopped) return;
          setError(message(e));
        }
      } while (again);
      running = false;
      if (!document.hidden) timer = window.setTimeout(poll, everyMs);
    };
    const onVisible = () => void (document.hidden || poll());
    now.current = () => void poll();
    document.addEventListener("visibilitychange", onVisible);
    void poll();
    return () => {
      stopped = true;
      window.clearTimeout(timer);
      document.removeEventListener("visibilitychange", onVisible);
    };
  }, [fn, everyMs]);

  const refresh = useCallback(() => now.current(), []);
  return { data, error, refresh };
}

/** What buttons do: one thing at a time, and if it fails, say why until the
 *  next try. `after` runs either way - a failed request may have done half. */
export function useAction(after?: () => void) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  /** Resolves to true if it worked. */
  const run = async (fn: () => Promise<unknown>) => {
    setBusy(true);
    setError(null);
    try {
      await fn();
      return true;
    } catch (e) {
      setError(message(e));
      return false;
    } finally {
      setBusy(false);
      after?.();
    }
  };
  return { busy, error, run };
}
