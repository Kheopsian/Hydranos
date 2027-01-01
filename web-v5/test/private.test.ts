import { beforeEach, expect, test, vi } from "vitest";

const api = vi.hoisted(() => vi.fn());
const { signal } = await import("@preact/signals");
const access = signal("signed_in");
vi.mock("../src/api/client", () => ({ api, access }));
vi.stubGlobal("document", { documentElement: {} });
const { receive } = await import("../src/state/settings");
const { isPrivate, mask, meet, privateRefused, setPrivate } = await import("../src/state/private");
const { loadLanguage, t } = await import("../src/i18n");
await loadLanguage("en");

const HASH = "0123456789abcdef0123456789abcdef01234567";
beforeEach(() => {
  api.mockReset();
  receive({ private_mode: true });
});

test("off, everything is drawn as it is", () => {
  receive({ private_mode: false });
  for (const kind of ["name", "category", "tag", "folder", "tracker", "node", "address", "file", "title", "url", "text"] as const)
    expect(mask[kind]("https://real.example/abc")).toBe("https://real.example/abc");
  expect(mask.called("host", "Name")).toBe("Name");
});

test("a value keeps its stand-in, and two values never share one", () => {
  const names = Array.from({ length: 300 }, (_, i) => `Real ${i}`);
  for (const kind of ["name", "category", "tag", "folder", "tracker", "node", "file", "title"] as const) {
    const first = names.map(mask[kind]);
    expect(new Set(first).size, kind).toBe(300);
    expect(names.map(mask[kind])).toEqual(first);
    expect(first.join()).not.toContain("Real");
  }
  expect(mask.name("")).toBe("");
});

test("an address keeps its family, and a file its kind", () => {
  expect(mask.address("198.51.100.4")).toMatch(/^203\.0\.113\.\d+$/);
  expect(mask.address("2a01:e0a::12")).toMatch(/^2001:db8::/);
  expect(mask.file("Season 1/Secret.S01E01.mkv")).toMatch(/^file-\d+\.mkv$/);
});

test("300 addresses are 300 stand-ins", () => {
  expect(new Set(Array.from({ length: 300 }, (_, i) => mask.address(`10.0.${i >> 8}.${i & 255}`))).size).toBe(300);
});

test("the address of a tracker loses its passkey and what names it", () => {
  const is = mask.url("https://user:pw@secret-tracker.org:2710/PASSKEY/announce?uid=9");
  expect(is).toBe(`https://${mask.tracker("secret-tracker.org")}/…`);
  expect(mask.url("no address")).toBe("…");
  expect(mask.called("secret-tracker.org", "The Secret One")).toBe(mask.tracker("secret-tracker.org"));
});

test("what the daemon wrote names nothing real", () => {
  mask.name("Some.Film.2024");
  mask.category("Family videos");
  const wrote = [
    "error sending request for url (https://secret-tracker.org/PASSKEY/announce)",
    "dns error: secret-tracker.org not found, via 10.9.8.7:51413 or [2a01:e0a::12]:80",
    "cannot open /mnt/secret/film.mkv: denied",
    "cannot open C:\\Users\\secret\\film.mkv",
    'folder "my secret folder" is gone',
    `torrent ${HASH} is not here`,
    "Some.Film.2024 is already in Family videos",
    "01234567: disk full",
    "magnet:?xt=urn:btih:abc&dn=secret",
  ].map(mask.text);
  wrote.push(
    ...[
      "cannot move to /mnt/My Films/secret Show 2024/ep 1.mkv: denied",
      "cannot read \\\\secret\\films\\x y",
      "no route to secret:9090",
      "peer ::ffff:10.9.8.7 and [::ffff:10.9.8.7]:80",
    ].map(mask.text),
  );
  expect(wrote.join()).not.toMatch(/Films|Show|ep 1|x y/);
  for (const text of wrote) expect(text).not.toMatch(/secret|PASSKEY|10\.9|9\.8|2a01|Some\.Film|Family|01234567/);
  expect(wrote[2]).toContain("cannot open /data/folder-");
});

test("figures, versions and times stay, and a stand-in is not masked again", () => {
  for (const said of ["timed out after 1.5s", "needs 4.14.0", "at 12:30:05", "HTTP 503", "3/4 done"]) expect(mask.text(said)).toBe(said);
  for (const is of [mask.name("A film"), mask.tracker("a.host.org"), mask.folder("/a/b"), mask.address("198.51.100.9"), mask.url("udp://a.host.org:80/x")])
    expect(mask.text(is)).toBe(is);
});

test("a short name is found in a text, and not inside a word", () => {
  mask.node("nas");
  expect(mask.text("nas: hoard")).toBe(`${mask.node("nas")}: hoard`);
  expect(mask.text("a nasty error")).toBe("a nasty error");
});

test("a real value that reads as a stand-in shares it with nobody", () => {
  mask.category("Holidays");
  const like = mask.category("Holidays");
  expect(mask.category(like)).not.toBe(like);
});

test("words are left whole, and so are the figures", () => {
  for (const known of ["rent", "port", "0", "1"]) mask.tag(known);
  expect(mask.text("this torrent is not supported, 1 of 10")).toBe("this torrent is not supported, 1 of 10");
  const two = mask.text("https://a.secret.org/x and https://b.secret.org/y");
  expect(two).toBe(`https://${mask.tracker("a.secret.org")}/… and https://${mask.tracker("b.secret.org")}/…`);
});

