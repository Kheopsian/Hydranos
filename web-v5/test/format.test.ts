import { beforeAll, expect, test } from "vitest";
import { bytes, count, decimal, longDate, NONE, shortCount, shortDate, speed, uptime } from "../src/format";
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

test("numbers and words follow the language", async () => {
  await loadLanguage("fr");
  expect(decimal(2.31)).toBe("2,31");
  expect(uptime(6 * 86400)).toBe("6 j 0 h");
  await loadLanguage("en");
  expect(decimal(2.31)).toBe("2.31");
});
