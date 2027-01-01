import { expect, test } from "vitest";
import { type Disk, diskName, hoardDisks } from "../src/state/disks";

const disk = (path: string, free: number, roles: Disk["roles"] = ["hoard"], available = true): Disk => ({ paths: [`${path}/linux`, path], roles, available, free, used: 1, total: free + 1 });

test("those of race alone are left out, what is missing comes first, then the fullest", () => {
  const all = [disk("/a", 500), disk("/race", 1, ["race"]), disk("/both", 100, ["race", "hoard"]), disk("/new", 900, []), disk("/gone", 0, ["hoard"], false)];
  expect(hoardDisks(all).map(diskName)).toEqual(["/gone", "/both", "/a", "/new"]);
});

test("a disk that race shares is called by a folder of the hoard", () => {
  const shared = { paths: ["/data/r", "/data/hoard/films", "/data/hoard"], folders: { race: ["/data/r"], hoard: ["/data/hoard/films", "/data/hoard"] } };
  expect(diskName(shared)).toBe("/data/hoard");
  // No category yet, or a daemon that does not tell them apart.
  expect(diskName({ paths: ["/data/r"], folders: {} })).toBe("/data/r");
});
