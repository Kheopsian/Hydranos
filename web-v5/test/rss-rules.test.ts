import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { aboutField, NameTaken, newTest, type RssRule, ruleBody, ruleDraft, RuleMoved, saveRule, testsIn, turnRule, wrongInRule } from "../src/state/rss-rules";
import type { Group } from "../src/state/tree";

const rule: RssRule = {
  name: "Debian",
  enabled: true,
  priority: 3,
  useRegex: false,
  mustContain: "debian amd64",
  mustNotContain: "",
  episodeFilter: "",
  affectedFeeds: ["https://a.example/rss"],
  ignoreDays: 2,
  lastMatch: "Tue, 29 Dec 2026 10:00:00 +0000",
  smartFilter: false,
  previouslyMatchedEpisodes: ["1x2"],
  addPaused: null,
  assignedCategory: "isos",
  savePath: "",
  conditions: {
    match: "all",
    rows: [
      { field: "size", op: "between", value: "700 m", value2: "1,5 GB" },
      { match: "any", rows: [{ field: "title", op: "contains", value: " dvd " }, { field: "age", op: "lt", value: "12" }] },
    ],
  },
};

test("a rule that is not changed is sent as it is, in units the form has", () => {
  const body = ruleBody(ruleDraft(rule), rule);
  expect(body).toMatchObject({ priority: 3, ignoreDays: 2, addPaused: null, affectedFeeds: rule.affectedFeeds });
  expect(body.conditions).toEqual({
    match: "all",
    rows: [
      { field: "size", op: "between", value: "700MB", value2: "1.5GB" },
      { match: "any", rows: [{ field: "title", op: "contains", value: " dvd " }, { field: "age", op: "lt", value: "12h" }] },
    ],
  });
  expect(testsIn(rule.conditions)).toBe(3);
  // Left out, the daemon would keep the old ones.
  const when = { ...ruleDraft(rule).when, of: [] };
  expect(ruleBody({ ...ruleDraft(rule), when }, rule).conditions).toBeNull();
});

test("what the daemon would refuse, or that would say nothing, is told before", () => {
  const good = ruleDraft(rule);
  expect(wrongInRule(good).size).toBe(0);
  const [size, group] = good.when.of as [ReturnType<typeof newTest>, Group<ReturnType<typeof newTest>>];
  const with_ = (next: Partial<typeof size>) => [...wrongInRule({ ...good, when: { ...good.when, of: [{ ...size, ...next }, group] } }).values()];
  expect(with_({ value: "2GB" })).toEqual(["between"]);
  expect(with_({ value2: "GB" })).toEqual(["number"]);
  expect(with_({ op: "gt", value: "2GB", value2: "" })).toEqual([]);
  expect(with_({ field: "category", op: "contains", value: " " })).toEqual(["needed"]);
  // No category is one that can be asked for.
  expect(with_({ field: "category", op: "is", value: "" })).toEqual([]);
  expect([...wrongInRule({ ...good, name: " ", ignore: "-1", folder: "films" })]).toEqual([["name", "needed"], ["ignore", "days"], ["folder", "folder"]]);
  expect(aboutField(size, "title")).toEqual({ id: size.id, field: "title", op: "contains", value: "", value2: "" });
});

let stored: RssRule[];
let sent: [string, string, unknown][];
beforeEach(() => {
  stored = [rule, { ...rule, name: "Other" }];
  sent = [];
  for (const store of ["localStorage", "sessionStorage"]) vi.stubGlobal(store, { getItem: () => null });
  vi.stubGlobal("fetch", async (url: string, init?: RequestInit) => {
    const method = init?.method ?? "GET";
    if (method !== "GET") sent.push([method, url.replace(/^.*\/api\/rss\//, ""), JSON.parse(String(init?.body))]);
    return new Response(JSON.stringify({ feeds: [], rules: stored }), { headers: { "Content-Type": "application/json" } });
  });
});
afterEach(() => vi.unstubAllGlobals());

test("saving never puts a rule in the place of another", async () => {
  await expect(saveRule({ ...ruleDraft(null), name: "Other" }, null)).rejects.toBeInstanceOf(NameTaken);
  await expect(saveRule({ ...ruleDraft(rule), name: "Other" }, rule)).rejects.toBeInstanceOf(NameTaken);
  stored = [{ ...rule, mustContain: "ubuntu" }];
  await expect(saveRule(ruleDraft(rule), rule)).rejects.toBeInstanceOf(RuleMoved);
  expect(sent).toEqual([]);
  // What it took meanwhile is no change of the rule.
  stored = [{ ...rule, lastMatch: "", previouslyMatchedEpisodes: [] }];
  expect(await saveRule({ ...ruleDraft(rule), name: "A/B" }, rule)).toBe("A/B");
  expect(sent.map(([method, path]) => [method, path])).toEqual([["POST", "preview"], ["POST", "rules/Debian/rename"], ["PUT", "rules/A%2FB"]]);
  expect(sent[0]?.[2]).not.toHaveProperty("lastMatch");
});

test("a switch in the list is not undone by an open form", async () => {
  stored = [{ ...rule, enabled: false }];
  await saveRule(ruleDraft(rule), rule);
  expect(sent[0]?.[2]).toMatchObject({ enabled: false });
  await saveRule({ ...ruleDraft({ ...rule, enabled: false }), enabled: true }, { ...rule, enabled: false });
  expect(sent[1]?.[2]).toMatchObject({ enabled: true });
});

test("a rule needs a place to put what it takes", () => {
  const nowhere = { ...ruleDraft(rule), category: "" };
  expect(wrongInRule(nowhere).get("folder")).toBe("nowhere");
  expect(wrongInRule({ ...nowhere, folder: "/data" }).size).toBe(0);
});

test("a switch sends the rule as it is stored by then", async () => {
  stored = [{ ...rule, mustContain: "ubuntu" }];
  await turnRule("Debian", false);
  expect(sent[0]?.[2]).toMatchObject({ mustContain: "ubuntu", enabled: false, conditions: rule.conditions });
  expect(sent[0]?.[2]).not.toHaveProperty("previouslyMatchedEpisodes");
});
