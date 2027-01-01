import { beforeAll, expect, test } from "vitest";
import { bytes, count, decimal, longDate, moment, NONE, percent, shortCount, shortDate, speed, uptime } from "../src/format";
import { loadLanguage } from "../src/i18n";

beforeAll(async () => {
  (globalThis as { document?: unknown }).document = { documentElement: {} };
  await loadLanguage("en");
});

test("sizes keep four significant digits, two decimals at most", () => {
  expect(bytes(0)).toBe("0 B");
  expect(bytes(0.4)).toBe("0 B");
  expect(bytes(1023)).toBe("1,023 B");
  expect(bytes(1024)).toBe("1.00 KiB");
  expect(bytes(398.6 * 1024 ** 2)).toBe("398.6 MiB");
  expect(bytes(14.6 * 1024 ** 4)).toBe("14.60 TiB");
  expect(bytes(1.42 * 1024 ** 5)).toBe("1.42 PiB");
  expect(bytes(1024 ** 5 - 1)).toBe("1.00 PiB");
  expect(bytes(1023.4 * 1024 ** 4)).toBe("1,023 TiB");
  expect(bytes(5000 * 1024 ** 5)).toBe("5,000 PiB");
});

test("a figure not measured yet is not a zero", () => {
  for (const f of [bytes, count, decimal, speed]) {
    expect(f(null)).toBe(NONE);
    expect(f(0)).not.toBe(NONE);
  }
});

test("counts shorten from ten thousand", () => {
  expect(shortCount(9999)).toBe("9,999");
  expect(shortCount(1_053_565)).toBe("1.05M");
});

test("uptime shows its two largest units", () => {
  expect(uptime(59)).toBe("0 min");
  expect(uptime(3 * 3600 + 120)).toBe("3 h 2 min");
  expect(uptime(6 * 86400 + 4 * 3600 + 5)).toBe("6 d 4 h");
});

test("days the daemon wrote do not move with the time zone", () => {
  expect(longDate("2027-01-31")).toBe("31 January 2027");
  expect(shortDate("Nov 14")).toBe("14 Nov");
  expect(shortDate("Feb 29")).toBe("29 Feb");
  expect(shortDate("soon")).toBe("soon");
});

test("a moment has its time this year, and its year before", () => {
  const now = new Date(2026, 11, 30);
  const at = (...when: [number, number, number, number, number]) => new Date(...when).getTime() / 1000;
  expect(moment(at(2026, 11, 20, 14, 10), now)).toBe("20 Dec, 14:10");
  expect(moment(at(2025, 0, 2, 9, 5), now)).toBe("2 Jan 2025");
  expect(moment(0, now)).toBe(NONE);
});

test("Portuguese has the dates of Portugal, which fit in the lists", async () => {
  await loadLanguage("pt");
  expect(moment(new Date(2025, 11, 31).getTime() / 1000, new Date(2026, 11, 30))).toBe("31/12/2025");
  await loadLanguage("en");
});

test("only a whole thing reads 100%", () => {
  expect(percent(0.99996)).toBe("99.9%");
  expect(percent(1)).toBe("100%");
  expect(percent(0)).toBe("0.0%");
});

test("numbers and words follow the language", async () => {
  await loadLanguage("fr");
  expect(decimal(2.31)).toBe("2,31");
  expect(uptime(6 * 86400)).toBe("6 j 0 h");
  await loadLanguage("en");
  expect(decimal(2.31)).toBe("2.31");
});
