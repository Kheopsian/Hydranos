import source from "../../typhon-engine/src/hydra/api.rs?raw";
import shipped from "../../configs/default.toml?raw";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import en from "../src/locales/en.json";
import { status } from "../src/api/stream";
import type { Status } from "../src/api/types";
import { cardsOf, change, changed, draftOf, drafts, file, restarting, saveFile, type Setting, valueOf, waiting } from "../src/state/config";

const FILE = {
  announce_tiers: "auto",
  daemon: { api_host: "0.0.0.0", api_port: 8199, api_key: "********", bind_interface: "wg0", allowed_hosts: ["a"], metrics_require_key: true },
  race: { listen_port: 1, max_connections: 4000, upload_rate_limit: 1_572_864, max_ratio: 1.5, custom_choking: { x: 1 }, file_pool_size: 3, new_thing: 7 },
  hoard: { max_connections: 12000 },
  announce_passkeys: { "tracker.example.org": "********" },
  bench: { days: 3 },
  mcp: { allow_destructive: false },
};
const all = (of: object = FILE) => cardsOf(of as never).flatMap((c) => c.settings);
const find = (id: string, of?: object): Setting => {
  const setting = all(of).find((s) => s.id === id);
  if (!setting) throw new Error(`no ${id}`);
  return setting;
};

let sent: { url: string; body: unknown }[];
let owed: string[];
beforeEach(() => {
  sent = [];
  owed = [];
  status.value = null;
  file.value = FILE;
  drafts.value = {};
  for (const store of ["localStorage", "sessionStorage"]) vi.stubGlobal(store, { getItem: () => null });
  vi.stubGlobal("fetch", async (url: string, init: RequestInit = {}) => {
    if (url === "/api/status") return new Response(JSON.stringify({ uptime: 800, restart_waiting: owed }));
    sent.push({ url, body: init.body && JSON.parse(String(init.body)) });
    return new Response(JSON.stringify({ status: "ok" }));
  });
});
afterEach(() => vi.unstubAllGlobals());

test("shows what can be set here, and what it does not know under its own name", () => {
  const ids = all().map((s) => s.id);
  for (const id of ["race.max_connections", "race.new_thing", "daemon.metrics_require_key", "mcp.allow_destructive"]) expect(ids).toContain(id);
  // Set elsewhere, or read by nothing.
  for (const id of ["daemon.api_key", "daemon.bind_interface", "race.listen_port", "race.file_pool_size", "race.custom_choking.x", "bench.days", "announce_passkeys.tracker.example.org"]) expect(ids).not.toContain(id);
  expect(new Set(ids).size).toBe(ids.length);
  expect(find("daemon.allowed_hosts").fixed).toBe('["a"]');
});

test("offers what the daemon adds to a file that lacks it, and nothing else", () => {
  expect(find("race.enable_lsd").value).toBe(true);
  expect(find("hoard.enable_lsd").value).toBe(false);
  expect(find("hoard.queueing").value).toBe(false);
  expect(find("daemon.read_cache_mb").value).toBe(256);
  // The daemon would refuse it.
  expect(all().some((s) => s.id === "hoard.enable_dht")).toBe(false);
});

test("a limit is typed in its unit, and none has no unit", () => {
  const limit = find("race.upload_rate_limit");
  expect(draftOf(limit)).toBe("1.5");
  expect(valueOf(limit, "2,5")).toEqual({ value: 2_621_440 });
  expect(valueOf(limit, "0")).toEqual({ value: 0 });
  expect(draftOf({ ...limit, value: 0 })).toBe("0");
});

test("says what is wrong with a number", () => {
  expect(valueOf(find("daemon.api_port"), "")).toEqual({ wrong: "number" });
  expect(valueOf(find("daemon.api_port"), "80.5")).toEqual({ wrong: "whole" });
  expect(valueOf(find("race.max_connections"), "5,000")).toEqual({ wrong: "whole" });
  expect(valueOf(find("daemon.api_port"), "0")).toEqual({ wrong: "low" });
  expect(valueOf(find("daemon.api_port"), "70000")).toEqual({ wrong: "high" });
  expect(valueOf(find("race.max_ratio"), "−1")).toEqual({ value: -1 });
  expect(valueOf(find("race.new_thing"), "-4.5")).toEqual({ value: -4.5 });
});

