import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { ApiError } from "../src/api/client";
import { repair, restarted } from "../src/state/repair";

let asked: string[] = [];
const answers = (next: (call: string) => Response) =>
  vi.stubGlobal("fetch", async (url: string, init?: RequestInit) => {
    const call = `${init?.method ?? "GET"} ${url}`;
    asked.push(call);
    return next(call);
  });
const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status });

beforeEach(() => {
  asked = [];
  const held = { getItem: () => "key" };
  vi.stubGlobal("sessionStorage", held);
  vi.stubGlobal("localStorage", held);
});
afterEach(() => vi.unstubAllGlobals());

test("a converted database gives where its copy is", async () => {
  answers(() => json({ ran: true, repaired: true, results: [{ name: "store", backup: "/data/hydra.db.bak" }] }));
  expect(await repair()).toBe("/data/hydra.db.bak");
});

test("a conversion that fails says why", async () => {
  answers(() => json({ ran: true, repaired: false, results: [{ name: "store", error: "the log still holds data" }] }, 409));
  await expect(repair()).rejects.toThrow("the log still holds data");
  // No copy could be made: nothing was tried.
  answers(() => json({ error: "could not back the database up" }, 500));
  await expect(repair()).rejects.toThrow("could not back the database up");
  answers(() => json({ error: "unauthorized" }, 401));
  await expect(repair()).rejects.toBeInstanceOf(ApiError);
});

test("a restart is over when a new daemon answers, not the old one", async () => {
  // Before, the old one again, gone, the new one.
  const startups = [() => json({ uptime: 90 }), () => json({ uptime: 91 }), () => Promise.reject(new TypeError()) as never, () => json({ uptime: 1 })];
  answers((call) => (call === "GET /api/startup" ? startups.shift()!() : json({ status: "restarting" })));
  await restarted(1);
  expect(startups).toEqual([]);
  expect(asked[1]).toBe("POST /api/settings/restart");
});
