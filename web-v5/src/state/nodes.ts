import { signal } from "@preact/signals";
import { api, ApiError, ensureSession } from "../api/client";
import { status } from "../api/stream";
import type { Engine, Role } from "../api/types";
import { type Node, nodes, readNodes } from "./send";

const send = <T = unknown>(method: string, path: string, body?: unknown) =>
  api<T>(path, {
    method,
    ...(body !== undefined && { headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) }),
  });
/** What is read again after a change is from after it: a read that is under way may not be. */
async function changing<T>(change: Promise<T>): Promise<T> {
  try {
    return await change;
  } finally {
    await readNodes();
    void readNodes();
  }
}

// ---- Other nodes

const at = (name: string) => `/api/nodes/${encodeURIComponent(name)}`;
export interface NodeDraft {
  name: string;
  url: string;
  /** Never sent back by the daemon: empty keeps the one it has. */
  key: string;
  fingerprint: string;
}
export const nodeDraft = (node: Node | null): NodeDraft => ({ name: node?.name ?? "", url: node?.url ?? "", key: "", fingerprint: node?.fingerprint ?? "" });

export type NodeWrong = "name" | "url" | "loopback" | "key" | "fingerprint";
const tidy = (url: string) => url.trim().replace(/\/+$/, "");
export const isSecure = (url: string) => /^https:/i.test(url.trim());
/** The first thing the daemon would refuse. */
export function wrongNode(draft: NodeDraft, was: Node | null): NodeWrong | null {
  const { name, key, fingerprint } = draft;
  if (!name.trim() || name.includes("/") || name.includes("..")) return "name";
  const url = URL.canParse(tidy(draft.url)) ? new URL(tidy(draft.url)) : null;
  if (!url || !/^https?:$/.test(url.protocol) || !url.hostname) return "url";
  if (tidy(draft.url) !== was?.url && /^(localhost|127\.|\[::1\]|0\.0\.0\.0)/i.test(url.hostname)) return "loopback";
  if (!was && !key.trim()) return "key";
  if (isSecure(draft.url) && fingerprint.trim() && !/^[\da-f]{64}$/i.test(fingerprint.replace(/[\s:]/g, ""))) return "fingerprint";
  return null;
}
/** Another node has this name: declaring one again puts it in its place. */
export class NodeTaken extends Error {}

const pinOf = (draft: NodeDraft) => (isSecure(draft.url) ? draft.fingerprint.replace(/[\s:]/g, "").toLowerCase() : "");
/** The daemon asks the node before it saves a new address or key. */
export async function saveNode(draft: NodeDraft, was: Node | null): Promise<string> {
  const [name, url, api_key, fingerprint] = [draft.name.trim(), tidy(draft.url), draft.key.trim(), pinOf(draft)];
  if (!was) {
    // Read again: it can have been declared elsewhere.
    if ((await api<Node[]>("/api/nodes")).some((n) => n.name === name)) throw new NodeTaken();
    await changing(send("POST", "/api/nodes", { name, url, api_key, ...(fingerprint && { fingerprint }) }));
    return name;
  }
  const body = {
    ...(name !== was.name && { name }),
    ...(url !== was.url && { url }),
    ...(api_key && { api_key }),
    ...(fingerprint && fingerprint !== was.fingerprint && { fingerprint }),
  };
  if (Object.keys(body).length) await changing(send("PATCH", at(was.name), body));
  return name;
}
export const testNode = (draft: NodeDraft) =>
  send<Node["health"]>("POST", "/api/nodes/test", { url: tidy(draft.url), api_key: draft.key.trim(), fingerprint: pinOf(draft) });
export const removeNode = (name: string) => changing(send("DELETE", at(name)));
/** The new key, told once. It is told too when this one could not store it: it must not be lost. */
export async function rotateKey(name: string): Promise<{ key: string; problem?: string }> {
  try {
    const { api_key } = await changing(send<{ api_key: string }>("POST", `${at(name)}/rotate-key`));
    return { key: api_key };
  } catch (e) {
    const key = e instanceof ApiError && e.body?.api_key;
    if (typeof key === "string") return { key, problem: (e as Error).message };
    throw e;
  }
}
/** One line to run on a new machine, good for one use. */
export const enrol = () => send<{ command: string; expires_at: number }>("POST", "/api/nodes/enrol");
/** Its own interface, signed in: the page that is asked for needs a session here. */
export async function openNode(name: string): Promise<void> {
  await ensureSession();
  window.open(`/node/${encodeURIComponent(name)}/open`, "_blank", "noopener");
}

