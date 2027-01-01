import { useSignal } from "@preact/signals";
import { ArrowDown, ArrowUp } from "lucide-preact";
import type { ComponentChildren } from "preact";
import { useEffect, useId, useLayoutEffect, useRef } from "preact/hooks";
import type { Torrent } from "../../api/types";
import { bytes, count, decimal, moment, percent, speed } from "../../format";
import { type Key, t } from "../../i18n";
import { activity } from "../../state/activity";
import type { Place } from "../../state/detail";
import { mask } from "../../state/private";
import { countOf, has, type TorrentPicks } from "../../state/selection";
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
          <span class="min-w-0 truncate text-sm font-semibold text-text" title={mask.name(row.name)}>
            {mask.name(row.name)}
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
    cell: (row) => mask.tracker(row.tracker_host),
  },
  {
    label: "torrent.category",
    sort: "category",
    ascending: true,
    // The filter panel takes its room between the two widths.
    class: "w-28 hidden lg:table-cell wide:hidden full:table-cell",
    cell: (row) => mask.category(row.category),
  },
  {
    label: "torrent.tags",
    class: "w-28 hidden full:table-cell",
    cell: (row) => row.tags?.map(mask.tag).join(", "),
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
          class="inline-flex h-8 max-w-full cursor-pointer items-center gap-1 hover:text-text wide:h-9"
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
        <p class="truncate font-semibold">{mask.name(row.name)}</p>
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
export function TorrentRows(props: {
  picks: TorrentPicks;
  /** On a phone, each row is a box to tick. */
  picking: boolean;
  label: string;
  empty: ComponentChildren;
  /** A right-click on what is selected, or the key for it. */
  onMenu: (at: { x: number; y: number }) => void;
  /** The key to remove what is selected. */
  onRemove: () => void;
  onOpen: (torrent: Place) => void;
  /** A press on one row, which can be the one selected already. */
  onPress: (torrent: Place) => void;
  onEscape: () => void;
}) {
  const { picks } = props;
  const { list } = picks;
  const id = useId();
  const box = useRef<HTMLDivElement>(null);
  /** Some text was marked before the last press. */
  const marked = useRef(false);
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

  const escape = useRef(props.onEscape);
  escape.current = props.onEscape;
  // Wherever the focus is on the page, but in a field or a question.
  useEffect(() => {
    const keys = (e: KeyboardEvent) => {
      if (e.defaultPrevented || (e.target as Element).closest("input:not([type=checkbox]), select, textarea, dialog, [data-panel]"))
        return;
      if (e.key === "Escape") escape.current();
      else if (e.key.toLowerCase() === "a" && (e.ctrlKey || e.metaKey) && !e.altKey && !phone.value) {
        e.preventDefault();
        picks.all();
      }
    };
    document.addEventListener("keydown", keys);
    return () => document.removeEventListener("keydown", keys);
  }, [picks]);

  if (known === null) return list.failed.value ? <Unread list={list} /> : <Loading />;
  if (known === 0) return <div class={`py-20 text-center text-muted ${list.stale.value ? "opacity-50" : ""}`}>{props.empty}</div>;

  const placeOf = (row: Torrent): Place => ({ hash: row.info_hash, agent: row.agent });
  const open = (row: Torrent) => props.onOpen(placeOf(row));
  const chosen = picks.now.value;
  const cursor = picks.cursor.value;
  const press = (e: MouseEvent, place: number, row: Torrent) => {
    // The user marks some text to copy it.
    if (!e.shiftKey && getSelection()?.type === "Range") return;
    (e.currentTarget as Element).closest("table")?.focus({ preventScroll: true });
    if (e.shiftKey) void picks.to(place);
    else if (e.ctrlKey || e.metaKey) picks.flip(place, row);
    else {
      picks.only(place, row);
      props.onPress(placeOf(row));
    }
  };
  /** Take the row in when it is not selected. False when there is nothing to act on. */
  const pickFor = (place: number | null) => {
    const row = place === null ? undefined : list.rows.value[place - list.offset.value];
    if (place !== null && row && !has(picks.now.value, row)) picks.only(place, row);
    const now = picks.now.value;
    return countOf(now) > 0 && (!row || has(now, row));
  };
  const menu = (e: MouseEvent) => {
    const line = (e.target as Element).closest<HTMLElement>("tr[id]");
    // The user marked some text to copy it.
    if (!line || (marked.current && getSelection()?.containsNode(e.target as Node, true))) return;
    // On a Mac, the press itself marks a word.
    if (!marked.current) getSelection()?.removeAllRanges();
    e.preventDefault();
    if (pickFor(Number(line.id.slice(id.length + 1)))) props.onMenu({ x: e.clientX, y: e.clientY });
  };
  /** For what is selected, else the row the keyboard is on. Under that row, or at the top of the list. */
  const menuByKey = () => {
    if (countOf(picks.now.value) === 0 && !pickFor(cursor)) return;
    const node = box.current?.getBoundingClientRect();
    const line = cursor === null ? null : document.getElementById(`${id}-${cursor}`)?.getBoundingClientRect();
    if (!node) return;
    const y = line ? line.bottom : node.top + each;
    props.onMenu({ x: node.left + 32, y: Math.min(Math.max(y, node.top + each), node.bottom) });
  };
  /** Bring a row between the titles and the bottom edge. */
  const reveal = (place: number) => {
    const node = box.current;
    const head = node?.querySelector("thead")?.offsetHeight ?? 0;
    if (!node) return;
    if (place * each < node.scrollTop) node.scrollTop = place * each;
    else if ((place + 1) * each + head > node.scrollTop + node.clientHeight)
      node.scrollTop = (place + 1) * each + head - node.clientHeight;
  };
  const keys = (e: KeyboardEvent) => {
    // The titles are buttons of their own.
    if (e.target !== e.currentTarget || !length) return;
    if (e.ctrlKey || e.metaKey || e.altKey) return;
    if (e.key === " ") {
      e.preventDefault();
      picks.flipCursor();
      return;
    }
    if (e.key === "ContextMenu" || (e.key === "F10" && e.shiftKey)) {
      e.preventDefault();
      menuByKey();
      return;
    }
    if (e.key === "Enter") {
      const row = cursor === null ? undefined : list.rows.value[cursor - list.offset.value];
      if (cursor === null || !row) return;
      picks.only(cursor, row);
      open(row);
      return;
    }
    if (e.key === "Delete") {
      if (countOf(picks.now.value) > 0 || pickFor(cursor)) props.onRemove();
      return;
    }
    const now = cursor ?? -1;
    const page = Math.max(1, Math.floor(height.value / each) - 2);
    const goal: Record<string, number> = {
      ArrowDown: now + 1,
      ArrowUp: now - 1,
      PageDown: now + page,
      PageUp: now - page,
      Home: 0,
      End: length - 1,
    };
    const next = goal[e.key];
    if (next === undefined) return;
    e.preventDefault();
    const place = Math.min(Math.max(0, next), length - 1);
    if (e.shiftKey) void picks.to(place);
    else picks.move(place);
    reveal(place);
  };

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
        aria-busy={list.stale.value}
        onScroll={(e) => (top.value = e.currentTarget.scrollTop)}
        class="min-h-0 overflow-y-auto rounded-xl [@media(height<50rem)]:min-h-48 border border-line bg-surface has-[table:focus-visible]:outline-2 has-[table:focus-visible]:outline-accent"
      >
        {phone.value ? (
          <ul data-list tabIndex={-1} class={`outline-none ${dim}`} aria-label={props.label}>
            <li aria-hidden="true" style={{ height: px(above) }} />
            {shown.map(({ place, row }) => (
              <li
                key={place}
                aria-setsize={length}
                aria-posinset={place + 1}
                style={{ height: px(each) }}
                class={`${place ? "border-t border-line" : ""} ${row && has(chosen, row) ? "bg-accent/20" : ""}`}
              >
                {row &&
                  (props.picking ? (
                    <label class="flex h-full cursor-pointer items-center gap-3 px-3.5">
                      <input
                        type="checkbox"
                        checked={has(chosen, row)}
                        disabled={list.stale.value}
                        onChange={() => picks.flip(place, row)}
                        class="size-5 shrink-0 accent-accent"
                      />
                      <PhoneRow row={row} />
                    </label>
                  ) : (
                    <button
                      type="button"
                      onClick={() => open(row)}
                      class="flex h-full w-full cursor-pointer items-center gap-3 px-3.5 text-left"
                    >
                      <PhoneRow row={row} />
                    </button>
                  ))}
              </li>
            ))}
            <li aria-hidden="true" style={{ height: px(below) }} />
          </ul>
        ) : (
          <table
            data-list
            role="grid"
            tabIndex={0}
            aria-label={props.label}
            aria-multiselectable="true"
            aria-activedescendant={cursor === null ? undefined : `${id}-${cursor}`}
            aria-rowcount={length + 1}
            onKeyDown={keys}
            onContextMenu={menu}
            class="w-full outline-none table-fixed border-separate border-spacing-0"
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
                <tr
                  key={place}
                  id={`${id}-${place}`}
                  aria-rowindex={place + 2}
                  aria-selected={row !== undefined && has(chosen, row)}
                  style={{ height: px(each) }}
                  onMouseDown={(e) => {
                    marked.current = getSelection()?.type === "Range";
                    // Shift would select the text in between.
                    if (e.shiftKey) e.preventDefault();
                  }}
                  onClick={(e) => row && press(e, place, row)}
                  onDblClick={(e) => {
                    if (!row || e.shiftKey || e.ctrlKey || e.metaKey) return;
                    // The second press marks a word.
                    getSelection()?.removeAllRanges();
                    open(row);
                  }}
                  class={`cursor-default ${row && has(chosen, row) ? "bg-accent/20" : "hover:bg-raised/50"} ${place === cursor ? "in-focus-visible:outline-2 in-focus-visible:-outline-offset-2 in-focus-visible:outline-accent" : ""}`}
                >
                  {COLUMNS.map((c) => (
                    <td
                      key={c.label}
                      class={`truncate border-t border-line px-2 py-0 first:pl-4 last:pr-4 ${row && has(chosen, row) ? "first:shadow-[inset_4px_0_var(--color-accent)]" : ""} ${c.class}`}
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
          ? t("torrents.not_fresh")
          : known > REACH && t("torrents.reach", { n: count(REACH) })}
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
      <p class="text-muted">{t("torrents.error")}</p>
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
