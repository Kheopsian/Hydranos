import { useSignal } from "@preact/signals";
import { ArrowDown, ArrowUp, ChevronRight } from "lucide-preact";
import { useEffect, useLayoutEffect, useRef } from "preact/hooks";
import { status } from "../../api/stream";
import type { Role } from "../../api/types";
import { bytes, count, speed } from "../../format";
import { type Key, t } from "../../i18n";
import {
  hide,
  readTrackers,
  type Standing,
  STANDINGS,
  type Tracker,
  trackers,
  trackersFailed,
} from "../../state/announce";
import { every } from "../../state/drain";
import { mask } from "../../state/private";
import { useSaving } from "../../ui/saving";
import { Details } from "./details";
import { AddDialog, HideDialog } from "./dialogs";
import { Moving } from "./move";

const LOOK_MS = 10_000;

/** One not listed any more is taken for hoard, as in the graphs. */
export const roleOf = (engine: string): Role =>
  (status.value?.engines.find((e) => e.id === engine)?.role ?? engine) === "race" ? "race" : "hoard";
export const nameOf = (engine: string) =>
  engine === "race" || engine === "hoard" ? t(`nav.${engine}`) : engine;

const BUTTON =
  "h-11 cursor-pointer rounded-lg border border-line-strong px-3 font-semibold hover:bg-raised md:h-8.5";

type SortKey = "host" | "torrents" | "min_seed_hours" | "upload" | "errors";
interface Column {
  key: SortKey;
  label: Key;
  cell: (tracker: Tracker) => string;
  class: string;
}
const hours = (n: number) => (n < 0 ? t("trackers.not_set") : t("trackers.hours", { n: count(n) }));
const COLUMNS: readonly Column[] = [
  { key: "torrents", label: "cat.torrents", cell: (x) => count(x.torrents), class: "w-26" },
  { key: "min_seed_hours", label: "trackers.min_seed", cell: (x) => hours(x.min_seed_hours), class: "w-28 max-lg:hidden" },
  { key: "upload", label: "header.upload", cell: (x) => speed(x.upload), class: "w-28" },
  { key: "errors", label: "trackers.errors", cell: (x) => count(x.errors), class: "w-28 max-lg:hidden" },
];

export const TONE: Record<Standing, { dot: string; label: Key }> = {
  red: { dot: "bg-bad", label: "trackers.red" },
  amber: { dot: "bg-warn", label: "trackers.amber" },
  failing: { dot: "bg-warn", label: "trackers.failing" },
  ok: { dot: "bg-good", label: "trackers.ok" },
  never: { dot: "bg-muted", label: "trackers.never" },
  muted: { dot: "bg-muted", label: "trackers.muted" },
};

const CLASSES = ["rate_limited", "timeout", "invalid_passkey", "unknown_torrent", "dns", "connect", "http_error", "udp_proxied", "refused"] as const;
/** What went wrong, and how often. */
export function faultWords(kind: string, n: number): string {
  const known = CLASSES.find((c) => c === kind);
  return t(`trackers.fault_${known ?? "unnamed"}`, { count: n, n: count(n) });
}

/** The line under its name: what it does wrong, or that it is fine. */
function told({ standing, faults, errors, unlisted, ip_mode }: Tracker): string {
  if (errors === null) return t("trackers.errors_unknown");
  const words = faults.map(({ engine, classes }) =>
    t("trackers.on_engine", {
      what: classes.slice(0, 2).map((c) => faultWords(c.class, c.count)).join(", "),
      engine: nameOf(engine),
    }),
  );
  if (unlisted) words.unshift(t(`trackers.lists_no_${unlisted.family}`, { engine: nameOf(unlisted.engine) }));
  if (!words.length) words.push(t(standing === "never" ? "trackers.never_hint" : "trackers.no_alert"));
  if (ip_mode === "v4" || ip_mode === "v6") words.push(t(`trackers.only_${ip_mode}`));
  return words.join(". ");
}

