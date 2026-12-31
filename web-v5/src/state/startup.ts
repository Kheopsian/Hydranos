import { computed } from "@preact/signals";
import { send } from "../api/client";
import { readStatus, status } from "../api/stream";

/** The engines set to start paused that nobody let go yet. */
export const startHeld = computed<readonly string[]>(() => (status.value?.engines ?? []).filter((e) => e.stats.held).map((e) => e.id));

/** Lets them all go. The torrents stopped by hand stay stopped. */
export async function startEngines(): Promise<void> {
  await send("POST", "/api/startup-pause/release");
  await readStatus();
}
