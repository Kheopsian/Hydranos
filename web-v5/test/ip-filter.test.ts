import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { addList, dropList, type IpFilter, ipFilter, isSource, listsOf, shownSource } from "../src/state/ip-filter";

const filter = (sources: string[]): IpFilter => ({
  settings: { enabled: true, sources, refresh_hours: 12 },
  ranges: 0,
  sources: [{ source: "/a.p2p", ranges: 3, unreadable: 0, loaded_at: 1, error: "" }],
  bans: [],
  blocked_in: 0,
  blocked_out: 0,
  dropped: 0,
});
let held: IpFilter;
beforeEach(() => {
  for (const store of ["localStorage", "sessionStorage"]) vi.stubGlobal(store, { getItem: () => null });
  vi.stubGlobal("fetch", async (_: string, init?: RequestInit) => {
    if (init?.method === "PUT") held = { ...held, settings: JSON.parse(init.body as string) };
    return new Response(JSON.stringify(held));
  });
});
afterEach(() => vi.unstubAllGlobals());

test("a list is added to those the server has now, once", async () => {
  // Shown here from before another tab added one.
  ipFilter.value = filter([]);
  held = filter(["/a.p2p"]);
  await addList("https://example.org/b.gz");
  await addList("/a.p2p");
  expect(ipFilter.value?.settings).toEqual({ enabled: true, sources: ["/a.p2p", "https://example.org/b.gz"], refresh_hours: 12 });
  await dropList("/a.p2p");
  expect(ipFilter.value?.settings.sources).toEqual(["https://example.org/b.gz"]);
});

test("each list has its last reading, or none yet", () => {
  expect(listsOf(filter([" /a.p2p", "", "/b.p2p"])).map((l) => [l.source, l.read?.ranges])).toEqual([
    ["/a.p2p", 3],
    ["/b.p2p", undefined],
  ]);
});

test("what a list can be, and what is not shown of its address", () => {
  expect(["/lists/a.p2p", "C:\\lists\\a.dat", "\\\\nas\\lists\\a.dat", "https://example.org/a", "HTTP://example.org/a"].every(isSource)).toBe(true);
  expect(["", "lists/a.p2p", "ftp://example.org/a", "https://"].some(isSource)).toBe(false);
  expect(shownSource("https://me:secret@example.org:81/a.gz?pin=1")).toBe("https://example.org:81/a.gz?…");
  expect(shownSource("/lists/a.p2p?b")).toBe("/lists/a.p2p?b");
});