export function Trackers() {
  useEffect(() => every(readTrackers, LOOK_MS), []);
  const sort = useSignal<{ key: SortKey; up: boolean }>({ key: "torrents", up: false });
  const open = useSignal<string | null>(null);
  const page = useRef<HTMLDivElement>(null);
  const asking = useSignal<"hide" | "add" | null>(null);
  const showHidden = useSignal(false);
  const { busy, failed, run } = useSaving();
  // A tracker that changes group is drawn anew, and would lose the focus.
  const had = document.activeElement;
  useLayoutEffect(() => {
    // A dialog gives it back by itself.
    if (!(had instanceof HTMLElement) || had.isConnected || had.closest("dialog") || document.activeElement !== document.body) return;
    const row = had.dataset.host && rowOf(had.dataset.host);
    (row || page.current?.querySelector<HTMLElement>("aside") || page.current)?.focus({ preventScroll: true });
  });
  const rowOf = (host: string) =>
    [...(page.current?.querySelectorAll<HTMLElement>("[data-host]") ?? [])].find((b) => b.dataset.host === host);
  const all = trackers.value;
  if (!all)
    return trackersFailed.value ? (
      <p class="py-20 text-center text-muted">{t("trackers.unread")}</p>
    ) : (
      <div aria-busy="true" class="h-80 animate-pulse rounded-xl border border-line bg-surface" />
    );
  const { key, up } = sort.value;
  const sorted = all
    .slice()
    .sort((a, b) => {
      const by = key === "host" ? a.host.localeCompare(b.host) : (a[key] ?? -1) - (b[key] ?? -1);
      return (up ? by : -by) || a.host.localeCompare(b.host);
    });
  const shown = sorted.filter((x) => !x.hidden);
  const hidden = sorted.filter((x) => x.hidden);
  const opened = all.find((x) => x.host === open.value);
  const close = () => {
    const host = open.value;
    open.value = null;
    if (host) queueMicrotask(() => (rowOf(host) ?? page.current)?.focus({ preventScroll: true }));
  };
  const sortBy = (next: SortKey) =>
    (sort.value = next === key ? { key, up: !up } : { key: next, up: next === "host" });
  return (
    <div ref={page} tabIndex={-1} class="flex items-start gap-4 outline-none">
      <div class="flex min-w-0 flex-1 flex-col gap-3">
        <div class="flex flex-wrap items-center gap-2 text-[0.8125rem]">
          <p class="min-w-0 flex-1 basis-60 text-muted">
            {t("trackers.count", { count: all.length, n: count(all.length) })}{" "}
            {hidden.length > 0 && t("trackers.hidden", { count: hidden.length, n: count(hidden.length) })}{" "}
            {hidden.length > 0 && (
              <button
                type="button"
                aria-expanded={showHidden.value}
                onClick={() => (showHidden.value = !showHidden.value)}
                class="cursor-pointer py-2.5 font-semibold text-accent hover:underline md:py-0"
              >
                {t(showHidden.value ? "trackers.conceal" : "trackers.reveal")}
              </button>
            )}
          </p>
          <button type="button" onClick={() => (asking.value = "hide")} class={BUTTON}>
            {t("trackers.hide_small")}
          </button>
          <button type="button" onClick={() => (asking.value = "add")} class={BUTTON}>
            {t("trackers.add")}
          </button>
        </div>
        <Moving />
        {trackersFailed.value && (
          <p role="status" class="text-[0.8125rem] text-bad">
            {t("trackers.stale")}
          </p>
        )}
        {shown.length || (hidden.length && showHidden.value) ? (
          <div class="overflow-hidden rounded-xl border border-line bg-surface">
            <table class="w-full table-fixed text-[0.8125rem] tabular-nums max-md:table-auto">
              <thead class="bg-raised text-xs max-md:sr-only">
                <tr class="h-8.5">
                  <Title label="torrent.tracker" mine={key === "host"} up={up} onPress={() => sortBy("host")} class="pl-4 text-left" />
                  {COLUMNS.map((c) => (
                    <Title
                      key={c.key}
                      label={c.label}
                      mine={key === c.key}
                      up={up}
                      onPress={() => sortBy(c.key)}
                      class={`text-right last:pr-4 ${c.class}`}
                    />
                  ))}
                </tr>
              </thead>
              {STANDINGS.map((standing) => {
                const mine = shown.filter((x) => x.standing === standing);
                return (
                  mine.length > 0 && (
                    <tbody key={standing}>
                      <tr class="h-7.5 border-t border-line bg-page/40">
                        <th scope="rowgroup" colSpan={5} class="px-4 text-left font-semibold">
                          <span class={`mr-2 inline-block size-2 rounded-full ${TONE[standing].dot}`} />
                          {t(TONE[standing].label)}
                          <span class="ml-2 font-normal text-muted">{count(mine.length)}</span>
                        </th>
                      </tr>
                      {mine.map((x) => (
                        <Line key={x.host} tracker={x} here={open.value === x.host} onOpen={() => (open.value = x.host)} />
                      ))}
                    </tbody>
                  )
                );
              })}
              {showHidden.value && hidden.length > 0 && (
                <tbody>
                  <tr class="h-7.5 border-t border-line bg-page/40">
                    <th scope="rowgroup" colSpan={5} class="px-4 text-left font-semibold">
                      <span class="flex items-center">
                        {t("trackers.hidden_group")}
                        <span class="ml-2 flex-1 font-normal text-muted">{count(hidden.length)}</span>
                        <button
                          type="button"
                          aria-disabled={busy.value}
                          onClick={() => void run(() => hide(hidden.map((x) => x.host), false))}
                          class="cursor-pointer py-2.5 text-accent hover:underline md:py-0"
                        >
                          {t("trackers.unhide_all")}
                        </button>
                      </span>
                      {failed.value && (
                        <span role="alert" class="block pb-1 text-bad">
                          {t("trackers.not_saved")}
                        </span>
                      )}
                    </th>
                  </tr>
                  {hidden.map((x) => (
                    <Line key={x.host} tracker={x} here={open.value === x.host} onOpen={() => (open.value = x.host)} />
                  ))}
                </tbody>
              )}
            </table>
          </div>
        ) : (
          <p class="rounded-xl border border-line bg-surface px-4 py-12 text-center text-muted">
            {t(all.length ? "trackers.all_hidden" : "trackers.none")}
          </p>
        )}
        <Totals trackers={shown} />
      </div>
      {asking.value === "hide" && <HideDialog trackers={all} onClose={() => (asking.value = null)} />}
      {asking.value === "add" && (
        <AddDialog
          onClose={(host) => {
            asking.value = null;
            if (host) open.value = host;
          }}
        />
      )}
      {opened && <Details key={opened.host} tracker={opened} onClose={close} />}
    </div>
  );
}

