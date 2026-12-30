import { api } from "../api/client";
import type { Detail, Role, Torrent, TrackerState } from "../api/types";
import { uptime } from "../format";
import { t } from "../i18n";
import { engineOf } from "./selection";

/** One copy of a torrent, as an address names it. */
export interface Place {
  hash: string;
  agent: string;
}

/** The torrent in "#/<role>/<info hash>/<copy>", or null. */
export function placeIn(address: string): Place | null {
  const [, , hash = "", agent = ""] = /^#?\/?([^/?]*)\/([^/?]*)\/([^/?]*)/.exec(address) ?? [];
  if (!/^[0-9a-f]{40,64}$/i.test(hash) || !agent) return null;
  try {
    return { hash: hash.toLowerCase(), agent: decodeURIComponent(agent) };
  } catch {
    return null;
  }
}

/** The daemon answers for its own torrents only, each role for its engines. */
export const readDetail = (role: Role, { hash, agent }: Place) =>
  api<Detail>(`/api/${role}/torrents/${hash}?engine=${encodeURIComponent(engineOf({ agent }) ?? "")}`);

/**
 * The torrent as a row of the list, which the details complete. `held` is its
 * row when the list has it: only that one knows of its disk and why a tracker
 * refuses it.
 */
export function rowOf({ hash, agent }: Place, detail: Detail | null, held?: Torrent): Torrent | null {
  if (!detail) return held ?? null;
  return {
    files_absent: false,
    // Only the list says which one.
    tracker_error_class: detail.tracker_error ? "other" : "",
    ...held,
    info_hash: hash,
    agent,
    name: detail.name,
    state: detail.state,
    total_size: detail.total_size,
    progress: detail.progress,
    checking_progress: detail.checking_progress,
    check_queued: detail.check_queued,
    torrent_error: detail.torrent_error,
    tracker_host: detail.tracker_host,
    category: detail.category,
    tags: Object.keys(detail.tag_since).sort(),
    save_path: detail.save_path,
    seed_only: detail.seed_only,
    num_seeds: detail.num_seeds,
    num_peers: detail.num_peers,
    added_time: detail.added_time,
    upload_rate: detail.upload_rate,
    download_rate: detail.download_rate,
    ratio: detail.ratio,
  };
}

/** Its host. The rest of the address can hold a passkey, and is never shown. */
export const hostOf = (url: string) => /^\w+:\/\/(?:[^@/]*@)?(\[[^\]]+\]|[^/:?#]+)/.exec(url)?.[1] ?? "?";

/**
 * What a tracker answered, without the addresses it may repeat. The daemon has
 * masked most of them, and leaves "<url>): " in front of what was said.
 */
export const cleaned = (message: string) =>
  message
    .replace(/<url>\)?:?\s*/g, "")
    .replace(/\b\w+:\/\/[^\s)]+/g, "…")
    .replace(/[\s:]+$/, "")
    .trim();

/** Both address families often fail the same way: said once. */
export function once(message: string): string {
  const [, v4, v6] = /^v4: (.*) \| v6: (.*)$/s.exec(message) ?? [];
  return v4 !== undefined && v4 === v6 ? v4 : message;
}

/** How the announces of a torrent go, in a few words. */
export function announces(trackers: readonly TrackerState[], stopped: boolean) {
  const now = trackers[0]?.endpoints[0];
  if (stopped) return { bad: false, text: t("tracker.stopped"), message: "", last: now?.last_announce ?? -1 };
  if (!now || now.status === "never") {
    const most = now?.next_announce_eta_max ?? -1;
    const text = most > 0 ? t("tracker.never_yet", { time: atLeastOne(most) }) : t("tracker.never");
    return { bad: false, text, message: "", last: -1 };
  }
  const bad = now.status === "error";
  const state = t(bad ? "tracker.error" : "tracker.working");
  const next = now.next_announce;
  return {
    bad,
    text: next > 0 ? t("tracker.next", { state, time: atLeastOne(next) }) : state,
    message: cleaned(now.message),
    last: now.last_announce,
  };
}

/** "0 min" would read as never. */
export const atLeastOne = (seconds: number) => uptime(Math.max(60, seconds));

/** The limit that holds: the narrower of its own and its engine's. 0 is none. */
export const narrower = (own: number, engine: number) => (own && engine ? Math.min(own, engine) : own || engine);
