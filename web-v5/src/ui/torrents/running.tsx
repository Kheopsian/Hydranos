import { useSignal } from "@preact/signals";
import { useId } from "preact/hooks";
import type { Torrent } from "../../api/types";
import { count, lap, NONE, percent, speed } from "../../format";
import { t } from "../../i18n";
import type { TorrentList } from "../../state/list";
import { mask } from "../../state/private";
import { opened, openTorrent } from "../../state/route";
import { phone } from "../../state/screen";
import { secondsLeft, underWay } from "../../state/running";
import { useListAfter } from "./focus";

/** Shown at first. The list under them needs the rest of a phone. */
const FEW = { phone: 2, other: 5 };

/** The races still downloading, over the list of all. */
export function Running({ list }: { list: TorrentList }) {
  const id = useId();
  const all = useSignal(false);
  const rows = underWay(list.rows.value);
  if (!rows.length) return null;
  const few = phone.value ? FEW.phone : FEW.other;
  const shown = all.value ? rows : rows.slice(0, few);
  const known = list.filtered.value ?? 0;
  // One that just ended is still counted, until the next read.
  const total = known > list.rows.value.length ? known : rows.length;
  return (
    <section
      aria-labelledby={id}
      class="max-h-1/2 shrink-0 overflow-y-auto rounded-xl border border-line bg-surface text-[0.8125rem]"
    >
      <table class="w-full table-fixed tabular-nums">
        <thead class="text-xs text-muted">
          <tr>
            <th scope="col" class="px-3.5 py-1.5 text-left font-normal">
              <span id={id} class="text-[0.8125rem] font-semibold text-race">
                {t("race.now")}
              </span>{" "}
              {count(total)}
            </th>
            <th scope="col" class="w-34 px-2 text-left font-normal max-md:w-16">
              {t("race.progress")}
            </th>
            <th scope="col" class="w-28 px-2 text-right font-normal max-md:hidden">
              {t("race.download")}
            </th>
            <th scope="col" class="w-24 pr-3.5 pl-2 text-right font-normal">
              {t("race.left")}
            </th>
          </tr>
        </thead>
        <tbody>
          {shown.map((row) => (
            <Line key={`${row.agent} ${row.info_hash}`} row={row} />
          ))}
        </tbody>
      </table>
      {rows.length > few && (
        <Fold open={all.value} more={rows.length - few} onPress={() => (all.value = !all.value)} />
      )}
      {all.value && total > rows.length && (
        <p class="px-3.5 pb-2 text-muted">{t("add.more_files", { n: count(total - rows.length) })}</p>
      )}
    </section>
  );
}

function Fold({ open, more, onPress }: { open: boolean; more: number; onPress: () => void }) {
  useListAfter();
  return (
    <button
      type="button"
      aria-expanded={open}
      onClick={onPress}
      class="h-11 cursor-pointer px-3.5 font-semibold text-accent hover:underline md:h-8"
    >
      {open ? t("race.fewer") : t("panel.show_more", { n: count(more) })}
    </button>
  );
}

function Line({ row }: { row: Torrent }) {
  useListAfter();
  const at = { hash: row.info_hash, agent: row.agent };
  const here = opened.value?.hash === at.hash && opened.value.agent === at.agent;
  const left = secondsLeft(row);
  return (
    <tr
      onClick={() => openTorrent(at)}
      class={`h-11 cursor-pointer border-t border-line md:h-8.5 ${here ? "bg-raised" : "hover:bg-raised/60"}`}
    >
      <td class="px-3.5">
        <button type="button" aria-current={here || undefined} title={mask.name(row.name)} class="block w-full cursor-pointer truncate text-left font-semibold">
          {mask.name(row.name)}
        </button>
      </td>
      <td class="px-2">
        <span class="flex items-center gap-2">
          <svg viewBox="0 0 100 6" preserveAspectRatio="none" aria-hidden="true" class="h-1.5 w-14 rounded-full bg-raised max-md:hidden">
            <rect width={row.progress * 100} height="6" class="fill-race" />
          </svg>
          {percent(row.progress)}
        </span>
      </td>
      <td class="px-2 text-right font-semibold text-accent max-md:hidden">{speed(row.download_rate)}</td>
      <td class="pr-3.5 pl-2 text-right">{left === null ? NONE : lap(left)}</td>
    </tr>
  );
}
