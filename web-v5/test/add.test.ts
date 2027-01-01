import { beforeEach, expect, test, vi } from "vitest";
import type { Engine } from "../src/api/types";
import type { Category } from "../src/state/labels";

const asked = vi.hoisted(() => vi.fn());
vi.mock("../src/api/client", () => ({
  api: asked,
  ensureSession: vi.fn(),
  ApiError: class extends Error {
    constructor(
      readonly status: number,
      readonly reason?: string,
    ) {
      super(reason);
    }
  },
}));
const { ApiError } = await import("../src/api/client");
const { addAll, addFiles, adding, canChoose, dropFile, freeAt, groupsOf, leaveOut, linksIn, outOf, placeOf, sourceOf } = await import("../src/state/add");
const { metainfo } = await import("../src/state/metainfo");
const { tasks } = await import("../src/state/tasks");

const raw = (text: string) => new TextEncoder().encode(text);
const ONE = "d8:announce31:https://u:p@t.example.org/K/ann4:infod6:lengthi7e4:name5:a.isoee";
const TWO = "d4:infod5:filesld6:lengthi1e4:pathl1:d1:xeed6:lengthi2e4:pathl1:yeee4:name1:nee";

beforeEach(() => {
  asked.mockReset();
  tasks.value = [];
  adding.value = null;
});

test("a .torrent file is read, and anything else is not", () => {
  expect(metainfo(raw(ONE))).toEqual({
    name: "a.iso",
    size: 7,
    files: [{ path: "a.iso", size: 7 }],
    trackers: ["t.example.org"],
    private: false,
  });
  const v2 = "d4:infod9:file treed1:dd1:xd0:d6:lengthi4eeee1:yd0:d6:lengthi5eeee4:name1:n7:privatei1eee";
  expect(metainfo(raw(v2))).toEqual({
    name: "n",
    size: 9,
    files: [{ path: "d/x", size: 4 }, { path: "y", size: 5 }],
    trackers: [],
    private: true,
  });
  const padded = "d4:infod5:filesld4:attr1:p6:lengthi9e4:pathl1:peed6:lengthi2e4:pathl1:yeee4:name1:nee";
  expect(metainfo(raw(padded))?.files).toEqual([{ path: "y", size: 2 }]);
  expect(metainfo(raw(TWO))).toMatchObject({ name: "n", size: 3, files: [{ path: "d/x" }, { path: "y" }] });
  for (const bad of ["", "hello", "d4:info", "i5e", "d4:infodee", "99:x", "l".repeat(5000), ONE.slice(0, -3)])
    expect(metainfo(raw(bad))).toBeNull();
});

test("a link is one the daemon can take", () => {
  expect(sourceOf("magnet:?xt=urn:btih:a")).toEqual({ magnet_uri: "magnet:?xt=urn:btih:a" });
  expect(sourceOf("https://a/b")).toEqual({ torrent_url: "https://a/b" });
  expect(sourceOf("/data/my file.torrent")).toEqual({ torrent_path: "/data/my file.torrent" });
  for (const bad of ["a.torrent", "etc/passwd", "ftp://a", "magnet:"]) expect(sourceOf(bad)).toBeNull();
  expect(linksIn(" magnet:?xt=1magnet:?xt=2 ")).toEqual(["magnet:?xt=1", "magnet:?xt=2"]);
  expect(linksIn(" ")).toEqual([]);
  expect(linksIn("https://a/1 https://b/2?u=http://c")).toEqual(["https://a/1", "https://b/2?u=http://c"]);
  expect(sourceOf("https://b/2?u=http://c")).not.toBeNull();
  expect(sourceOf("https://a/1https://b/2")).toBeNull();
});

const engine = (id: string, role: string, folder = "") => ({ id, role, default_save_path: folder }) as Engine;
const ENGINES = [
  engine("race", "race"),
  { ...engine("i2p", "hoard"), network: "i2p" } as Engine,
  engine("hoard", "hoard", "/data/hoard"), engine("vpn2", "hoard")];