function Title(props: { label: Key; mine: boolean; up: boolean; onPress: () => void; class: string }) {
  const Arrow = props.up ? ArrowUp : ArrowDown;
  return (
    <th
      scope="col"
      aria-sort={props.mine ? (props.up ? "ascending" : "descending") : undefined}
      class={`px-2 font-semibold ${props.mine ? "" : "text-muted"} ${props.class}`}
    >
      <button type="button" onClick={props.onPress} class="inline-flex h-11 max-w-full cursor-pointer items-center gap-1 hover:text-text md:h-8">
        <span class="truncate">{t(props.label)}</span>
        {props.mine && <Arrow size={13} class="shrink-0 text-accent" aria-hidden="true" />}
      </button>
    </th>
  );
}

function Line({ tracker, here, onOpen }: { tracker: Tracker; here: boolean; onOpen: () => void }) {
  return (
    <tr
      onClick={onOpen}
      class={`h-13 cursor-pointer border-t border-line md:h-12 ${here ? "bg-accent/20" : "hover:bg-raised/50"}`}
    >
      <td class="px-4 max-md:w-full max-md:max-w-0 max-md:pr-0">
        <button
          type="button"
          data-host={tracker.host}
          aria-current={here || undefined}
          class="-my-1.5 block w-full cursor-pointer truncate py-1.5 text-left text-sm font-semibold max-md:-my-3 max-md:py-3"
        >
          {mask.called(tracker.host, tracker.name)}
        </button>
        <p class="truncate text-xs text-muted" title={told(tracker)}>
          {told(tracker)}
        </p>
      </td>
      {COLUMNS.map((c) => (
        <td key={c.key} class={`px-2 text-right last:pr-4 ${c.key === "upload" ? "" : "max-md:hidden"} ${c.class}`}>
          <span class="inline-flex items-center gap-2 whitespace-nowrap">
            {c.cell(tracker)}
            {c.key === "upload" && <ChevronRight size={16} class="text-muted md:hidden" aria-hidden="true" />}
          </span>
        </td>
      ))}
    </tr>
  );
}

const FEW = 8;
/** What each one was sent since the first day, by role. */
function Totals({ trackers }: { trackers: readonly Tracker[] }) {
  const all = useSignal(false);
  const list = trackers.flatMap(({ uploaded, ...x }) => (uploaded ? [{ ...x, uploaded }] : [])).sort((a, b) => b.uploaded - a.uploaded);
  const most = list[0]?.uploaded;
  if (!most) return null;
  const shown = all.value ? list : list.slice(0, FEW);
  return (
    <section class="rounded-xl border border-line bg-surface px-4 py-3.5 text-[0.8125rem]">
      <div class="flex items-center gap-4 pb-2">
        <h2 class="flex-1 text-base font-semibold">{t("trackers.totals")}</h2>
        {(["hoard", "race"] as const).map((role) => (
          <span key={role} class="flex items-center gap-2 text-xs">
            <span class={`size-2 rounded-full ${role === "race" ? "bg-race" : "bg-hoard"}`} />
            {t(`nav.${role}`)}
          </span>
        ))}
      </div>
      <ul>
        {shown.map((x) => {
          const race = x.figures.reduce((n, f) => n + (roleOf(f.engine) === "race" ? f.cum_uploaded : 0), 0);
          const hoard = x.uploaded - race;
          return (
            <li
              key={x.host}
              title={`${t("nav.hoard")} ${bytes(hoard)}, ${t("nav.race")} ${bytes(race)}`}
              class="flex items-center gap-3 py-1"
            >
              <span class="w-2/5 max-w-60 truncate">{mask.called(x.host, x.name)}</span>
              <svg viewBox="0 0 1000 12" preserveAspectRatio="none" aria-hidden="true" class="h-3 min-w-0 flex-1">
                <rect width={(hoard / most) * 1000} height="12" class="fill-hoard" />
                <rect x={(hoard / most) * 1000} width={(race / most) * 1000} height="12" class="fill-race" />
              </svg>
              <span class="w-20 text-right font-semibold tabular-nums">{bytes(x.uploaded)}</span>
            </li>
          );
        })}
      </ul>
      {list.length > FEW && (
        <button
          type="button"
          aria-expanded={all.value}
          onClick={() => (all.value = !all.value)}
          class="h-11 cursor-pointer font-semibold text-accent hover:underline md:h-8"
        >
          {all.value ? t("race.fewer") : t("panel.show_more", { n: count(list.length - FEW) })}
        </button>
      )}
      <p class="pt-2 text-xs text-muted">{t("trackers.first_only")}</p>
    </section>
  );
}

