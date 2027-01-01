import { type Language, language, t } from "./i18n";

const SIZES = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"] as const;
export const PIB = 2 ** 50;

const cache = new Map<string, Intl.NumberFormat>();
function numbers(options: Intl.NumberFormatOptions): Intl.NumberFormat {
  const id = language.value + JSON.stringify(options);
  let found = cache.get(id);
  if (!found) cache.set(id, (found = new Intl.NumberFormat(language.value, options)));
  return found;
}

/** Shown for a figure the daemon has not measured yet: not the same as 0. */
export const NONE = "–";

export function count(n: number | null | undefined): string {
  return n == null ? NONE : numbers({ maximumFractionDigits: 0 }).format(n);
}

/** "1.05M", for the narrow places. */
export function shortCount(n: number): string {
  if (n < 10_000) return count(n);
  return numbers({ notation: "compact", maximumSignificantDigits: 3 }).format(n);
}

export function decimal(n: number | null | undefined, digits = 2): string {
  if (n == null) return NONE;
  return numbers({ minimumFractionDigits: digits, maximumFractionDigits: digits }).format(n);
}

/** As many decimals as the value has, two at most. */
export function figure(n: number): string {
  return numbers({ maximumFractionDigits: 2 }).format(n);
}

/** Four significant digits, two decimals at most. */
export function bytes(n: number | null | undefined): string {
  if (n == null) return NONE;
  if (n < 1) return "0 B";
  let step = Math.min(Math.floor(Math.log2(n) / 10), SIZES.length - 1);
  // What rounds to 1,024 is 1 of the next.
  if (step < SIZES.length - 1 && Math.round(n / 1024 ** step) >= 1024) step++;
  const value = n / 1024 ** step;
  if (step === 0) return `${count(value)} B`;
  const digits = Math.min(2, Math.max(0, 3 - Math.floor(Math.log10(value))));
  return `${decimal(value, digits)} ${SIZES[step]}`;
}

export function speed(n: number | null | undefined): string {
  return n == null ? NONE : `${bytes(n)}/s`;
}

/** Of a link, in megabits per second: "9.1 Gbps". */
export function linkSpeed(mbps: number | null): string {
  if (mbps === null) return NONE;
  return mbps >= 1000 ? `${decimal(mbps / 1000, 1)} Gbps` : `${count(mbps)} Mbps`;
}

export function uptime(seconds: number): string {
  const d = Math.floor(seconds / 86_400);
  const h = Math.floor((seconds % 86_400) / 3600);
  const m = Math.floor((seconds % 3600) / 60);
  if (d > 0) return t("time.days_hours", { d, h });
  if (h > 0) return t("time.hours_minutes", { h, m });
  return t("time.minutes", { m });
}

/** To the second, as a race counts: "41 s", "6 min 12 s". */
export function lap(seconds: number): string {
  const whole = Math.round(seconds);
  if (whole >= 3600) return uptime(whole);
  const [m, s] = [Math.floor(whole / 60), whole % 60];
  if (!m) return t("time.seconds", { s });
  return s ? t("time.minutes_seconds", { m, s }) : t("time.minutes", { m });
}

/** English writes the day first, as the design does. The Portuguese is that of Portugal: a plain "pt" has the longer dates of Brazil. */
const DATES: Partial<Record<Language, string>> = { en: "en-GB", pt: "pt-PT" };
const dates = () => DATES[language.value] ?? language.value;

// Kept: making one costs more than the row it is for.
const dateCache = new Map<string, Intl.DateTimeFormat>();
function dateFormat(options: Intl.DateTimeFormatOptions): Intl.DateTimeFormat {
  const id = dates() + JSON.stringify(options);
  let found = dateCache.get(id);
  if (!found) dateCache.set(id, (found = new Intl.DateTimeFormat(dates(), options)));
  return found;
}

/** "20 Dec, 14:10", or "20 Dec 2025" for another year. Seconds since 1970. */
export function moment(seconds: number, now = new Date()): string {
  if (seconds <= 0) return NONE;
  const day = new Date(seconds * 1000);
  const rest: Intl.DateTimeFormatOptions =
    day.getFullYear() === now.getFullYear()
      ? { hour: "2-digit", minute: "2-digit" }
      : { year: "numeric" };
  return dateFormat({ day: "numeric", month: "short", ...rest }).format(day);
}

/** "20 Dec, 14:10", in any year: for what is recent. */
export const stamp = (seconds: number) => dateFormat({ day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" }).format(new Date(seconds * 1000));

/** "14:29", of the time given in seconds since 1970. */
export const hour = (seconds: number) => dateFormat({ hour: "2-digit", minute: "2-digit" }).format(new Date(seconds * 1000));

/** "14:29:58" */
export const clock = (when: Date) => dateFormat({ hour: "2-digit", minute: "2-digit", second: "2-digit" }).format(when);

/** A share of 1 as "70.9%". Rounded down, so that only a whole thing reads 100%. */
export function percent(share: number, digits = share >= 1 ? 0 : 1): string {
  return numbers({
    style: "percent",
    minimumFractionDigits: digits,
    maximumFractionDigits: digits,
  }).format(Math.floor(share * 1000) / 1000);
}

/** A day the daemon wrote as "2027-01-31", which names no time zone. */
export function longDate(iso: string): string {
  const day = new Date(`${iso}T00:00:00Z`);
  if (Number.isNaN(day.getTime())) return iso;
  return new Intl.DateTimeFormat(dates(), { dateStyle: "long", timeZone: "UTC" }).format(day);
}

/** The records' "Nov 14", in the reader's language. */
export function shortDate(monthDay: string): string {
  // Browsers read a date in almost any text, so the shape is checked first.
  const day = new Date(/^[A-Z][a-z]{2} \d{1,2}$/.test(monthDay) ? `${monthDay} 2000 UTC` : "");
  if (Number.isNaN(day.getTime())) return monthDay;
  return new Intl.DateTimeFormat(dates(), {
    day: "numeric",
    month: "short",
    timeZone: "UTC",
  }).format(day);
}
