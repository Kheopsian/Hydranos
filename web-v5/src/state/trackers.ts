import { api } from "../api/client";
import type { Place } from "./detail";

/** Asked in order: the next tier is only tried when one fails. */
export type Tiers = readonly (readonly string[])[];

const at = ({ hash, agent }: Place) => `/api/torrents/${hash}/trackers?engine=${encodeURIComponent(agent)}`;

/** The addresses hold passkeys: read when they are asked for, and kept nowhere. */
export async function readTiers(place: Place): Promise<Tiers> {
  return (await api<{ trackers: Tiers }>(at(place))).trackers;
}

export const saveTiers = (place: Place, tiers: Tiers) =>
  api(at(place), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ op: "set", tiers }),
  });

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

/** As the daemon takes them. A UDP tracker has no usual port. */
export const isAnnounce = (url: string) =>
  /^https?:\/\/[^/?#\s]+\S*$/.test(url) || /^udp:\/\/[^/?#\s]+:\d+(\/\S*)?$/i.test(url);

const NAMES = ["passkey", "authkey", "torrent_pass", "key", "auth"];

/** The key in an address, or null: never a guess, since the user pastes it somewhere. */
export function passkeyOf(url: string): string | null {
  if (!URL.canParse(url)) return null;
  const { searchParams, pathname } = new URL(url);
  for (const name of NAMES) {
    const value = searchParams.get(name);
    if (value) return value;
  }
  const parts = pathname.split("/").filter(Boolean);
  const i = parts.findIndex((p) => /^announce(\.php)?$/i.test(p));
  if (i < 0) return null;
  return [parts[i + 1], parts[i - 1]].find((p) => p && /^[\w-]{16,}$/.test(p)) ?? null;
}
