import { expect, test } from "vitest";
import type { Picked, Selection } from "../src/state/selection";
import { trackersOf } from "../src/state/selection";
import { asText, asTiers, isAnnounce, passkeyOf } from "../src/state/trackers";

test("the tiers survive the trip through the text", () => {
  const tiers = [["http://a/1", "http://b/2"], ["udp://c:1"]];
  expect(asText(tiers)).toBe("http://a/1\nhttp://b/2\n\nudp://c:1");
  expect(asTiers(asText(tiers))).toEqual(tiers);
  expect(asTiers("\n\n  http://a/1  \r\n\n \n\nudp://c:1\n")).toEqual([["http://a/1"], ["udp://c:1"]]);
  expect(asTiers(" \n")).toEqual([]);
});

test("an address is one the daemon takes", () => {
  for (const good of ["http://a", "https://a.b:2/x?y=z", "udp://a:80", "udp://a:80/announce"]) expect(isAnnounce(good)).toBe(true);
  for (const bad of ["", "a.b/announce", "ftp://a", "https:///x", "udp://a/announce", "http://a b"]) expect(isAnnounce(bad)).toBe(false);
});

test("a passkey is only what is known to be one", () => {
  const key = "0123456789abcdef";
  expect(passkeyOf(`https://a/announce?passkey=${key}`)).toBe(key);
  expect(passkeyOf(`https://a/${key}/announce`)).toBe(key);
  expect(passkeyOf(`https://a/announce.php/${key}`)).toBe(key);
  expect(passkeyOf(`https://a/${key}/scrape`)).toBeNull();
  expect(passkeyOf("https://a/tracker/announce")).toBeNull();
  expect(passkeyOf("no address")).toBeNull();
});

test("trackers are changed here only", () => {
  const rows = (...agents: string[]): Selection => ({
    by: "rows",
    rows: new Map(agents.map((agent, i) => [String(i), { agent } as Picked])),
  });
  expect(trackersOf(rows("local-hoard"))).toBe("one");
  expect(trackersOf(rows("nas-hoard"))).toBeNull();
  expect(trackersOf(rows("nas-hoard", "nas-race"))).toBeNull();
  expect(trackersOf(rows("nas-hoard", "local-hoard"))).toBe("several");
});
