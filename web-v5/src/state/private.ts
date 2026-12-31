import { computed, effect, signal } from "@preact/signals";
import { access } from "../api/client";
import { arrived, save, saved, settings } from "./settings";

/** For the moment before the server's settings are read: nothing real may flash by. */
const SEEN = "hydranos_private";
const before = signal<boolean | null>(false);

/** Private mode: what is on screen names nothing real. Only what is drawn changes, never what is sent. */
export const isPrivate = computed(() => {
  const chosen = settings.value.private_mode;
  if (typeof chosen === "boolean") return chosen;
  // On a new device the server has yet to say it: hidden until then.
  return before.value ?? !arrived.value;
});

export function followPrivate(): void {
  const last = localStorage.getItem(SEEN) ?? localStorage.getItem("hydra_incognito");
  before.value = last === null ? null : last === "1";
  effect(() => {
    // The fields one types in are hidden by the style sheet. Not before
    // signing in: they hold nothing of the server, and one has to see them.
    document.documentElement.toggleAttribute("data-private", isPrivate.value && access.value === "signed_in");
    if (!arrived.value) return;
    // Not a choice still being saved: the server may refuse it.
    const held = saved.value.private_mode ?? before.value;
    localStorage.setItem(SEEN, held === true ? "1" : "0");
  });
}

/** The last choice did not reach the server: it was taken back, and what is real may be on screen again. */
export const privateRefused = signal(false);
export async function setPrivate(on: boolean): Promise<void> {
  privateRefused.value = false;
  try {
    await save("private_mode", on);
  } catch {
    privateRefused.value = true;
  }
}

const NAMES = [
  "ubuntu-24.04-desktop-amd64",
  "debian-12-amd64-netinst",
  "fedora-41-workstation-x86_64",
  "archlinux-x86_64",
  "linuxmint-22-cinnamon-64bit",
  "manjaro-kde-24.0-x86_64",
  "pop-os_22.04_amd64",
  "opensuse-leap-15.6-x86_64",
  "almalinux-9.5-x86_64-dvd",
  "rocky-9.5-x86_64-minimal",
];
const CATEGORIES = ["Ubuntu", "Debian", "Fedora", "Arch", "Mint", "Manjaro", "Pop!_OS", "openSUSE", "AlmaLinux", "Rocky"];

/**
 * The stand-in of each real value, until the page is loaded again. They are
 * numbered as they come: one made from the real value could be guessed back,
 * by trying the names of known trackers.
 */
const given = new Map<string, Map<string, string>>();
/** All of them: a text that has one already keeps it. */
const made = new Set<string>();

function stand(kind: string, real: string, make: (n: number) => string): string {
  if (!isPrivate.value || !real || real === "?") return real;
  let known = given.get(kind);
  if (!known) given.set(kind, (known = new Map()));
  let is = known.get(real);
  if (is === undefined) {
    known.set(real, (is = make(known.size)));
    made.add(is);
  }
  return is;
}
/** The names of a list in turn, then again with a number. */
const from = (list: readonly string[], n: number, join: string) =>
  `${list[n % list.length]}${n < list.length ? "" : join + (Math.floor(n / list.length) + 1)}`;

const name = (real: string) => stand("name", real, (n) => `${from(NAMES, n, "-")}.iso`);
const category = (real: string) => stand("category", real, (n) => from(CATEGORIES, n, " "));
const tag = (real: string) => stand("tag", real, (n) => `tag-${n + 1}`);
const folder = (real: string) => stand("folder", real, (n) => `/data/folder-${n + 1}`);
/** A tracker is named by its host, or by the name it was given. */
const tracker = (real: string) => stand("tracker", real, (n) => `tracker-${n + 1}.example.org`);
const node = (real: string) => stand("node", real, (n) => `node-${n + 1}`);
/** The addresses kept for documentation. There are 762 of version 4: then they come again. */
const RANGES = ["203.0.113", "198.51.100", "192.0.2"];
const address = (real: string) =>
  stand("address", real, (n) => (real.includes(":") ? `2001:db8::${(n + 1).toString(16)}` : `${RANGES[Math.floor(n / 254) % 3]}.${(n % 254) + 1}`));
/** A file of a torrent, or one on this disk: what kind it is stays. */
const file = (real: string) => stand("file", real, (n) => `file-${n + 1}${/\.[a-z0-9]{1,5}$/i.exec(real)?.[0] ?? ""}`);
/** What someone called a rule, a feed or a workflow. */
const title = (real: string) => stand("title", real, (n) => `Example ${n + 1}`);

