import { api } from "../api/client";

/** One look at a race that is still downloading. */
export interface Snapshot {
  ts: number;
  progress: number;
  download_rate: number;
  peers: number;
  /** The ten peers that sent the most then, as JSON. Absent without any. */
  peers_json?: string;
}
export interface RaceEvent {
  ts: number;
  event: string;
  size: number;
  /** Seconds from added to completed. */
  download_time: number;
  upload_total: number;
  download_total: number;
}
/** /api/race/timeline/:hash */
export interface Timeline {
  events: readonly RaceEvent[];
  snapshots: readonly Snapshot[];
}

export interface Sender {
  ip: string;
  client: string;
  dl_speed: number;
  progress: number;
}
export interface Moment {
  /** Seconds since the race began. */
  at: number;
  progress: number;
  rate: number;
  peers: number;
  senders: readonly Sender[];
}
export interface Racer {
  ip: string;
  points: { at: number; progress: number }[];
  /** When it was first seen whole. */
  finished: number | null;
}
export interface Finish {
  took: number;
  average: number;
  ratio: number;
}

/** The only engine the daemon records. */
export const RECORDED = "race";
/** Other racers drawn. */
const DRAWN = 5;

export const readTimeline = (hash: string, engine: string) =>
  api<Timeline>(`/api/race/timeline/${hash}?engine=${encodeURIComponent(engine)}`);

function peersOf(snapshot: Snapshot): Sender[] {
  try {
    const found: unknown = JSON.parse(snapshot.peers_json || "[]");
    return Array.isArray(found) ? found : [];
  } catch {
    return [];
  }
}

/** The last race of a torrent, or null when nothing was recorded of it. */
export function raceOf({ events, snapshots }: Timeline) {
  // Added again after a removal, it keeps what was recorded the first time.
  const added = events.findLast((e) => e.event === "added");
  const since = added?.ts ?? 0;
  // The first one: a file fetched again later completes it once more.
  const completed = events.find((e) => e.event === "completed" && e.ts >= since);
  const seen = snapshots.filter((s) => s.ts >= since && (!completed || s.ts <= completed.ts));
  // Exact when it is over: "added" is only written at the daemon's next look.
  const exact = completed && completed.download_time > 0 ? completed.ts - completed.download_time : undefined;
  const start = exact ?? added?.ts ?? seen[0]?.ts;
  if (start === undefined) return null;

  const racers = new Map<string, Racer>();
  const moments = seen.map((s): Moment => {
    const at = Math.max(0, s.ts - start);
    const peers = peersOf(s);
    for (const { ip, progress } of peers) {
      let racer = racers.get(ip);
      // Whole from the start, it seeds. At 0 it may not have said what it has.
      if (!racer && progress > 0 && progress < 1) racers.set(ip, (racer = { ip, points: [], finished: null }));
      if (!racer || racer.finished !== null) continue;
      racer.points.push({ at, progress });
      if (progress >= 1) racer.finished = at;
    }
    return {
      at,
      progress: s.progress,
      rate: s.download_rate,
      peers: s.peers,
      senders: peers.filter((p) => p.dl_speed > 0).sort((a, b) => b.dl_speed - a.dl_speed),
    };
  });

  const all = [...racers.values()];
  const reached = (r: Racer) => r.points.at(-1)?.progress ?? 0;
  const ahead = all
    .filter((r): r is Racer & { finished: number } => r.finished !== null)
    .sort((a, b) => a.finished - b.finished);
  const behind = all.filter((r) => r.finished === null).sort((a, b) => reached(b) - reached(a));
  const took = completed ? completed.ts - start : null;
  const first = ahead[0];
  const before = ahead.at(-1);
  const after = (name: string) => {
    const found = events.find((e) => e.event === name && e.ts >= since);
    return found ? Math.max(0, found.ts - start) : null;
  };
  const finish: Finish | null =
    completed && took !== null
      ? {
          took,
          average: took > 0 ? completed.size / took : 0,
          ratio: completed.download_total > 0 ? completed.upload_total / completed.download_total : 0,
        }
      : null;
  return {
    finish,
    /** An estimate: only the peers in the snapshots count. */
    place: finish && all.length ? { n: ahead.length + 1, of: all.length + 1 } : null,
    /** When the first racer and the one just before this torrent finished. */
    first: first?.finished ?? null,
    before: before?.finished ?? null,
    others: all.length,
    peak: moments.reduce((most, m) => Math.max(most, m.rate), 0),
    moments,
    /** Those just before it, then the ones that came closest. */
    drawn: [...ahead.slice(-DRAWN), ...behind].slice(0, DRAWN),
    first_peer: after("first_peer"),
    first_upload: after("first_upload"),
  };
}
export type Race = NonNullable<ReturnType<typeof raceOf>>;

/** At most `most` of them, evenly, with the last one. */
export function thin<T>(items: readonly T[], most: number): readonly T[] {
  const step = Math.ceil(items.length / most);
  return step <= 1 ? items : items.filter((_, i) => i % step === 0 || i === items.length - 1);
}

/** The moment closest to a time. */
export function momentAt(moments: readonly Moment[], at: number): Moment | undefined {
  let best = moments[0];
  for (const m of moments) if (best && Math.abs(m.at - at) < Math.abs(best.at - at)) best = m;
  return best;
}
