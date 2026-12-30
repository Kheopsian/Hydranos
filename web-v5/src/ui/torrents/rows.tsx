import { useSignal } from "@preact/signals";
import { ArrowDown, ArrowUp } from "lucide-preact";
import type { ComponentChildren } from "preact";
import { useEffect, useLayoutEffect, useRef } from "preact/hooks";
import type { Torrent } from "../../api/types";
import { bytes, count, decimal, moment, percent, speed } from "../../format";
import { type Key, t } from "../../i18n";
import { activity } from "../../state/activity";
import { REACH, type SortKey, type TorrentList } from "../../state/list";
import { full, phone, wide } from "../../state/screen";
import { MarkIcon, tone } from "./mark";

interface Column {
  label: Key;
  /** Absent where the daemon has no order for it. */
  sort?: SortKey;
  /** A first press sorts names from A, and figures from the largest. */
  ascending?: boolean;
  /** Width and side; hidden where the screen has no room for it. */
  class: string;
  cell: (row: Torrent) => ComponentChildren;
}

const END = "text-right tabular-nums";
const COLUMNS: readonly Column[] = [
  {
    label: "torrent.name",
    sort: "name",
    ascending: true,
    class: "",
    cell: (row) => {
      const { mark } = activity(row);
      return (
        <span class="flex items-center gap-2.5">
          <MarkIcon mark={mark} size={14} />
          <span class="min-w-0 truncate text-sm font-semibold text-text" title={row.name}>
            {row.name}
          </span>
        </span>
      );
    },
  },
  {
    label: "torrent.size",
    sort: "total_size",
    class: `w-24 ${END}`,
    cell: (row) => bytes(row.total_size),
  },
  {
    label: "torrent.tracker",
    sort: "tracker_host",
    ascending: true,
    class: "w-40 hidden lg:table-cell",
    cell: (row) => row.tracker_host,
  },
  {
    label: "torrent.category",
    sort: "category",
    ascending: true,
    // The filter panel takes its room between the two widths.
    class: "w-28 hidden lg:table-cell wide:hidden full:table-cell",
    cell: (row) => row.category,
  },
  {
    label: "torrent.tags",
    class: "w-28 hidden full:table-cell",
    cell: (row) => row.tags?.join(", "),
  },
  {
    label: "torrent.seeds",
    class: `w-18 hidden full:table-cell ${END}`,
    cell: (row) => count(row.num_seeds),
  },
  {
    label: "torrent.peers",
    sort: "num_peers",
    class: `w-18 hidden full:table-cell ${END}`,
    cell: (row) => count(row.num_peers),
  },
  {
    label: "torrent.added",
    sort: "added_time",
    class: "w-32 tabular-nums",
    cell: (row) => moment(row.added_time),
  },
  {
    label: "torrent.activity",
    sort: "upload_rate",
    class: `w-40 ${END}`,
    cell: (row) => {
      const { mark, text } = activity(row);
      return <span class={`${tone(mark)} ${mark === "idle" ? "" : "font-semibold"}`}>{text}</span>;
    },
  },
  {
    label: "torrent.ratio",
    sort: "ratio",
    class: `w-18 ${END}`,
    cell: (row) => <span class="text-text">{decimal(row.ratio)}</span>,
  },
];

function Title({ column, list }: { column: Column; list: TorrentList }) {
  const { key, ascending } = list.sort.value;
  const mine = column.sort !== undefined && column.sort === key;
  const Arrow = ascending ? ArrowUp : ArrowDown;
  const press = () => {
    if (column.sort)
      list.sortBy({ key: column.sort, ascending: mine ? !ascending : (column.ascending ?? false) });
  };
  return (
    <th
      scope="col"
      aria-sort={mine ? (ascending ? "ascending" : "descending") : undefined}
      class={`sticky top-0 z-10 h-8 bg-raised px-2 text-left text-xs font-semibold first:pl-4 last:pr-4 wide:h-9 ${mine ? "text-text" : "text-muted"} ${column.class}`}
    >
      {column.sort ? (
        <button
          type="button"
          onClick={press}
          class="inline-flex max-w-full cursor-pointer items-center gap-1 hover:text-text"
        >
          <span class="truncate">{t(column.label)}</span>
          {mine && <Arrow size={13} class="shrink-0 text-accent" aria-hidden="true" />}
        </button>
      ) : (
        t(column.label)
      )}
    </th>
  );
}

function PhoneRow({ row }: { row: Torrent }) {
  const { mark, text } = activity(row);
  const size = bytes(row.total_size);
  const fault = mark === "dead" || mark === "error";
  return (
    <>
      <MarkIcon mark={mark} size={16} />
      <div class="min-w-0 flex-1">
        <p class="truncate font-semibold">{row.name}</p>
        <p class={`truncate text-xs ${fault ? "text-bad" : "text-muted"}`}>
          {fault
            ? `${text}, ${size}`
            : mark === "down"
              ? t("torrent.done_of", { percent: percent(row.progress), size })
              : t("torrent.size_ratio", { size, ratio: decimal(row.ratio) })}
        </p>
      </div>
      {!fault && mark !== "idle" && (mark !== "down" || row.download_rate > 0) && (
        <span class={`shrink-0 text-[0.8125rem] font-semibold tabular-nums ${tone(mark)}`}>
          {mark === "down" ? speed(row.download_rate) : text}
        </span>
      )}
    </>
  );
}

