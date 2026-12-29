import { type Signal, useSignal } from "@preact/signals";
import { useEffect } from "preact/hooks";

export interface Polled<T> {
  data: T | null;
  failed: boolean;
}

/**
 * Ask again every `every` ms while the page is visible. After a failure the
 * last good answer stays, and `failed` says it is no longer fresh.
 */
export function usePolled<T>(ask: () => Promise<T>, every: number): Signal<Polled<T>> {
  const state = useSignal<Polled<T>>({ data: null, failed: false });
  useEffect(() => {
    let stopped = false;
    let last = 0;
    const run = async () => {
      if (document.hidden) return;
      last = Date.now();
      try {
        const data = await ask();
        if (!stopped) state.value = { data, failed: false };
      } catch {
        if (!stopped) state.value = { data: state.value.data, failed: true };
      }
    };
    const back = () => {
      if (Date.now() - last >= every) void run();
    };
    void run();
    const timer = setInterval(run, every);
    document.addEventListener("visibilitychange", back);
    return () => {
      stopped = true;
      clearInterval(timer);
      document.removeEventListener("visibilitychange", back);
    };
  }, []);
  return state;
}
