import { expect, test, vi } from "vitest";

vi.mock("../src/api/client", () => ({ api: vi.fn(), access: { value: "signed_in" } }));
const { reached } = await import("../src/pages/overview/records");

test("a record of 0 is left out: nothing was done for it", () => {
  const record = (label: string, value: number, unit: string) => ({ label, value, unit, date: "2026-12-31" });
  const day = record("Best upload day", 0.01, "TiB");
  expect(reached([record("Peak upload", 0, "Gbps"), day, record("Peak swarm peers", 0, "")])).toEqual([day]);
});
