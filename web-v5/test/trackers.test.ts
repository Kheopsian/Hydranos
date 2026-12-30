import { expect, test, vi } from "vitest";

const asked = vi.hoisted(() => vi.fn());
vi.mock("../src/api/client", () => ({ api: asked }));
const { asText, asTiers, isAnnounce, passkeyOf, passkeysOf, saveTiers } = await import("../src/state/trackers");

test("the tiers survive the trip through the text", () => {
  const tiers = [["http://a/1", "http://b/2"], ["udp://c:1"]];
  expect(asText(tiers)).toBe("http://a/1\nhttp://b/2\n\nudp://c:1");
  expect(asTiers(asText(tiers))).toEqual(tiers);
  expect(asTiers("\n\n  http://a/1  \r\n\n \n\nudp://c:1\n")).toEqual([["http://a/1"], ["udp://c:1"]]);
  expect(asTiers(" \n")).toEqual([]);
});

test("an address is one the daemon takes", () => {
  for (const good of ["http://a", "https://a.b:2/x?y=z", "udp://a:80", "udp://a:80/announce", "udp://a:80?k=v"]) expect(isAnnounce(good)).toBe(true);
  for (const bad of ["", "a.b/announce", "ftp://a", "https:///x", "udp://a/announce", "http://a b", "udp://a:0", "udp://a:99999"]) expect(isAnnounce(bad)).toBe(false);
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

test("each passkey is there once, and no two look the same", () => {
  const [a, b] = ["a".repeat(16), "b".repeat(16)];
  const tiers = [[`https://t/${a}/announce`, `http://t:8080/${a}/announce`], [`https://t/${a}/announce`, `https://t/${b}/announce`]];
  expect(passkeysOf(tiers)).toEqual([
    { host: "t", key: a },
    { host: "t:8080", key: a },
    { host: "t (2)", key: b },
  ]);
});

test("a list that changed since it was read is not overwritten", async () => {
  const place = { hash: "h", agent: "local-hoard" };
  asked.mockResolvedValueOnce({ trackers: [["http://b"]] });
  await expect(saveTiers(place, [["http://a"]], [["http://c"]])).rejects.toThrow();
  expect(asked).toHaveBeenCalledOnce();
  asked.mockResolvedValueOnce({ trackers: [["http://a"]] }).mockResolvedValueOnce({});
  await saveTiers(place, [["http://a"]], []);
  expect(asked.mock.lastCall?.[1].body).toBe('{"op":"set","tiers":[]}');
});
