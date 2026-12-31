import { afterEach, beforeAll, expect, test, vi } from "vitest";
import i18next from "i18next";
import { status } from "../src/api/stream";
import type { Status } from "../src/api/types";
import en from "../src/locales/en.json";
import { enginesState } from "../src/shell/connection";
import { startEngines, startHeld } from "../src/state/startup";

beforeAll(() => i18next.init({ lng: "en", keySeparator: false, resources: { en: { translation: en } } }));
afterEach(() => vi.unstubAllGlobals());

const of = (...engines: { id: string; held?: boolean; listening?: boolean }[]) =>
  ({ uptime: 1, engines: engines.map(({ id, held, listening = true }) => ({ id, listening, stats: { held } })) }) as unknown as Status;

test("an engine that started paused is not said to be connected", () => {
  status.value = of({ id: "race" }, { id: "hoard", held: true });
  expect(startHeld.value).toEqual(["hoard"]);
  expect(enginesState()).toEqual({ ok: false, text: "1 engine waits for you to start it" });
  // One that does not listen is worse, and is said first.
  status.value = of({ id: "race", listening: false }, { id: "hoard", held: true });
  expect(enginesState()).toEqual({ ok: false, text: "1 engine not listening" });
  status.value = of({ id: "race" }, { id: "hoard", held: false });
  expect(enginesState()).toEqual({ ok: true, text: "All engines connected" });
});

test("starting them asks the daemon, and reads at once that they are let go", async () => {
  status.value = of({ id: "hoard", held: true });
  const asked: string[] = [];
  const none = { getItem: () => null };
  vi.stubGlobal("localStorage", none);
  vi.stubGlobal("sessionStorage", none);
  vi.stubGlobal("fetch", async (url: string, init?: RequestInit) => {
    asked.push(`${init?.method ?? "GET"} ${url}`);
    return new Response(JSON.stringify(url === "/api/status" ? of({ id: "hoard", held: false }) : { released: ["hoard"] }));
  });
  await startEngines();
  expect(asked).toEqual(["POST /api/startup-pause/release", "GET /api/status"]);
  expect(startHeld.value).toEqual([]);
});
