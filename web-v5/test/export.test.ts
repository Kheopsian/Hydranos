import { expect, test, vi } from "vitest";
import { exportFields, refusal } from "../src/state/export";
import type { Picked, Selection } from "../src/state/selection";

vi.mock("../src/i18n", () => ({ t: (key: string) => key }));

test("the rows go with their engine, and the trackers when asked", () => {
  const rows: Selection = { by: "rows", rows: new Map([["a", { hash: "a", agent: "local-hoard", name: "x" } as Picked]]) };
  expect(exportFields(rows, "hoard", "txt")).toEqual({
    format: "txt",
    selection: '{"items":[{"hash":"a","agent":"local-hoard"}]}',
  });
  expect(exportFields(rows, "hoard", "zip", true).strip_trackers).toBe("1");
});

test("a list that grew meanwhile is not refused", () => {
  const all: Selection = { by: "filters", filters: [], matched: 9, except: new Map() };
  const sent = JSON.parse(exportFields(all, "hoard", "csv").selection ?? "") as { expect: number; view: string };
  expect(sent.expect).toBeGreaterThan(1e12);
  expect(sent.view).toBe("hoard");
});

test("a refusal always says something", () => {
  expect(refusal('{"error":"no torrent"}')).toBe("no torrent");
  expect(refusal(" 502 Bad Gateway ")).toBe("502 Bad Gateway");
  expect(refusal('{"why":1}')).toBe('{"why":1}');
  for (const nothing of ["", undefined]) expect(refusal(nothing)).toBe("export.failed");
});
