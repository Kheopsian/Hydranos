import { computed, signal } from "@preact/signals";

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
addEventListener("hashchange", () => {
  hash.value = location.hash;
});

export const page = computed(() => pageOf(hash.value));
export const linkTo = (to: Page) => `#/${to}`;
