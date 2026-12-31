import { useSignal } from "@preact/signals";
import { TriangleAlert } from "lucide-preact";
import { useEffect, useRef } from "preact/hooks";
import { bytes, count, percent } from "../../format";
import { t } from "../../i18n";
import { type Drain, drains, drainsFailed, every, held, type RaceDisk, readDrains } from "../../state/drain";
import { mask } from "../../state/private";
import { DrainDialog } from "./dialog";

const LOOK_MS = 10_000;

/** Its use, with where a drain starts and stops. */
export function Gauge({ disk, class: size }: { disk: RaceDisk; class: string }) {
  const over = disk.alloc_pct >= disk.high_watermark;
  return (
    <svg viewBox="0 0 100 6" preserveAspectRatio="none" aria-hidden="true" class={`h-1.5 rounded-full bg-raised ${size}`}>
      <rect width={Math.min(100, disk.used_pct)} height="6" class={over ? "fill-warn" : "fill-race"} />
      {disk.enabled &&
        [disk.low_watermark, disk.high_watermark].map((at) => (
          <path key={at} d={`M${at},0V6`} class="stroke-text stroke-2" vector-effect="non-scaling-stroke" />
        ))}
    </svg>
  );
}

/** What the last drain could not clear, in words. */
export function heldWords({ stuck, unfinished }: Pick<Drain, "stuck" | "unfinished">): string[] {
  return [
    ...(stuck ? [t("drain.stuck", { count: stuck, n: count(stuck) })] : []),
    ...(unfinished ? [t("drain.unfinished", { count: unfinished, n: count(unfinished) })] : []),
  ];
}

/** The disks of the race engines, over their list. */
export function RaceDisks() {
  useEffect(() => every(readDrains, LOOK_MS), []);
  const editing = useSignal<string | null>(null);
  const disks = drains.value?.volumes ?? [];
  const found = disks.find((d) => d.id === editing.value);
  // It leaves the list with its last race torrent: its window stays, and says so.
  const last = useRef(found);
  if (found) last.current = found;
  const edited = editing.value === null ? undefined : last.current;
  return (
    <>
      {drainsFailed.value && <p class="shrink-0 text-[0.8125rem] text-muted">{t("drain.unread")}</p>}
      <ul class="max-h-[30dvh] shrink-0 overflow-y-auto rounded-xl border border-line bg-surface text-[0.8125rem] empty:hidden">
        {disks.map((disk) => {
          const jam = held.value.get(disk.id);
          return (
            <li key={disk.id} class="flex flex-wrap items-center gap-x-3 border-t border-line px-3.5 py-1 first:border-t-0">
              <span class="max-w-full truncate text-sm font-semibold">{mask.folder(disk.id)}</span>
              <Gauge disk={disk} class="w-37.5 max-md:order-last max-md:mb-2 max-md:w-full" />
              <span class="font-semibold tabular-nums">{percent(disk.used_pct / 100)}</span>
              <span class="text-muted tabular-nums">{t("drain.free", { size: bytes(disk.free) })}</span>
              {jam && (
                <span class="flex items-center gap-1.5 text-warn max-md:order-1 max-md:mb-1 max-md:w-full" title={heldWords(jam).join(" ")}>
                  <TriangleAlert size={14} aria-hidden="true" />
                  {t("drain.held", { count: jam.stuck + jam.unfinished, n: count(jam.stuck + jam.unfinished) })}
                </span>
              )}
              <span class="ml-auto text-muted max-md:hidden">
                {disk.enabled ? t("drain.at", { n: percent(disk.high_watermark / 100, 0) }) : t("drain.off")}
              </span>
              <button
                type="button"
                aria-label={t("drain.edit_of", { disk: mask.folder(disk.id) })}
                onClick={() => (editing.value = disk.id)}
                class="h-11 cursor-pointer font-semibold text-accent hover:underline max-md:ml-auto md:h-8"
              >
                {t("drain.edit")}
              </button>
            </li>
          );
        })}
      </ul>
      {edited && (
        <DrainDialog
          key={edited.id}
          disk={edited}
          gone={!found}
          // Its answer may come once another one is open.
          onClose={() => editing.value === edited.id && (editing.value = null)}
        />
      )}
    </>
  );
}