/** An address with a scheme. What is after its host can hold a passkey. */
function url(real: string): string {
  if (!isPrivate.value || !real) return real;
  const [, scheme, host] = /^([a-z][a-z0-9+.-]*):\/\/(?:[^/@\s]*@)?(\[[^\]]*\]|[^/:?#\s]+)/i.exec(real) ?? [];
  return scheme && host ? `${scheme}://${made.has(host) ? host : tracker(host)}/…` : "…";
}

/** An address with a scheme, in a text. */
const URLS = /\b[a-z][a-z0-9+.-]{0,20}:\/\/[^\s"'<>)]+/giu;
/** A path. A folder can hold spaces: it goes on to a quote, a ": " or the end, so more than it may be hidden. */
const PATHS = /(?:(?<![\p{L}\p{N}_/.])\/(?=[^\s/])|(?<![\p{L}\p{N}])[a-z]:\\|(?<!\\)\\\\(?=[^\s\\]))(?:(?!: )[^"`\n])*/giu;
/** What else a text can name without quotes. */
const PARTS =
  /"[^"]*"|(?<![\p{L}\p{N}])'[^'\s][^']*'(?!\p{L})|`[^`]*`|\bmagnet:\S+|\[?::(?:[0-9a-f]{1,4}:)?\d{1,3}(?:\.\d{1,3}){3}\]?|\b\d{1,3}(?:\.\d{1,3}){3}\b|(?<![\w:])\[?[0-9a-f]{0,4}(?::[0-9a-f]{0,4}){2,7}\]?(?![\w:])|\b[0-9a-f]{40,64}\b|\b[0-9a-f]{8}\b(?=:)|(?<![\p{L}\p{N}_.-])[\p{L}\p{N}_-]+(?:\.[\p{L}\p{N}_-]+)+|(?<![\p{L}\p{N}_.-])(?!(?:port|error|code|status|line):)\p{L}[\p{L}\p{N}_-]*(?=:\d{3,5}\b)/giu;

function part(real: string): string {
  if (/^["'`]/.test(real)) return `${real[0]}…${real[0]}`;
  if (/^\d{1,3}(\.\d{1,3}){3}$/.test(real)) return address(real);
  if (/^magnet:|^[0-9a-f]{8}$|^[0-9a-f]{40,}$/i.test(real)) return "…";
  if (real.includes(":")) return /[0-9a-f]/i.test(real) && !/^\d+:\d+:\d+$/.test(real) ? address(real) : real;
  // "1.5s" and "4.14.0" name nothing: the last part of a host starts with two letters.
  return !real.includes(".") || /\.\p{L}[\p{L}\p{N}-]+$/u.test(real) ? tracker(real) : real;
}

/** A tracker by the name it was given, which has the same stand-in as its host. */
const called = (host: string, is: string) => (isPrivate.value ? tracker(host) : is);

/** The value of a condition, by the name the daemon gives its field. */
function value(field: string, real: string): string {
  switch (field) {
    case "name":
      return name(real);
    case "category":
      return category(real);
    case "tracker_host":
      return tracker(real);
    case "tags":
      return real.split(", ").map(tag).join(", ");
    case "save_path":
      return folder(real);
    // A part of one is enough to know it, and nothing in it says what it is.
    case "info_hash":
    case "tracker_error_msg":
      return hidden(real);
    case "engine":
      return real;
    default:
      return text(real);
  }
}

/** Names that a text to come can hold, told even while the mode is off: it can be turned on with that text on screen. */
const met = new Set<string>();
export const meet = (real: string) => void (real && met.add(real));

/** A tracker can write any length. */
const LONGEST = 2000;
/** What is settled in a text is one of these characters, which nobody writes. */
const FIRST = 0xe000;
const MOST = 6000;

/** What the daemon or a tracker wrote: the values already on screen, and what looks like an address or a path. */
function text(real: string): string {
  if (!isPrivate.value || !real || made.has(real)) return real;
  met.forEach(name);
  met.clear();
  for (const known of given.values()) {
    const is = known.get(real);
    if (is !== undefined) return is;
  }
  // What is settled is set apart, so that what comes next leaves it alone.
  const settled: string[] = [];
  const aside = (is: string) => (settled.length < MOST ? String.fromCharCode(FIRST + settled.push(is) - 1) : "…");
  const back = (some: string) => some.replace(/[\ue000-\uf8ff]/g, (c) => settled[c.charCodeAt(0) - FIRST] ?? "…");
  let left = real.length > LONGEST ? `${real.slice(0, LONGEST)}…` : real;
  const put = (values: [string, string][]) => {
    // The longest first: one can be in another.
    for (const [value, is] of values.sort(([a], [b]) => b.length - a.length)) left = left.replace(whole(value), () => aside(is));
  };
  left = left.replace(/[\ue000-\uf8ff]/g, "…").replace(URLS, (found) => aside(url(found)));
  // A text can hold stand-ins already. One without a figure is a word like another.
  put([...made].filter((is) => /\d/.test(is) && left.includes(is)).map((is) => [is, is]));
  left = left.replace(PATHS, (found) => {
    const path = back(found).replace(/[\s.,;)]+$/, "");
    return aside(made.has(path) ? path : folder(path));
  });
  const seen: [string, string][] = [];
  for (const known of given.values())
    // A figure or a letter alone says nothing.
    for (const pair of known) if (pair[0].length > 1 && !/^\d{1,3}$/.test(pair[0]) && left.includes(pair[0])) seen.push(pair);
  put(seen);
  return back(left.replace(PARTS, (found) => part(back(found))));
}
/** A value in a text, and not inside a word. */
const whole = (value: string) => new RegExp(`(?<![\\p{L}\\p{N}])${value.replace(/[\\^$.*+?()[\]{}|]/g, "\\$&")}(?![\\p{L}\\p{N}])`, "gu");

/** What has no stand-in of its own: a pattern, or what a setting holds. */
const hidden = (real: string) => (isPrivate.value && real ? "•••" : real);

/** What to draw in place of a real value: itself, unless private mode is on. */
export const mask = { name, category, tag, folder, tracker, node, address, file, title, url, value, text, called, hidden };
