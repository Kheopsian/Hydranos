import { signal } from "@preact/signals";
import { ensureSession } from "./client";
import { receive } from "../state/settings";
import type { Status } from "./types";

export const status = signal<Status | null>(null);
/** False once frames stop coming: the figures on screen are old. */
export const live = signal(true);

const RETRY_MS = 3000;
/** The daemon sends a status every second. */
const SILENT_MS = 6000;

/** Follow the daemon. Returns the way to stop. */
export function follow(): () => void {
  let source: EventSource | null = null;
  let retry: ReturnType<typeof setTimeout> | undefined;
  let silent: ReturnType<typeof setTimeout> | undefined;
  // Each connection attempt has a number, so one that finishes late, after a
  // stop or a newer attempt, opens nothing.
  let attempt = 0;

  const close = () => {
    attempt++;
    clearTimeout(retry);
    clearTimeout(silent);
    source?.close();
    source = null;
  };

  const again = () => {
    close();
    live.value = false;
    retry = setTimeout(connect, RETRY_MS);
  };

  const heard = () => {
    live.value = true;
    clearTimeout(silent);
    silent = setTimeout(again, SILENT_MS);
  };

  const connect = async () => {
    close();
    const mine = attempt;
    try {
      await ensureSession();
    } catch {
      if (mine === attempt) again();
      return;
    }
    if (mine !== attempt) return;
    source = new EventSource("/api/events?hydrate=0");
    silent = setTimeout(again, SILENT_MS);
    source.onmessage = (event: MessageEvent<string>) => {
      const frame = JSON.parse(event.data) as { event: string; data: unknown };
      if (frame.event === "ui_settings") receive(frame.data as Record<string, unknown>);
      if (frame.event !== "status_snapshot") return;
      heard();
      status.value = frame.data as Status;
    };
    source.onerror = () => {
      // The browser reconnects by itself unless the daemon refused.
      if (source?.readyState === EventSource.CLOSED) again();
    };
  };

  // A hidden page keeps no stream open: browsers do not slow one down.
  const seen = () => (document.hidden ? close() : void connect());
  document.addEventListener("visibilitychange", seen);
  seen();

  return () => {
    document.removeEventListener("visibilitychange", seen);
    close();
    status.value = null;
    live.value = true;
  };
}
