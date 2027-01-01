import type { Key } from "../i18n";
import { save, settings } from "./settings";

/** What needs care in how this daemon is set up. It lists one for as long as that is so. */
export interface Notice {
  id: string;
  /** In English, for one this version does not know. */
  title: string;
  body: string;
}

/** Those with a text of their own. */
export const KNOWN: Readonly<Record<string, { title: Key; body: Key } | undefined>> = {
  "download-roots-unset": { title: "notice.download_roots", body: "notice.download_roots_about" },
};

const SEEN = "notices_seen";
function seen(): readonly string[] {
  const held = settings.value[SEEN];
  return Array.isArray(held) ? held.filter((id) => typeof id === "string") : [];
}

export const unseen = (all: readonly Notice[]) => all.filter((n) => !seen().includes(n.id));

/** Not shown again, on any device. */
export const acknowledge = (id: string) => save(SEEN, [...new Set([...seen(), id])]);
