import { beforeAll, describe, expect, it, test } from "vitest";
import { loadLanguage } from "../src/i18n";
import { about, amountOf, asksLinks, bodyOf, draftOf, type Field, type Group, lengthOf, type Node, type Rule, secondsOf, type Stand, type Workflow, wrongIn } from "../src/state/workflows";
import { nextTo, put } from "../src/state/tree";
import { condition, current, span } from "../src/ui/workflow-words";

const cond = (field: string, op: string, value: string, more = {}): Node => ({ kind: "cond", field, op, value, ...more });
const stored: Workflow = {
  id: "wf1",
  name: "Tag",
  enabled: true,
  position: 3,
  trigger: "schedule",
  interval_secs: 900,
  last_run: 5,
  cap: 500,
  when: { kind: "all", of: [cond("external_links", "eq", "0", { for: "7d" }), { kind: "any", of: [cond("category", "eq", "videos"), cond("tag_age", "gt", "36h", { tag: "old" })] }] },
  then: [{ type: "add_tags", tags: ["a", "b"] }],
};
const fields = [
  ["external_links", "number"],
  ["category", "text"],
  ["name", "text"],
  ["tag_age", "duration"],
  ["progress", "percent"],
  ["user_paused", "bool"],
].map(([name, kind]) => ({ name, kind, operators: ["eq", "ne"] }) as Field);
const wrong = (more: Partial<Workflow>) => [...wrongIn(draftOf({ ...stored, ...more }), fields).values()];

test("a workflow left alone is sent as it was", () => {
  const { last_run: _, ...rest } = stored;
  expect(bodyOf(draftOf(stored), stored)).toEqual(rest);
  for (const then of [
    [{ type: "delete", with_files: true }],
    [{ type: "delete", with_files: false }],
    [{ type: "graduate", to: "x", engine: "hoard2", allow_breaking_hardlinks: true }],
    [{ type: "graduate", to: "x", allow_breaking_hardlinks: false }],
    [{ type: "set_location", to: "/data/x", allow_breaking_hardlinks: true }, { type: "pause" }],
    [{ type: "add_trackers", urls: ["udp://a.example.org:1", "https://b.example.org/announce"], list_url: "" }],
    [{ type: "webhook", url: "https://example.org/x" }],
  ])
    expect(bodyOf(draftOf({ ...stored, then }), stored).then).toEqual(then);
});

test("a 'not' is shown as none of these, and says the same once saved", () => {
  const none: Node = { kind: "not", of: { kind: "any", of: [cond("name", "eq", "a"), cond("name", "eq", "b")] } };
  const draft = draftOf({ ...stored, when: none });
  expect(draft.when).toMatchObject({ kind: "none", of: [{ value: "a" }, { value: "b" }] });
  expect(bodyOf(draft, stored).when).toEqual(none);
  // Not all of them is not the same as none of them.
  const all: Node = { kind: "all", of: [cond("name", "eq", "a"), cond("name", "eq", "b")] };
  expect(bodyOf(draftOf({ ...stored, when: { kind: "not", of: all } }), stored).when).toEqual({ kind: "not", of: { kind: "any", of: [all] } });
  expect(bodyOf(draftOf({ ...stored, when: cond("name", "eq", "a") }), stored).when).toEqual({ kind: "all", of: [cond("name", "eq", "a")] });
});

test("a new one is saved switched off, and an event has nothing that held", () => {
  expect(bodyOf(draftOf(null), null)).toMatchObject({ id: "", enabled: false, interval_secs: 900, cap: 500 });
  expect(JSON.stringify(bodyOf(draftOf({ ...stored, trigger: "added" }), stored).when)).not.toContain('"for"');
});

