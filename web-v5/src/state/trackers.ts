import { api } from "../api/client";
import { t } from "../i18n";
import type { Place } from "./detail";

/** In a tier, the first that answers is enough. Whether the next tiers are used too is up to the daemon. */
export type Tiers = readonly (readonly string[])[];

const at = ({ hash, agent }: Place) => `/api/torrents/${hash}/trackers?engine=${encodeURIComponent(agent)}`;

/** The addresses hold passkeys: read when they are asked for, and kept nowhere. */
export async function readTiers(place: Place): Promise<Tiers> {
  return (await api<{ trackers: Tiers }>(at(place))).trackers;
}

/** Replace them. The daemon takes any list: one that changed since it was read is not overwritten. */
export async function saveTiers(place: Place, before: Tiers, tiers: Tiers): Promise<void> {
  if (asText(await readTiers(place)) !== asText(before)) throw new Error(t("tracker.changed"));
  await api(at(place), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ op: "set", tiers }),
  });
}

/** One address per line, and an empty line between two tiers. */
export const asText = (tiers: Tiers) => tiers.map((tier) => tier.join("\n")).join("\n\n");
export function asTiers(text: string): Tiers {
  const tiers: string[][] = [[]];
  for (const line of text.split("\n").map((l) => l.trim())) {
    if (line) tiers.at(-1)?.push(line);
    else tiers.push([]);
  }
  return tiers.filter((tier) => tier.length);
}

/** What the daemon takes. A UDP tracker has no usual port. */
export function isAnnounce(url: string): boolean {
  if (/^https?:\/\/[^/?#\s]+\S*$/.test(url)) return true;
  const port = Number(/^udp:\/\/[^/?#\s]+:(\d+)([/?]\S*)?$/i.exec(url)?.[1]);
  return port > 0 && port < 65536;
}

const NAMES = ["passkey", "authkey", "torrent_pass", "key", "auth"];

function parse(url: string): URL | null {
  try {
    return new URL(url);
  } catch {
    return null;
  }
}

/** The key in an address, or null: never a guess, since the user pastes it somewhere. */
export function passkeyOf(url: string): string | null {
  const { searchParams, pathname } = parse(url) ?? {};
  if (!searchParams || !pathname) return null;
  for (const name of NAMES) {
    const value = searchParams.get(name);
    if (value) return value;
  }
  const parts = pathname.split("/").filter(Boolean);
  const i = parts.findIndex((p) => /^announce(\.php)?$/i.test(p));
  if (i < 0) return null;
  return [parts[i + 1], parts[i - 1]].find((p) => p && /^[\w-]{16,}$/.test(p)) ?? null;
}

/** Each passkey once, under a name of its own: the host, with a number when it has several. */
export function passkeysOf(tiers: Tiers): { host: string; key: string }[] {
  const found: { host: string; key: string }[] = [];
  for (const url of tiers.flat()) {
    const key = passkeyOf(url);
    const host = parse(url)?.host ?? "";
    if (key && !found.some((f) => f.host === host && f.key === key)) found.push({ host, key });
  }
  return found.map(({ host, key }, i) => {
    const place = found.slice(0, i).filter((f) => f.host === host).length + 1;
    return { host: place > 1 ? `${host} (${place})` : host, key };
  });
}