/** Rows drawn above and below the screen, so a scroll does not show a gap. */
const MARGIN = 10;
const px = (n: number) => `${n}px`;
const rowHeight = () => (phone.value ? 56 : full.value ? 40 : wide.value ? 38 : 34);

/**
 * The rows of a list. Only those on screen exist: two spacers stand for the
 * others, so the scrollbar is right without a million elements.
 */
export function TorrentRows(props: { list: TorrentList; label: string; empty: ComponentChildren }) {
  const { list } = props;
  const box = useRef<HTMLDivElement>(null);
  const top = useSignal(0);
  const height = useSignal(0);
  const each = rowHeight();
  const known = list.filtered.value;
  const length = Math.min(known ?? 0, REACH);
  const first = Math.min(Math.max(0, Math.floor(top.value / each) - MARGIN), length);
  const last = Math.min(Math.ceil((top.value + height.value) / each) + MARGIN, length);

  useLayoutEffect(() => {
    const node = box.current;
    if (!node) return;
    const measure = () => (height.value = node.clientHeight);
    const watcher = new ResizeObserver(measure);
    watcher.observe(node);
    measure();
    // A new box starts at its top, whatever the previous one had scrolled to.
    top.value = node.scrollTop;
    return () => watcher.disconnect();
  }, [known === null || known === 0]);

  useEffect(() => {
    if (last > first) list.show(first, last);
  }, [first, last]);

  // Rows change height with the screen: stay on the same ones.
  const was = useRef(each);
  useLayoutEffect(() => {
    if (box.current) box.current.scrollTop *= each / was.current;
    was.current = each;
  }, [each]);

  // Another order or other filters start from the top.
  const { key, ascending } = list.sort.value;
  useLayoutEffect(() => box.current?.scrollTo(0, 0), [key, ascending, list.filters.value]);

  if (known === null) return list.failed.value ? <Unread list={list} /> : <Loading />;
  if (known === 0) return <div class={`py-20 text-center text-muted ${list.stale.value ? "opacity-50" : ""}`}>{props.empty}</div>;

  const shown = Array.from({ length: last - first }, (_, i) => {
    const place = first + i;
    return { place, row: list.rows.value[place - list.offset.value] };
  });
  const above = first * each;
  const below = (length - last) * each;
  const dim = list.stale.value ? "opacity-50" : "";
  return (
    <>
      <div
        ref={box}
        tabIndex={0}
        role="region"
        aria-label={props.label}
        aria-busy={list.stale.value}
        onScroll={(e) => (top.value = e.currentTarget.scrollTop)}
        class="min-h-0 overflow-y-auto rounded-xl border border-line bg-surface"
      >
        {phone.value ? (
          <ul class={dim}>
            <li aria-hidden="true" style={{ height: px(above) }} />
            {shown.map(({ place, row }) => (
              <li
                key={place}
                aria-setsize={length}
                aria-posinset={place + 1}
                style={{ height: px(each) }}
                class={`flex items-center gap-3 px-3.5 ${place ? "border-t border-line" : ""}`}
              >
                {row && <PhoneRow row={row} />}
              </li>
            ))}
            <li aria-hidden="true" style={{ height: px(below) }} />
          </ul>
        ) : (
          <table
            aria-rowcount={length + 1}
            class="w-full table-fixed border-separate border-spacing-0"
          >
            <thead>
              <tr aria-rowindex={1}>
                {COLUMNS.map((c) => (
                  <Title key={c.label} column={c} list={list} />
                ))}
              </tr>
            </thead>
            <tbody class={`text-[0.8125rem] text-muted ${dim}`}>
              <tr aria-hidden="true" style={{ height: px(above) }} />
              {shown.map(({ place, row }) => (
                <tr key={place} aria-rowindex={place + 2} style={{ height: px(each) }}>
                  {COLUMNS.map((c) => (
                    <td
                      key={c.label}
                      class={`truncate border-t border-line px-2 py-0 first:pl-4 last:pr-4 ${c.class}`}
                    >
                      {row && c.cell(row)}
                    </td>
                  ))}
                </tr>
              ))}
              <tr aria-hidden="true" style={{ height: px(below) }} />
            </tbody>
          </table>
        )}
      </div>
      {/* Always there, or a screen reader would not say what appears in it. */}
      <p class="text-xs text-muted empty:-mt-3" role="status">
        {list.failed.value
          ? t("hoard.not_fresh")
          : known > REACH && t("hoard.reach", { n: count(REACH) })}
      </p>
    </>
  );
}

function Loading() {
  return (
    <div
      aria-busy="true"
      class="min-h-60 flex-1 animate-pulse rounded-xl border border-line bg-surface"
    />
  );
}

function Unread({ list }: { list: TorrentList }) {
  return (
    <div class="flex flex-col items-center gap-3 py-20 text-center">
      <p class="text-muted">{t("hoard.error")}</p>
      <button
        type="button"
        onClick={list.retry}
        class="cursor-pointer font-semibold text-accent hover:underline"
      >
        {t("common.retry")}
      </button>
    </div>
  );
}