test("the unit is part of an amount", () => {
  expect([amountOf("36h", "duration"), amountOf("3600", "duration"), amountOf("", "duration"), amountOf("d", "duration")]).toEqual([["36", "h"], ["3600", "s"], ["", "d"], ["", "d"]]);
  expect([amountOf("500gib", "size"), amountOf("500 GB", "size"), amountOf("1024", "size"), amountOf("", "size")]).toEqual([["500", "GiB"], ["500", "GB"], ["1024", "B"], ["", "GiB"]]);
  expect([lengthOf(900), lengthOf(5400), lengthOf(86400), lengthOf(61)]).toEqual(["15m", "90m", "1d", "61s"]);
  expect([secondsOf("1.5h"), secondsOf("x"), secondsOf("-1d")]).toEqual([5400, null, null]);
});

test("what the daemon would refuse is told before", () => {
  const when = (...of: Node[]) => ({ when: { kind: "all", of } as Node });
  expect(wrong({})).toEqual([]);
  expect(wrong({ name: " ", interval_secs: 30, cap: 9000 })).toEqual(["needed", "interval", "cap"]);
  expect(wrong(when())).toEqual(["empty"]);
  expect(wrong(when(cond("name", "eq", "")))).toEqual(["needed"]);
  expect(wrong(when(cond("category", "eq", "")))).toEqual([]);
  expect(wrong(when(cond("category", "contains", "")))).toEqual(["needed"]);
  expect(wrong(when(cond("external_links", "eq", "many")))).toEqual(["number"]);
  expect(wrong(when(cond("tag_age", "gt", "2d")))).toEqual(["needed"]);
  expect(wrong(when(cond("name", "eq", "a", { for: "d" })))).toEqual(["hold"]);
  expect(wrong({ trigger: "completed" })).toEqual(["timer_only", "timer_only"]);
  expect(wrong({ then: [] })).toEqual(["no_action"]);
  expect(wrong({ then: [{ type: "delete" }, { type: "pause" }] })).toEqual(["alone"]);
  expect(wrong({ then: [{ type: "webhook", url: "https://example.org" }] })).toEqual(["timer_webhook"]);
  expect(wrong({ then: [{ type: "set_location", to: "/a/../b" }, { type: "add_trackers", urls: ["a.example.org"] }] })).toEqual(["folder", "announce"]);
});

test("the last condition taken out of a group takes the group too", () => {
  const { when } = draftOf(stored);
  const inner = when.of[1] as Group;
  const [first, second] = inner.of as Rule[];
  const one = put(when, first!.id, null);
  expect((one.of[1] as Group).of).toEqual([second]);
  expect(put(one, second!.id, null).of).toHaveLength(1);
  expect(put(when, first!.id, { ...first!, value: "books" }).of[1]).toMatchObject({ of: [{ value: "books" }, second] });
});

test("a condition just added has nothing chosen, even where empty would do", () => {
  expect([...wrongIn({ ...draftOf(null), name: "x", then: [{ id: -1, type: "pause", tags: "", urls: "" }] }, fields).values()]).toEqual(["needed"]);
});

test("a value does not follow a condition to another field", () => {
  const rule = { ...(draftOf(stored).when.of[0] as Rule), op: "ge" };
  expect(about(rule, fields[5]!)).toMatchObject({ id: rule.id, field: "user_paused", op: "eq", value: "true", hold: "7d" });
});

test("hardlinks are asked for anywhere in the tree", () => {
  expect([asksLinks(stored.when), asksLinks({ kind: "not", of: stored.when! }), asksLinks(cond("name", "eq", "a")), asksLinks(null)]).toEqual([true, true, false, false]);
});

test("saving keeps a text as it is, and what this page does not know", () => {
  const kept = (over: Partial<Workflow>) => {
    const was = { ...stored, ...over };
    return bodyOf(draftOf(was), was);
  };
  const spaced: Node = { kind: "all", of: [cond("name", "contains", " CAM "), cond("new_field", "gt", "1", { tag: "x" })] };
  expect(kept({ when: spaced }).when).toEqual(spaced);
  const newer = [{ type: "rename", pattern: "x", tags: ["y"] }] as unknown as Workflow["then"];
  expect(kept({ then: newer }).then).toEqual(newer);
});