const category = (name: string, more: Partial<Category> = {}): Category => ({ name, save_path: `/c/${name}`, mode: "race", ...more });
const CATEGORIES = [
  category("films", { graduate_to: "wide" }),
  category("loop", { graduate_to: "films" }),
  category("nowhere", { save_path: "", spread: "bytes" }),
  category("bare", { save_path: "" }),
  category("wide", { mode: "hoard", spread: "bytes" }),
  category("far", { mode: "hoard", targets: ["hoard", "nas:hoard"] }),
];
const place = (more: object) =>
  placeOf({ category: "", engine: "", folder: "", subfolder: null, skip: false, stopped: false, ...more }, CATEGORIES, ENGINES);

test("where it goes is said as the daemon decides it", () => {
  expect(place({})).toBeNull();
  expect(place({ folder: "/x" })).toEqual({ engines: ["race"], folder: "/x" });
  expect(place({ engine: "hoard" })).toEqual({ engines: ["hoard"], folder: "/data/hoard" });
  expect(place({ engine: "vpn2" })).toBeNull();
  expect(place({ category: "films" })).toEqual({ engines: ["race"], folder: "/c/films", then: "wide" });
  expect(place({ category: "films", engine: "race" })?.then).toBe("wide");
  expect(place({ category: "loop" })?.then).toBeUndefined();
  expect(place({ category: "nowhere" })).toBeNull();
  expect(place({ category: "films", engine: "vpn2" })).toEqual({ engines: ["vpn2"], folder: "/c/films" });
  expect(place({ category: "bare" })).toBeNull();
  expect(place({ category: "wide" })).toMatchObject({ engines: ["hoard", "vpn2"], folder: "/c/wide" });
  expect(place({ category: "far", folder: "/x" })).toMatchObject({ folder: "/x" });
  expect(place({ category: "far" })).toMatchObject({ engines: ["hoard", "nas:hoard"], folder: null });
});

test("the space left is that of the closest volume", () => {
  const volumes = [
    { paths: ["/"], available: true, free: 1 },
    { paths: ["/data", "/other/"], available: true, free: 2 },
    { paths: ["/data/gone"], available: false },
  ];
  expect(freeAt("/data/films", volumes)).toBe(2);
  expect(freeAt("/database", volumes)).toBe(1);
  expect(freeAt("/other", volumes)).toBe(2);
  expect(freeAt("/data/gone/x", volumes)).toBeNull();
  expect(freeAt("/x", [])).toBeNull();
});

test("requests stay under what the daemon takes, and a large file goes alone", () => {
  const files = [10_000, 10_000, 90_000, 10_000].map((size, id) => ({ id, file: { size } }));
  expect(groupsOf(files, 40_000).map((g) => g.map((f) => f.id))).toEqual([[0, 1], [2], [3]]);
  expect(groupsOf(Array.from({ length: 120 }, () => ({ file: { size: 1 } })), 1e9).map((g) => g.length)).toEqual([50, 50, 20]);
});

const file = (name: string, text: string) => new File([text], name, { lastModified: 1 });

test("files are read when they come, once each", async () => {
  await addFiles([file("a.torrent", ONE), file("b.torrent", "no")]);
  await addFiles([file("a.torrent", ONE)]);
  expect(adding.value?.map((f) => f.meta?.name ?? f.wrong)).toEqual(["a.iso", "unreadable"]);
  dropFile(adding.value?.[1]?.id ?? 0);
  expect(adding.value).toHaveLength(1);
});

