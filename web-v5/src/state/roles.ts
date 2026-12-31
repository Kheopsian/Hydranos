import type { Engine, EngineSamples, Role, Sample } from "../api/types";

export const ROLES: readonly Role[] = ["race", "hoard"];

export interface RoleFigures {
  engines: number;
  torrents: number;
  withPeers: number;
  uploading: number;
  upload: number;
  download: number;
  peers: number;
  /** Null until the daemon's first tracker pass. */
  seedSize: number | null;
  ratio: number | null;
}

export type ByRole = Record<Role, RoleFigures>;

/**
 * One instance can run several engines of a role, one per VPN for example. The
 * pages show the role, so its engines are added up.
 */
export function byRole(engines: readonly Engine[]): ByRole {
  const sum = (role: Role): RoleFigures => {
    const mine = engines.filter((e) => e.role === role);
    const add = (pick: (e: Engine) => number) => mine.reduce((n, e) => n + pick(e), 0);
    const known = (pick: (e: Engine) => number | null) => {
      const values = mine.map(pick).filter((v) => v !== null);
      return values.length ? values.reduce((a, b) => a + b, 0) : null;
    };
    const base = known((e) => e.figures.ratio_base);
    const uploaded = known((e) => e.figures.ratio_uploaded);
    return {
      engines: mine.length,
      torrents: add((e) => e.stats.torrents),
      withPeers: add((e) => e.stats.with_peers),
      uploading: add((e) => e.stats.uploading),
      upload: add((e) => e.stats.upload_rate),
      download: add((e) => e.stats.download_rate),
      peers: add((e) => e.stats.peers),
      seedSize: known((e) => e.stats.seed_size),
      // From the sums: an average of ratios would weigh a small engine like a
      // large one.
      ratio: base && uploaded !== null ? uploaded / base : null,
    };
  };
  return { race: sum("race"), hoard: sum("hoard") };
}

export interface Point {
  ts: number;
  race: number;
  hoard: number;
}

/** The history of both roles. The extra engines' rows use the same buckets. */
export function history(
  samples: readonly Sample[],
  extra: EngineSamples,
  engines: readonly Engine[],
  of: "upload_rate" | "peers" = "upload_rate",
): Point[] {
  const points = new Map<number, Point>();
  for (const s of samples) {
    points.set(s.ts, { ts: s.ts, race: s[`race_${of}`] ?? 0, hoard: s[`hoard_${of}`] ?? 0 });
  }
  for (const [id, rows] of Object.entries(extra)) {
    // An engine removed since then has no role any more; it counts as hoard.
    const role: Role = engines.find((e) => e.id === id)?.role === "race" ? "race" : "hoard";
    for (const row of rows) {
      const point = points.get(row.ts);
      if (point) point[role] += row[of] ?? 0;
    }
  }
  return [...points.values()].sort((a, b) => a.ts - b.ts);
}