test("an event needs no condition, and what is hidden for it is not checked", () => {
  const draft = draftOf({ ...stored, trigger: "added", when: { kind: "all", of: [] } });
  expect(wrongIn(draft, fields).size).toBe(0);
  expect(wrongIn({ ...draft, trigger: "schedule" }, fields).size).toBe(1);
  expect(wrongIn({ ...draft, when: { ...draft.when, kind: "none" } }, fields).size).toBe(1);
  expect(bodyOf({ ...draft, cap: "abc", every: "" }, null)).toMatchObject({ cap: 500, interval_secs: 900 });
});

test("the last condition of a group goes with it, and the one beside is next", () => {
  const { when } = draftOf(stored);
  const [first, group] = when.of as [Rule, Group];
  const [a, b] = group.of as [Rule, Rule];
  expect(nextTo(when, a.id)).toBe(b.id);
  const alone = put(when, a.id, null);
  expect(nextTo(alone, b.id)).toBe(first.id);
});

test("a folder of either system", () => {
  const wrong = (to: string) => {
    const draft = draftOf({ ...stored, then: [{ type: "set_location", to }] });
    return [...wrongIn(draft, fields).values()];
  };
  expect([wrong("/data"), wrong("D:\\data"), wrong("\\\\nas\\x")]).toEqual([[], [], []]);
  expect([wrong("data"), wrong("/a/../b")]).toEqual([["folder"], ["folder"]]);
});

describe("what waits on a torrent", () => {
  beforeAll(async () => {
    (globalThis as { document?: unknown }).document = { documentElement: {} };
    await loadLanguage("en");
  });
  const stand = (over: Partial<Stand>): Stand => ({ field: "ratio", op: "ge", value: "1", kind: "number", holds: false, current: 0.4, ...over });

  it("says a condition and its value in the words of its kind", () => {
    const said = (over: Partial<Stand>) => [condition(stand(over)), current(stand(over))];
    expect(said({})).toEqual(["Ratio is at least 1", "0.4"]);
    expect(said({ field: "seeding_time", kind: "duration", value: "3d", current: 90_000 })).toEqual(["Time spent seeding is at least 3 d", "1 d 1 h"]);
    expect(said({ field: "user_paused", op: "eq", kind: "bool", value: "true", current: false })).toEqual(["Stopped by hand is yes", "no"]);
    expect(said({ field: "category", op: "eq", kind: "text", value: "", current: "films" })).toEqual(["Category is None", "films"]);
    expect(said({ field: "progress", kind: "percent", value: "50", current: 100 })).toEqual(["Progress is at least 50%", "100%"]);
    expect(said({ field: "tag_age", op: "gt", kind: "duration", value: "36h", tag: "old", current: null })).toEqual(["Time since tagged (old) is more than 36 h", "–"]);
    expect(said({ field: "progress", op: "gt", kind: "percent", value: "33.3", current: 1.46 })).toEqual(["Progress is more than 33.3%", "1.4%"]);
    expect(said({ field: "upload_rate", op: "lt", kind: "size", value: "100KB", current: 2048 })).toEqual(["Upload speed is less than 100 KB/s", "2.00 KiB/s"]);
    // A category is called what its owner calls it.
    expect(said({ field: "category", op: "eq", kind: "text", value: "other", current: "dead" })).toEqual(["Category is other", "dead"]);
    expect(said({ field: "tracker_error_class", op: "eq", kind: "text", value: "dead", current: "auth" })).toEqual(["Tracker error, on all its trackers is Not registered", "Refused passkey or account"]);
  });
  it("says for how long, and what must not be", () => {
    const paused = { field: "user_paused", op: "eq", kind: "bool", value: "true", for_secs: 604_800 } as const;
    expect(condition(stand(paused))).toBe("Stopped by hand is yes, for at least 7 d");
    expect(condition(stand({ ...paused, due: 5 }))).toBe("Stopped by hand is yes");
    expect(condition(stand({ negated: true }))).toBe("Not: Ratio is at least 1");
    expect([span(604_800), span(864_437)]).toEqual(["7 d", "10 d 0 h"]);
  });
});
