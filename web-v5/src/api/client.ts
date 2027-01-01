import { signal } from "@preact/signals";

/** The name v4 uses, so signing in to one interface opens the other. */
export const KEY = "hydra_api_key";

export type Access = "unknown" | "signed_out" | "signed_in";
export const access = signal<Access>("unknown");

export class ApiError extends Error {
  constructor(
    readonly status: number,
    /** The daemon's words, when it gave any. */
    readonly reason?: string,
    readonly retryAfter?: number,
    /** What the daemon said besides the message. */
    readonly body?: Record<string, unknown>,
  ) {
    super(reason ?? `HTTP ${status}`);
  }
}

export function heldKey(): string {
  return sessionStorage.getItem(KEY) ?? localStorage.getItem(KEY) ?? "";
}

/** `stay`: keep the key after the browser closes. */
export function keepKey(key: string, stay: boolean): void {
  forgetKey();
  (stay ? localStorage : sessionStorage).setItem(KEY, key);
}

function forgetKey(): void {
  sessionStorage.removeItem(KEY);
  localStorage.removeItem(KEY);
}

async function read<T>(res: Response): Promise<T> {
  return (await good(res)).json() as Promise<T>;
}

/** The answer, unless the daemon refused. */
async function good(res: Response): Promise<Response> {
  if (res.ok) return res;
  let reason: string | undefined;
  let retryAfter: number | undefined;
  let body: Record<string, unknown> | undefined;
  try {
    body = (await res.json()) as Record<string, unknown>;
    if (typeof body.error === "string") reason = body.error;
    if (typeof body.retry_after === "number") retryAfter = body.retry_after;
  } catch {
    // Not JSON, a proxy's error page for example: the status says enough.
  }
  throw new ApiError(res.status, reason, retryAfter, body);
}

/** A request that needs no key: setup, sign-in, startup. */
export async function open<T>(path: string, body?: unknown): Promise<T> {
  const init: RequestInit =
    body === undefined
      ? {}
      : {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(body),
        };
  return read<T>(await fetch(path, init));
}

export const api = async <T>(path: string, init?: RequestInit): Promise<T> => read<T>(await ask(path, init));

/** What is not JSON, to be read as a file. */
export const fileAt = async (path: string): Promise<Blob> => (await good(await ask(path))).blob();

async function ask(path: string, init: RequestInit = {}): Promise<Response> {
  const key = heldKey();
  const headers = new Headers(init.headers);
  headers.set("X-Api-Key", key);
  const res = await fetch(path, { ...init, headers });
  // Only if the key was not replaced meanwhile: a late answer to an old key
  // must not sign out the new one.
  if (res.status === 401 && key === heldKey() && !replacing) access.value = "signed_out";
  return res;
}

const PATIENCE_MS = 1000;
/** Whether the daemon takes this key. Asked again for a while when it does not answer. */
async function opens(key: string, tries = 5): Promise<boolean> {
  try {
    const { ok, status } = await fetch("/api/provenance", { credentials: "omit", headers: { "X-Api-Key": key } });
    if (status < 500) return ok;
  } catch {
    // Not reached.
  }
  if (tries <= 1) return false;
  await new Promise((then) => setTimeout(then, PATIENCE_MS));
  return opens(key, tries - 1);
}

/** The daemon refuses the old key a moment before this browser has the new one. */
let replacing = false;
/** Has the daemon take a new key of its own making, and keeps it where the old one was. */
export async function renewKey(): Promise<void> {
  replacing = true;
  try {
    const { pending_key } = await send<{ pending_key: string }>("POST", "/api/auth/api-key/rotate", {});
    try {
      // The new key itself says that it arrived.
      await read(await fetch("/api/auth/api-key/confirm", { method: "POST", headers: { "X-Api-Key": pending_key } }));
    } catch (e) {
      // The daemon can have taken it and its answer been lost: without the new key, nobody would get in.
      if (!(await opens(pending_key))) throw e;
    }
    keepKey(pending_key, localStorage.getItem(KEY) !== null);
  } finally {
    replacing = false;
  }
}

/** A request that changes something, or asks with more than an address can hold. */
export const send = <T = unknown>(method: string, path: string, body?: unknown) =>
  api<T>(path, {
    method,
    ...(body !== undefined && { headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) }),
  });

/**
 * A live session cookie, which the event stream needs: EventSource cannot send
 * a header, and a key in its address would end up in logs. Same steps as v4: a
 * login only when no session is live and the key is known to be good, since a
 * refused login counts against this address.
 */
export async function ensureSession(): Promise<void> {
  const live = await fetch("/api/provenance", { credentials: "same-origin" });
  if (live.ok) return;
  await api("/api/provenance");
  const key = heldKey();
  const res = await fetch("/api/v2/auth/login", {
    method: "POST",
    credentials: "same-origin",
    headers: { "Content-Type": "application/x-www-form-urlencoded", "X-Api-Key": key },
    body: new URLSearchParams({ username: "hydranos", password: key }),
  });
  if ((await res.text()).trim() !== "Ok.") throw new ApiError(res.status, "no session");
}

export async function signOut(): Promise<void> {
  try {
    await fetch("/api/v2/auth/logout", { method: "POST", credentials: "same-origin" });
  } catch {
    // Unreachable: forgetting the key is what signs this browser out.
  }
  forgetKey();
  access.value = "signed_out";
}
