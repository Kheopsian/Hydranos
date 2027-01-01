import { beforeEach, expect, test, vi } from "vitest";
import { api, open } from "../src/api/client";
import { acknowledge, readNotices, unseen } from "../src/state/notices";
import { receive } from "../src/state/settings";

vi.mock("../src/api/client", () => ({ api: vi.fn(async () => ({})), open: vi.fn() }));

const notice = (id: string) => ({ id, title: id, body: "" });
const ids = () => unseen([notice("a"), notice("b")]).map((n) => n.id);

beforeEach(() => receive({}));

test("a notice that was read leaves, and the others stay", async () => {
  expect(ids()).toEqual(["a", "b"]);
  await acknowledge("a");
  expect(ids()).toEqual(["b"]);
  await acknowledge("b");
  expect(ids()).toEqual([]);
  expect(JSON.parse(String(vi.mocked(api).mock.lastCall?.[1]?.body))).toEqual({ notices_seen: ["a", "b"] });
});

test("one that could not be saved comes back", async () => {
  vi.mocked(api).mockRejectedValueOnce(new Error("no"));
  await expect(acknowledge("a")).rejects.toThrow("no");
  expect(ids()).toEqual(["a", "b"]);
});

test("a setting that is not a list hides nothing", () => {
  receive({ notices_seen: "a" });
  expect(ids()).toEqual(["a", "b"]);
});

test("a database on a share is a notice too, and comes first", async () => {
  vi.mocked(api).mockResolvedValue([notice("a")]);
  vi.mocked(open).mockResolvedValueOnce({ network_storage: "network share" }).mockResolvedValueOnce({ network_storage: "" });
  expect((await readNotices()).map((n) => n.id)).toEqual(["network-storage", "a"]);
  expect((await readNotices()).map((n) => n.id)).toEqual(["a"]);
});
