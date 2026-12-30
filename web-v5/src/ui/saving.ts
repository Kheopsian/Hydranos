import { useSignal } from "@preact/signals";

/** One thing at a time to send, and whether the last one failed. */
export function useSaving() {
  const busy = useSignal(false);
  const failed = useSignal(false);
  /** Whether it went through. */
  const run = async (send: () => Promise<unknown>): Promise<boolean> => {
    if (busy.value) return false;
    busy.value = true;
    failed.value = false;
    try {
      await send();
    } catch {
      failed.value = true;
    }
    busy.value = false;
    return !failed.value;
  };
  return { busy, failed, run };
}