test("what became of each torrent is told, without the addresses", async () => {
  await addFiles([file("a.torrent", ONE), file("b.torrent", TWO), file("c.torrent", `${ONE} `)]);
  const files = adding.value ?? [];
  asked
    .mockResolvedValueOnce({
      results: [{ status: "added" }, { status: "present", error: "x" }, { status: "refused", error: "disk full" }],
    })
    .mockResolvedValueOnce({ status: "resolving" })
    .mockRejectedValueOnce(new ApiError(409, "torrent already added"))
    .mockRejectedValueOnce(new ApiError(400, "nope"))
    .mockRejectedValueOnce(new ApiError(502, "node nas: the node did not answer"));
  const links = ["magnet:?xt=1", "magnet:?xt=2", "https://t.example.org/get?passkey=SECRET", "/x/y.torrent"];
  await addAll(files, links, { category: "films", engine: "", folder: "", subfolder: true, skip: false, stopped: true });
  const form = asked.mock.calls[0]?.[1].body as FormData;
  expect([...form.keys()]).toEqual(["category", "create_subfolder", "stopped", "batch", "torrents", "torrents", "torrents"]);
  expect(JSON.parse(asked.mock.calls[1]?.[1].body)).toEqual({
    category: "films",
    create_subfolder: true,
    stopped: true,
    magnet_uri: "magnet:?xt=1",
  });
  expect(tasks.value[0]).toMatchObject({
    action: "add",
    finished: true,
    total: 7,
    done: 7,
    tally: { ok: 1, present: 2, failed: 2, resolving: 1, unsure: 1 },
    errors: ["a.iso: disk full", "t.example.org: nope", "/x/y.torrent: node nas: the node did not answer"],
  });
});

const PLAIN = { category: "films", engine: "", folder: "", subfolder: null, skip: false, stopped: false };

test("a file gone from the disk does not stop the others", async () => {
  await addFiles([file("a.torrent", ONE), file("b.torrent", TWO)]);
  const files = adding.value ?? [];
  const gone = files[0]?.file;
  if (gone) gone.slice = () => ({ arrayBuffer: () => Promise.reject(new Error("gone")) }) as unknown as Blob;
  asked.mockResolvedValueOnce({ results: [{ status: "added" }] });
  await addAll(files, [], PLAIN);
  expect((asked.mock.calls[0]?.[1].body as FormData).getAll("torrents")).toHaveLength(1);
  expect(tasks.value[0]).toMatchObject({ finished: true, done: 2, tally: { ok: 1, failed: 1 } });
});

test("a magnet given to a node is not said to be listed here", async () => {
  asked.mockResolvedValue({ status: "resolving", node: "nas" });
  await addAll([], ["magnet:?xt=1"], PLAIN);
  expect(tasks.value[0]?.tally).toEqual({ resolving_node: 1 });
});

test("nothing more is sent once the session ended", async () => {
  asked.mockRejectedValue(new ApiError(401, "no key"));
  await addAll([], ["magnet:?xt=1", "magnet:?xt=2", "magnet:?xt=3"], PLAIN);
  expect(asked).toHaveBeenCalledTimes(1);
  expect(tasks.value[0]).toMatchObject({ finished: true, failed: 3 });
});

test("files can be left out in the hoard engines of this node only", () => {
  const able = (more: object) => canChoose(place(more), ENGINES);
  expect(able({ engine: "hoard" })).toBe(true);
  expect(able({ category: "wide" })).toBe(true);
  expect(able({ category: "films", engine: "vpn2" })).toBe(true);
  for (const more of [{}, { folder: "/x" }, { category: "films" }, { category: "far" }]) expect(able(more)).toBe(false);
});

test("a choice of files goes with its torrent alone, and only where it is followed", async () => {
  await addFiles([file("a.torrent", ONE), file("b.torrent", TWO), file("c.torrent", `${ONE} `)]);
  const two = adding.value?.[1];
  if (!two) throw new Error("not read");
  // The category's rules, until something is chosen by hand.
  expect([...outOf(two, ["y"])]).toEqual([1]);
  leaveOut(two.id, new Set([0]));
  const files = adding.value ?? [];
  expect([...outOf(files[1] ?? two, ["y"])]).toEqual([0]);
  const forms = () => asked.mock.calls.map(([, { body }]) => [(body as FormData).getAll("torrents").length, (body as FormData).get("file_priorities")]);
  asked.mockResolvedValue({ results: [{ status: "added" }] });
  await addAll(files, [], PLAIN, true);
  expect(forms()).toEqual([[2, null], [1, "0,1"]]);
  asked.mockClear();
  await addAll(files, [], PLAIN, false);
  expect(forms()).toEqual([[3, null]]);
});
