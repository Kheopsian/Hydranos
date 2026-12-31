import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { waiting } from "../src/state/config";
import { canReserve, duplicates, readDuplicates, readReserving, reserving, setMethod } from "../src/state/duplicates";

let answers: Record<string, unknown>;
let sent: unknown[];
beforeEach(() => {
  sent = [];
  waiting.value = [];
  for (const store of ["localStorage", "sessionStorage"]) vi.stubGlobal(store, { getItem: () => null });
  vi.stubGlobal("fetch", async (url: string, init?: RequestInit) => {
    if (init?.method === "POST") sent.push(JSON.parse(init.body as string));
    return new Response(JSON.stringify(answers[url] ?? {}));
  });
});
afterEach(() => vi.unstubAllGlobals());

test("off keeps the method for later, and each choice waits for a restart", async () => {
  answers = { "/api/dedup/stats": { enabled: true, method: "reflink", pending: true, counting: true } };
  await readDuplicates();
  expect(duplicates.value).toEqual({ method: "reflink", found: null, counting: true });
  await setMethod("off");
  await setMethod("hardlink");
  expect(sent).toEqual([{ enabled: false }, { enabled: true, method: "hardlink" }]);
  expect([duplicates.value?.method, waiting.value]).toEqual(["hardlink", ["dedup"]]);
});

test("a count that failed is no count of zero", async () => {
  answers = { "/api/dedup/stats": { error: "database is locked" } };
  await expect(readDuplicates()).rejects.toThrow("database is locked");
});

test("space is reserved only when the file says so and the system can", async () => {
  answers = { "/api/settings": { daemon: {} }, "/api/network/mode": { preallocate_supported: false } };
  await readReserving();
  expect([reserving.value, canReserve.value]).toEqual([false, false]);
  answers = { "/api/settings": { daemon: { preallocate: true } }, "/api/network/mode": {} };
  await readReserving();
  expect([reserving.value, canReserve.value]).toEqual([true, true]);
});
