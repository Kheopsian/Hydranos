import { useSignal } from "@preact/signals";

/** One thing at a time to send, and whether and why the last one failed. */
export function useSaving() {
  const busy = useSignal(false);
  const failed = useSignal(false);
  const reason = useSignal("");
  /** Whether it went through. */
  const run = async (send: () => Promise<unknown>): Promise<boolean> => {
    if (busy.value) return false;
    busy.value = true;
    failed.value = false;
    try {
      await send();
    } catch (e) {
      failed.value = true;
      reason.value = e instanceof Error ? e.message : String(e);
    }
    busy.value = false;
    return !failed.value;
  };
  return { busy, failed, reason, run };
}
