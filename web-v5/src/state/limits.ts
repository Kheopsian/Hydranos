import { api } from "../api/client";
import type { Ticked } from "./labels";
import type { Picked } from "./selection";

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
  return { mode: "own", amount: String(value) };
}

/** The number for the daemon, nothing for one to keep, or null when it makes no sense. */
export function numberOf(key: LimitKey, { mode, amount }: Limit): number | undefined | null {
  const speed = key === "up_kib" || key === "down_kib";
  if (mode === "keep") return undefined;
  if (mode === "engine") return -2;
  if (mode === "none") return speed ? 0 : -1;
  const n = Number(amount);
  if (!amount.trim() || !Number.isFinite(n) || n < 0) return null;
  // Under 1 KiB/s would be sent as 0, which is no limit at all.
  if (speed && n < 1) return null;
  return key === "ratio_limit" ? n : Math.trunc(n);
}

/** Its engine here, or null when another node holds it. */
const engineOf = ({ agent }: Picked) => (agent.startsWith("local-") ? agent.slice(6) : null);

async function copyOf<T>(row: Picked, what: string): Promise<T | null> {
  const engine = engineOf(row);
  if (engine === null) return null;
  const { copies } = await api<{ copies: (T & { engine: string })[] }>(`/api/torrents/${row.hash}/${what}`);
  return copies.find((c) => c.engine === engine) ?? null;
}

/** The limits a torrent has now. Null when they cannot be read. */
export async function readLimits(kind: LimitKind, row: Picked): Promise<Partial<Record<LimitKey, Limit>> | null> {
  try {
    const copy = await copyOf<Record<LimitKey, number>>(row, kind === "limits" ? "limits" : "share-limits");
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
