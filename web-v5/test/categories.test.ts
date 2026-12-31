import { expect, test } from "vitest";
import { bodyOf, changesOf, draftOf, reserveOf, spreadOf } from "../src/state/categories";
import { asRead, type Category } from "../src/state/labels";

const race: Category = { name: "isos", save_path: "/data/isos", mode: "race", graduate_to: "library", reserve_bytes: 5_000_000_000 };

test("a category left alone is saved as it was, to the byte", () => {
  expect(draftOf(race).reserve).toBe("4.66");
  expect(bodyOf(race, draftOf(race))).toMatchObject({ ...race, targets: [], spread: "", transit: false, seed_only: false });
  expect(bodyOf(race, { ...draftOf(race), reserve: "5" })?.reserve_bytes).toBe(5 * 2 ** 30);
});

test("what belongs to the other mode is not kept", () => {
  expect(bodyOf(race, { ...draftOf(race), mode: "hoard", transit: true })).toMatchObject({ graduate_to: "", transit: true });
  expect(bodyOf(race, { ...draftOf(race), transit: true })).toMatchObject({ graduate_to: "library", transit: false });
});

test("a name, a folder and a readable size are needed", () => {
  for (const wrong of [{ name: " " }, { folder: "" }, { reserve: "50 GiB" }])
    expect(bodyOf(null, { ...draftOf(race), ...wrong }), JSON.stringify(wrong)).toBeNull();
  expect([reserveOf("0,5"), reserveOf(""), reserveOf("-1")]).toEqual([2 ** 29, 0, null]);
});

test("a new one is for Hoard, and an adopted label starts from its torrents", () => {
  expect(draftOf(null).mode).toBe("hoard");
  const lost = { name: "old", torrents: 3, mode: "race" as const, save_path: "/data/old" };
  expect(draftOf(lost)).toMatchObject({ name: "old", mode: "race", folder: "/data/old" });
  expect(draftOf({ ...lost, mode: "" }).mode).toBe("hoard");
});

test("engines or a reserve spread by bytes when nothing is said", () => {
  const draft = draftOf(null);
  expect(spreadOf(draft)).toBe("");
  expect(spreadOf({ ...draft, targets: ["vpn1"] })).toBe("bytes");
  expect(spreadOf({ ...draft, reserve: "10" })).toBe("bytes");
  expect(spreadOf({ ...draft, reserve: "10", spread: "fill" })).toBe("fill");
});

test("only what was changed is sent, so a change made elsewhere stays", () => {
  const changes = (more: object) => changesOf(race, bodyOf(race, { ...draftOf(race), ...more }) ?? {});
  expect(changes({})).toEqual({});
  expect(changes({ folder: "/data/new" })).toEqual({ save_path: "/data/new" });
  expect(changes({ mode: "hoard" })).toEqual({ mode: "hoard", graduate_to: "" });
});

test("an old mode is read as the daemon does", () => {
  const read = (mode: string) => asRead({ ...race, mode: mode as "race" }).mode;
  expect(["Hoard", " hoard", "", "Race", "seed"].map(read)).toEqual(["hoard", "hoard", "race", "race", "race"]);
});
