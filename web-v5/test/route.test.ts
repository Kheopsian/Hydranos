import { beforeEach, expect, test, vi } from "vitest";

/** As much of a browser's history as the addresses need. */
const entries: { url: string; state: unknown }[] = [];
let at = 0;
let changed = () => {};
const now = () => entries[at] ?? { url: "", state: null };
vi.stubGlobal("location", {
  get hash() {
    return now().url;
  },
});
vi.stubGlobal("addEventListener", (event: string, then: () => void) => {
  if (event === "hashchange") changed = then;
});
const back = vi.fn(() => {
  at--;
});
vi.stubGlobal("history", {
  get state() {
    return now().state;
  },
  pushState: (state: unknown, _: string, url: string) => (at = entries.push({ url, state }) - 1),
  replaceState: (state: unknown, _: string, url: string) => (entries[at] = { url, state }),
  back,
});
const { closeTorrent, holdPage, linkIn, opened, openTorrent, page, part } = await import("../src/state/route");

const a = { hash: "a".repeat(40), agent: "local-hoard" };
const b = { hash: "b".repeat(40), agent: "local-hoard" };
const visit = (url: string) => {
  entries.splice(0, entries.length, { url: "#/overview", state: null }, { url, state: null });
  at = 1;
  changed();
};
beforeEach(() => {
  back.mockClear();
  visit("#/hoard");
});

test("back closes the panel, however many torrents it showed", () => {
  openTorrent(a);
  openTorrent(b);
  expect(opened.value).toEqual(b);
  expect(entries).toHaveLength(3);
  closeTorrent();
  // Before the browser is done going back.
  closeTorrent();
  expect(back).toHaveBeenCalledOnce();
  expect(now().url).toBe("#/hoard");
  expect(opened.value).toBeNull();
});

test("a torrent opened from a link closes without leaving the list", () => {
  visit(`#/hoard/${a.hash}/${a.agent}`);
  expect(opened.value).toEqual(a);
  closeTorrent();
  expect(back).not.toHaveBeenCalled();
  expect(now().url).toBe("#/hoard");
});

test("only a page that has a panel opens one", () => {
  visit(`#/trackers/${a.hash}/${a.agent}`);
  expect(opened.value).toBeNull();
  visit(`#/race/${a.hash}/${a.agent}`);
  expect(opened.value).toEqual(a);
});

test("a page that holds something unsaved is only left once that is settled", () => {
  const ask = vi.fn();
  holdPage(ask);
  visit("#/rss");
  expect(page.value).toBe("hoard");
  expect(location.hash).toBe("#/hoard");
  expect(ask).toHaveBeenCalledOnce();
  holdPage(null);
  visit("#/rss");
  expect(page.value).toBe("rss");
});

test("a section of a page has its own address", () => {
  visit(linkIn("config", "account"));
  expect([page.value, part.value]).toEqual(["config", "account"]);
  visit(linkIn("config"));
  expect([page.value, part.value]).toEqual(["config", ""]);
});