/** What stands in the way, among what the daemon answers in fixed words. */
const PROBLEMS = {
  "cle API refusee": "key",
  timeout: "timeout",
  "connexion refusee": "connect",
  injoignable: "reach",
  "certificat different de celui epingle a l'enrolement": "certificate",
  "reponse trop grosse": "answer",
  "reponse non-Hydra": "answer",
} as const;
export type Problem = (typeof PROBLEMS)[keyof typeof PROBLEMS];
export const problemOf = (error: string): Problem | null => PROBLEMS[error as keyof typeof PROBLEMS] ?? null;

/** Whether a version is before another. What is no version is not. */
export function isOlder(version: string, than: string): boolean {
  const parts = (v: string) => /^v?(\d+)\.(\d+)\.(\d+)/.exec(v)?.slice(1).map(Number);
  const [a, b] = [parts(version), parts(than)];
  if (!a || !b) return false;
  const i = a.findIndex((n, k) => n !== b[k]);
  return i >= 0 && (a[i] as number) < (b[i] as number);
}
export { type Node, nodes, readNodes };

// ---- The engines of this one

/** Engines are made when the daemon starts: what was asked for since then. */
export const waiting = signal<{ added: readonly string[]; removed: readonly string[] }>({ added: [], removed: [] });
/** What is left to come with the next start. */
export function stillWaiting(engines: readonly Engine[]) {
  const has = (id: string) => engines.some((e) => e.id === id);
  const { added, removed } = waiting.value;
  return { added: added.filter((id) => !has(id)), removed: removed.filter(has) };
}

export interface EngineDraft {
  id: string;
  role: Role;
  port: string;
  interface: string;
  i2p: boolean;
  sam: string;
}
export type EngineWrong = "id" | "taken" | "port" | "port_taken" | "sam";
export function wrongEngine(draft: EngineDraft, engines: readonly Engine[]): EngineWrong | null {
  const { id, port, i2p, sam } = draft;
  if (!/^[a-z\d_-]+$/i.test(id.trim())) return "id";
  if (engines.some((e) => e.id === id.trim()) || waiting.value.added.includes(id.trim())) return "taken";
  if (!/^\d{1,5}$/.test(port.trim()) || Number(port) < 1 || Number(port) > 65535) return "port";
  if (engines.some((e) => e.listen_port === Number(port))) return "port_taken";
  return i2p && !/^(\d{1,3}(\.\d{1,3}){3}|\[[\da-f:]+\]):\d+$/i.test(sam.trim()) ? "sam" : null;
}
export async function addEngine(draft: EngineDraft): Promise<void> {
  const id = draft.id.trim();
  await send("POST", "/api/engines", {
    id,
    role: draft.role,
    listen_port: Number(draft.port),
    ...(draft.i2p ? { i2p_sam: draft.sam.trim() } : draft.interface && { bind_interface: draft.interface }),
  });
  const { added, removed } = waiting.value;
  waiting.value = { added: [...added, id], removed: removed.filter((x) => x !== id) };
}
export async function removeEngine(id: string): Promise<void> {
  await send("DELETE", `/api/engines/${encodeURIComponent(id)}`);
  const { added, removed } = waiting.value;
  waiting.value = { added: added.filter((x) => x !== id), removed: [...removed, id] };
}
/** The network interfaces that are up, and why an engine cannot be kept to one here. */
export async function readInterfaces(): Promise<{ names: string[]; refused: string }> {
  const [{ interfaces }, mode] = await Promise.all([
    api<{ interfaces: { name: string }[] }>("/api/network/interfaces"),
    api<{ bind_interface?: { supported: boolean; reason: string | null } }>("/api/network/mode"),
  ]);
  return { names: interfaces.map((i) => i.name), refused: mode.bind_interface?.supported === false ? (mode.bind_interface.reason ?? "") || "-" : "" };
}
export const restart = () => send("POST", "/api/restart");
/** An engine whose way out cannot be read in the file is kept off the network. */
export const NO_WAY_OUT = "unreadable/key";
export const enginesHere = () => status.value?.engines ?? [];
