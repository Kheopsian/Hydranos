import { signal } from "@preact/signals";
import { api, send } from "../api/client";
import { restartFor } from "./config";

export const METHODS = ["hardlink", "reflink", "off"] as const;
export type Method = (typeof METHODS)[number];

/** Torrents with exactly the same content, by the hash of their pieces. */
export interface Duplicates {
  method: Method;
  /** Null while the first count runs. */
  found: { groups: number; torrents: number; sharing: number; apart: number; unmeasured: number } | null;
  /** Newer figures are on their way. */
  counting: boolean;
}
interface Stats {
  enabled: boolean;
  method: "hardlink" | "reflink";
  pending?: boolean;
  counting: boolean;
  groups: number;
  torrents: number;
  groups_shared_files: number;
  groups_distinct_files: number;
  groups_unmeasured: number;
}

/** Null until read. */
export const duplicates = signal<Duplicates | null>(null);
/** Whether the space of a download is reserved first. Null until read. */
export const reserving = signal<boolean | null>(null);
export const canReserve = signal(true);

export async function readDuplicates(): Promise<void> {
  const got = await api<Stats | { error: string }>("/api/dedup/stats");
  if ("error" in got) throw new Error(got.error);
  duplicates.value = {
    method: got.enabled ? got.method : "off",
    found: got.pending
      ? null
      : { groups: got.groups, torrents: got.torrents, sharing: got.groups_shared_files, apart: got.groups_distinct_files, unmeasured: got.groups_unmeasured },
    counting: got.counting,
  };
}

export async function readReserving(): Promise<void> {
  const [{ daemon }, mode] = await Promise.all([
    api<{ daemon?: { preallocate?: boolean } }>("/api/settings"),
    api<{ preallocate_supported?: boolean }>("/api/network/mode"),
  ]);
  canReserve.value = mode.preallocate_supported !== false;
  // A file that says nothing of it has it off.
  reserving.value = daemon?.preallocate === true;
}

export async function setMethod(method: Method): Promise<void> {
  // Off keeps the method for when it is turned on again.
  await send("POST", "/api/dedup/config", method === "off" ? { enabled: false } : { enabled: true, method });
  if (duplicates.value) duplicates.value = { ...duplicates.value, method };
  restartFor("dedup");
}

export async function setReserving(on: boolean): Promise<void> {
  await send("POST", "/api/settings", { changes: [{ section: "daemon", key: "preallocate", value: on }] });
  reserving.value = on;
  restartFor("daemon.preallocate");
}
