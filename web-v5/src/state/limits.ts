import { api } from "../api/client";
import type { Ticked } from "./labels";
import { engineOf, type Picked } from "./selection";

/** A limit as the user sets it. The daemon has numbers for the first three. */
export interface Limit {
  mode: "keep" | "engine" | "none" | "own";
  amount: string;
}
export type LimitKind = "limits" | "share_limits";
export type LimitKey =
  | "up_kib"
  | "down_kib"
  | "ratio_limit"
  | "seeding_time_limit"
  | "inactive_seeding_time_limit";

export const KEEP: Limit = { mode: "keep", amount: "" };
export const KEYS: Record<LimitKind, readonly LimitKey[]> = {
  limits: ["up_kib", "down_kib"],
  share_limits: ["ratio_limit", "seeding_time_limit", "inactive_seeding_time_limit"],
};

export function limitOf(kind: LimitKind, value: number): Limit {
  if (kind === "limits" ? value <= 0 : value === -1) return { mode: "none", amount: "" };
  if (value < 0) return { mode: "engine", amount: "" };
  return { mode: "own", amount: String(Math.round(value * 100) / 100) };
}

/**
 * The number for the daemon, or null when it makes no sense. 0 is refused: it is
 * no limit at all for a speed, and one reached at once for the others. So is a
 * separator in a whole number: "1,440" is not 1.
 */
export function numberOf(key: LimitKey, { mode, amount }: Limit): number | null {
  if (mode === "engine") return -2;
  if (mode === "none") return key === "up_kib" || key === "down_kib" ? 0 : -1;
  const text = amount.trim().replace(",", key === "ratio_limit" ? "." : ",");
  const fits = key === "ratio_limit" ? /^\d+(\.\d+)?$/ : /^\d+$/;
  return mode === "own" && fits.test(text) && Number(text) > 0 ? Number(text) : null;
}

export type Limits = Partial<Record<LimitKey, Limit>>;

/** What to send: only what the user changed. Null when some of it makes no sense. */
export function changesOf(was: Limits, now: Limits): Partial<Record<LimitKey, number>> | null {
  const changes: Partial<Record<LimitKey, number>> = {};
  for (const [key, limit] of Object.entries(now) as [LimitKey, Limit][]) {
    const before = was[key] ?? KEEP;
    if (limit.mode === before.mode && (limit.mode !== "own" || limit.amount === before.amount)) continue;
    const n = numberOf(key, limit);
    if (n === null) return null;
    changes[key] = n;
  }
  return changes;
}

async function copyOf<T>(row: Picked, what: string): Promise<T | null> {
  const engine = engineOf(row);
  if (engine === null) return null;
  const { copies } = await api<{ copies: (T & { engine: string })[] }>(`/api/torrents/${row.hash}/${what}`);
  return copies.find((c) => c.engine === engine) ?? null;
}

/** The limits a torrent has now. Null when they cannot be read. */
export async function readLimits(kind: LimitKind, row: Picked): Promise<Limits | null> {
  try {
    if (kind === "limits") {
      // In bytes: its KiB are rounded down, and a small limit would read as none.
      const copy = await copyOf<{ upload_limit: number; download_limit: number }>(row, "limits");
      return (
        copy && {
          up_kib: limitOf(kind, copy.upload_limit / 1024),
          down_kib: limitOf(kind, copy.download_limit / 1024),
        }
      );
    }
    const copy = await copyOf<Record<LimitKey, number>>(row, "share-limits");
    return copy && Object.fromEntries(KEYS[kind].map((key) => [key, limitOf(kind, copy[key])]));
  } catch {
    return null;
  }
}

export type OrderKey = "sequential" | "first_last_piece" | "seed_only";
export const ORDER: readonly OrderKey[] = ["sequential", "first_last_piece", "seed_only"];
/** Read one by one: no more than these. */
export const ORDER_REACH = 50;

/** Which of these torrents have each setting. Null when it cannot be told. */
export async function readOrder(rows: readonly Picked[]): Promise<Record<OrderKey, Ticked> | null> {
  if (!rows.length || rows.length > ORDER_REACH) return null;
  try {
    const all = await Promise.all(
      rows.map(async (row) => {
        const [order, seed] = await Promise.all([
          copyOf<Record<OrderKey, boolean>>(row, "download-order"),
          copyOf<Record<OrderKey, boolean>>(row, "seed-only"),
        ]);
        return order && seed && { ...order, seed_only: seed.seed_only };
      }),
    );
    if (all.some((one) => !one)) return null;
    const having = (key: OrderKey): Ticked => {
      const n = all.filter((one) => one?.[key]).length;
      return n === 0 ? false : n === all.length || "mixed";
    };
    return {
      sequential: having("sequential"),
      first_last_piece: having("first_last_piece"),
      seed_only: having("seed_only"),
    };
  } catch {
    return null;
  }
}

/** Which of these torrents are forced to download. Null when it cannot be told. */
export async function readForced(rows: readonly Picked[]): Promise<Ticked | null> {
  const engines = [...new Set(rows.map(engineOf))];
  if (!engines.length || engines.includes(null)) return null;
  try {
    const lists = await Promise.all(
      engines.map(async (engine) => {
        const { pinned } = await api<{ pinned: string[] }>(`/api/engines/${encodeURIComponent(engine ?? "")}/pinned`);
        return pinned.map((hash) => `${engine} ${hash}`);
      }),
    );
    const forced = new Set(lists.flat());
    const n = rows.filter((r) => forced.has(`${engineOf(r)} ${r.hash}`)).length;
    return n === 0 ? false : n === rows.length || "mixed";
  } catch {
    return null;
  }
}
