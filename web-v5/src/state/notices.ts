import { api, open } from "../api/client";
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
  "network-storage": { title: "notice.storage", body: "notice.storage_about" },
};

/** What the daemon lists, and the share its database is on, which it only says with the setup. */
export async function readNotices(): Promise<Notice[]> {
  const [all, { network_storage }] = await Promise.all([api<Notice[]>("/api/notices"), open<{ network_storage?: string }>("/api/setup")]);
  return network_storage ? [{ id: "network-storage", title: "", body: "" }, ...all] : all;
}

const SEEN = "notices_seen";
function seen(): readonly string[] {
  const held = settings.value[SEEN];
  return Array.isArray(held) ? held.filter((id) => typeof id === "string") : [];
}

export const unseen = (all: readonly Notice[]) => all.filter((n) => !seen().includes(n.id));

/** Not shown again, on any device. */
export const acknowledge = (id: string) => save(SEEN, [...new Set([...seen(), id])]);
