import { computed, signal } from "@preact/signals";
import { type Place, placeIn } from "./detail";

export const PAGES = [
  "overview",
  "race",
  "hoard",
  "categories",
  "workflows",
  "rss",
  "trackers",
  "nodes",
  "config",
  "benchmark",
  "jobs",
  "logs",
  "changelog",
  "more",
] as const;
export type Page = (typeof PAGES)[number];

export function pageOf(hash: string): Page {
  const name = hash.replace(/^#\/?/, "").split(/[/?]/)[0];
  return PAGES.find((p) => p === name) ?? "overview";
}

const hash = signal(location.hash);
/** Asks before another page is opened, while this one holds something unsaved. */
let holding: ((go: () => void) => void) | null = null;
export const holdPage = (ask: typeof holding) => void (holding = ask);

addEventListener("hashchange", () => {
  const to = location.hash;
  if (holding && pageOf(to) !== page.peek()) {
    history.replaceState(history.state, "", hash.peek());
    holding(() => (location.hash = to));
  } else hash.value = to;
});
addEventListener("beforeunload", (e) => holding && e.preventDefault());

export const page = computed(() => pageOf(hash.value));
/** What is after the page in the address: a section of Config. */
export const part = computed(() => hash.value.replace(/^#\/?/, "").split(/[/?]/)[1] ?? "");
export const linkIn = (to: Page, section = "") => (section ? `#/${to}/${section}` : `#/${to}`);
/** The torrent whose panel is open on this page. */
export const opened = computed(() => (page.value === "race" || page.value === "hoard" ? placeIn(hash.value) : null));
export const linkTo = (to: Page, torrent?: Place) =>
  torrent ? `#/${to}/${torrent.hash}/${encodeURIComponent(torrent.agent)}` : `#/${to}`;

/** Open a torrent of the page that is shown. "Back" closes it, and does not go through each one seen. */
export function openTorrent(torrent: Place) {
  const to = linkTo(page.peek(), torrent);
  if (opened.peek()) history.replaceState(history.state, "", to);
  else history.pushState({ over: true }, "", to);
  hash.value = to;
}
export function closeTorrent() {
  if (!opened.peek()) return;
  // At once: going back takes a moment, and a second call would go back twice.
  hash.value = linkTo(page.peek());
  if ((history.state as { over?: boolean } | null)?.over) history.back();
  else history.replaceState(null, "", hash.value);
}
