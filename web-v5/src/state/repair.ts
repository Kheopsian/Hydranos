import { ApiError, open, send } from "../api/client";
import type { Repaired, Startup } from "../api/types";

/** Converts the database, and gives where its copy is. The daemon copies it first. */
export async function repair(): Promise<string> {
  try {
    const { repaired, results } = await send<Repaired>("POST", "/api/store/repair");
    if (repaired) return results?.[0]?.backup ?? "";
    throw new Error(results?.[0]?.error ?? "?");
  } catch (e) {
    // A conversion that fails says why beside the database it is about.
    const why = e instanceof ApiError && (e.body as Repaired | undefined)?.results?.[0]?.error;
    throw why ? new Error(why) : e;
  }
}

/** Restarts the daemon, and waits until the new one answers. */
export async function restarted(every = 1000): Promise<void> {
  const { uptime } = await open<Startup>("/api/startup");
  await send("POST", "/api/settings/restart");
  for (;;) {
    await new Promise((then) => setTimeout(then, every));
    try {
      // The old one still answers for a moment.
      if ((await open<Startup>("/api/startup")).uptime < uptime) return;
    } catch {
      // Not back yet.
    }
  }
}