test("a text masked before stays as it is", () => {
  mask.category("debian");
  const once = mask.text(`${mask.name("Some film")} went from ${mask.tracker("a.secret.org")} to ${mask.folder("/mnt/z")}`);
  expect(mask.text(once)).toBe(once);
});

test("a text of any length is masked at once", () => {
  const start = performance.now();
  expect(mask.text("a".repeat(200_000)).length).toBeLessThan(2100);
  expect(performance.now() - start).toBeLessThan(200);
});

test("a condition is masked by its field", () => {
  expect(mask.value("category", "TV")).toBe(mask.category("TV"));
  // The names of rules::FIELDS, in the daemon.
  expect(mask.value("tracker_host", "a.host.org")).toBe(mask.tracker("a.host.org"));
  expect(mask.value("save_path", "/mnt/x")).toBe(mask.folder("/mnt/x"));
  expect(mask.value("tags", "x, y")).toBe(`${mask.tag("x")}, ${mask.tag("y")}`);
});

test("the reason in a text is masked wherever it is told", () => {
  const said = t("cat.not_saved", { reason: "no such folder: /mnt/secret" });
  expect(said).not.toContain("secret");
  receive({ private_mode: false });
  expect(t("cat.not_saved", { reason: "no such folder: /mnt/secret" })).toContain("/mnt/secret");
});

test("a choice the server refuses is taken back, and told", async () => {
  receive({ private_mode: false });
  api.mockRejectedValueOnce(new Error("no"));
  const going = setPrivate(true);
  expect(isPrivate.value).toBe(true);
  await going;
  expect([isPrivate.value, privateRefused.value]).toEqual([false, true]);
  api.mockResolvedValue({});
  await setPrivate(true);
  expect([isPrivate.value, privateRefused.value]).toEqual([true, false]);
});

test("the end of a tracker move names neither host", async () => {
  const { ended } = await import("../src/pages/trackers/move");
  const move = { state: "done", from: "old.secret.org", to: "new.secret.org", total: 2, done: 2, changed: 2, skipped: 0, failed: 0, settings_kept: true };
  expect(ended(move as Parameters<typeof ended>[0])).not.toContain("secret");
});

test("what a workflow does names no folder as a category", async () => {
  const { does } = await import("../src/ui/workflow-words");
  expect(does([{ type: "set_location", to: "/mnt/secret" }] as Parameters<typeof does>[0])).toContain(mask.folder("/mnt/secret"));
  expect(does([{ type: "set_category", to: "Series" }] as Parameters<typeof does>[0])).toContain(mask.category("Series"));
});

test("a part of a text in a condition is masked too", async () => {
  const { condition } = await import("../src/ui/workflow-words");
  for (const field of ["name", "info_hash", "category", "tags", "save_path", "tracker_host", "tracker_error_msg"])
    for (const part of ["mysecret", ".mysecret.org"]) {
      const said = condition({ field, op: "contains", value: part, kind: field === "tags" ? "tags" : "text" } as Parameters<typeof condition>[0]);
      expect(said, field).not.toContain("mysecret");
    }
  mask.category("hoard");
  expect(mask.value("engine", "hoard")).toBe("hoard");
});

test("a name told while the mode is off is masked once it is on", () => {
  receive({ private_mode: false });
  meet("Home video");
  expect(mask.text("Home video: refused")).toBe("Home video: refused");
  receive({ private_mode: true });
  expect(mask.text("Home video: refused")).toBe(`${mask.name("Home video")}: refused`);
});

// Last: it loads the modules anew.
test("hidden until the server says what it holds, then as this browser last saw it", async () => {
  const attributes: boolean[] = [];
  const held = new Map<string, string>();
  vi.stubGlobal("localStorage", { getItem: (k: string) => held.get(k) ?? null, setItem: (k: string, v: string) => held.set(k, v) });
  vi.stubGlobal("document", { documentElement: { toggleAttribute: (_: string, on: boolean) => attributes.push(on) } });
  vi.resetModules();
  const fresh = await import("../src/state/private");
  const server = await import("../src/state/settings");
  fresh.followPrivate();
  expect(fresh.isPrivate.value).toBe(true);
  server.receive({});
  expect([fresh.isPrivate.value, held.get("hydranos_private")]).toEqual([false, "0"]);
  server.receive({ private_mode: true });
  expect([fresh.isPrivate.value, held.get("hydranos_private")]).toEqual([true, "1"]);
  expect(attributes).toEqual([true, false, true]);
  // The sign-in page has fields one has to see.
  access.value = "signed_out";
  expect(attributes.at(-1)).toBe(false);
  access.value = "signed_in";
  expect(attributes.at(-1)).toBe(true);
});

test("why an engine has no port names no gateway and no server", () => {
  for (const [reason, real] of [
    ["no answer from 10.2.0.1:5351 in 5s", "10.2.0.1"],
    ["http://gluetun.lan:8000/v1/portforward: http 401", "gluetun"],
    ["http://gluetun:8000/v1/portforward: no port forwarded yet", "gluetun"],
  ] as const)
    expect(t("reach.not_opened", { reason })).not.toContain(real);
});