test("only what changed is sent, and what waits for a restart is known", async () => {
  change(find("race.max_connections"), "500");
  change(find("race.max_ratio"), "1.50");
  change(find("hoard.queueing"), true);
  expect(changed.value.map((c) => c.setting.id)).toEqual(["race.max_connections", "hoard.queueing"]);
  owed = ["race.max_connections"];
  await saveFile();
  expect(sent).toEqual([
    {
      url: "/api/settings",
      body: {
        changes: [
          { section: "race", key: "max_connections", value: 500 },
          { section: "hoard", key: "queueing", value: true },
        ],
      },
    },
  ]);
  expect(find("race.max_connections", file.value ?? {}).value).toBe(500);
  expect(changed.value).toEqual([]);
  expect(waiting.value).toEqual(["race.max_connections"]);

  restarting.value = true;
  status.value = { uptime: 900, restart_waiting: owed } as unknown as Status;
  expect(restarting.value).toBe(true);
  status.value = { uptime: 3 } as Status;
  expect([waiting.value, restarting.value]).toEqual([[], false]);
});

test("what is typed while it saves is kept", async () => {
  change(find("race.max_connections"), "500");
  const saving = saveFile();
  change(find("race.max_connections"), "5000");
  await saving;
  expect(changed.value).toMatchObject([{ value: 5000 }]);
});

test("what applies at once is what the daemon says", () => {
  const list = (name: string) => [...(new RegExp(`const ${name}: &\\[&str\\] = &\\[([^\\]]*)\\]`).exec(source)?.[1] ?? "").matchAll(/^\s*"(\w+)"/gm)].map((m) => m[1]);
  const live = [...list("LIVE_SESSION_KEYS").map((k) => `race.${k}`), ...list("LIVE_DAEMON_KEYS").map((k) => `daemon.${k}`)];
  expect(all().filter((s) => s.live && !/^(hoard|race_drain|vpn_speedtest)|create_torrent_folder$/.test(s.id)).map((s) => s.id).sort()).toEqual(live.sort());
});

test("every setting it knows has a name", () => {
  const texts: Record<string, string> = en;
  // Everything the shipped file sets.
  const names = [...shipped.matchAll(/^(\w+) = (\S+)/gm)].map((m) => m[1] ?? "");
  const whole = Object.fromEntries(["race", "hoard", "daemon", "race_drain", "vpn_speedtest", "auth"].map((s) => [s, Object.fromEntries(names.map((n) => [n, 1]))]));
  const known = cardsOf(whole).filter((c) => c.id);
  for (const card of known) {
    expect(texts).toHaveProperty([`set.card_${card.id}`]);
    for (const { name, about } of card.settings) {
      expect(texts).toHaveProperty([`set.${about.text ?? name}`]);
      for (const c of about.choices ?? []) expect(texts).toHaveProperty([`set.${name}_${c}`]);
    }
  }
});

test("a drain has to stop lower than it starts, and is changed at once", () => {
  const of = { race_drain: { enabled: true, high_watermark_pct: 95, low_watermark_pct: 85 }, race: { inactivity_timeout: 20 } };
  file.value = of;
  expect(all(of).map((s) => [s.name, s.live])).toEqual(expect.arrayContaining([["enabled", true], ["high_watermark_pct", true], ["low_watermark_pct", true]]));
  expect(all(of).some((s) => s.name === "inactivity_timeout")).toBe(false);
  change(find("race_drain.high_watermark_pct", of), "80");
  expect(changed.value).toMatchObject([{ wrong: "order" }]);
  change(find("race_drain.low_watermark_pct", of), "70");
  expect(changed.value).toMatchObject([{ value: 80 }, { value: 70 }]);
});
