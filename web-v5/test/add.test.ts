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
      message: string,
    ) {
      super(message);
    }
  },
}));
const { ApiError } = await import("../src/api/client");
const { addAll, addFiles, adding, dropFile, freeAt, groupsOf, linksIn, placeOf, sourceOf } = await import("../src/state/add");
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
  });
  expect(metainfo(raw(TWO))).toMatchObject({ name: "n", size: 3, files: [{ path: "d/x" }, { path: "y" }] });
  for (const bad of ["", "hello", "d4:info", "i5e", "d4:infodee", "99:x", "l".repeat(5000), ONE.slice(0, -3)])
    expect(metainfo(raw(bad))).toBeNull();
});

test("a link is one the daemon can take", () => {
  expect(sourceOf("magnet:?xt=urn:btih:a")).toEqual({ magnet_uri: "magnet:?xt=urn:btih:a" });
  expect(sourceOf("https://a/b")).toEqual({ torrent_url: "https://a/b" });
  expect(sourceOf("/data/my file.torrent")).toEqual({ torrent_path: "/data/my file.torrent" });
  for (const bad of ["a.torrent", "/etc/passwd", "ftp://a", "magnet:"]) expect(sourceOf(bad)).toBeNull();
  expect(linksIn(" magnet:?xt=1magnet:?xt=2 ")).toEqual(["magnet:?xt=1", "magnet:?xt=2"]);
  expect(linksIn(" ")).toEqual([]);
});

const engine = (id: string, role: string, folder = "") => ({ id, role, default_save_path: folder }) as Engine;
const ENGINES = [engine("race", "race"), engine("hoard", "hoard", "/data/hoard"), engine("vpn2", "hoard")];
const category = (name: string, more: Partial<Category> = {}): Category => ({ name, save_path: `/c/${name}`, mode: "race", ...more });
const CATEGORIES = [
  category("films", { graduate_to: "old" }),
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
  expect(place({ category: "films" })).toEqual({ engines: ["race"], folder: "/c/films", then: "old" });
  expect(place({ category: "films", engine: "vpn2" })).toEqual({ engines: ["vpn2"], folder: "/c/films" });
  expect(place({ category: "bare" })).toBeNull();
  expect(place({ category: "wide" })).toMatchObject({ engines: ["hoard", "vpn2"], folder: "/c/wide" });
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
  expect(adding.value?.map((f) => f.meta?.name ?? f.meta)).toEqual(["a.iso", null]);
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
    .mockRejectedValueOnce(new TypeError("Failed to fetch"));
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
    errors: ["a.iso: disk full", "t.example.org: nope", "/x/y.torrent: Failed to fetch"],
  });
});
