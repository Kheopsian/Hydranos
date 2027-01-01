import { useSignal } from "@preact/signals";
import { ArrowDown, ArrowUp } from "lucide-preact";
import type { ComponentChildren } from "preact";
import { useRef } from "preact/hooks";
import type { Role, Torrent } from "../../api/types";
import { bytes, count, decimal, moment, NONE, percent, speed, uptime } from "../../format";
import { type Key, t } from "../../i18n";
import { activity } from "../../state/activity";
import { choose, chosen, type ColumnId, ordered, shifted, USUAL } from "../../state/columns";
import type { SortKey } from "../../state/list";
import { mask } from "../../state/private";
import { engineOf } from "../../state/selection";
import { Dialog, DialogButton } from "../dialog";
import { MarkIcon, tone } from "./mark";

export interface Column {
  label: Key;
  /** Absent where the daemon has no order for it. */
  sort?: SortKey;
  /** A first press sorts names from A, and figures from the largest. */
  ascending?: boolean;
  /** Its width, in rem. The name takes what is left. */
  width?: number;
  /** Its side. */
  class?: string;
  /** Hides it where the screen has no room for it, until someone chooses the columns. */
  room?: string;
  cell: (row: Torrent) => ComponentChildren;
}

const END = "text-right tabular-nums";
export const NAME: Column = {
  label: "torrent.name",
  sort: "name",
  ascending: true,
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
};
/** The links of a torrent that was not looked at yet are not known. */
const links = (row: Torrent, n: number | undefined) => (row.links_checked_at ? count(n) : NONE);
/** A 0 no tracker gave is not a count. An older node may not say who gave it. */
const swarm = (row: Torrent, n: number | undefined) => (row.swarm_counted === false ? NONE : count(n));

const COLUMNS: Readonly<Record<ColumnId, Column>> = {
  size: { label: "torrent.size", sort: "total_size", width: 6, class: END, cell: (row) => bytes(row.total_size) },
  tracker: { label: "torrent.tracker", sort: "tracker_host", ascending: true, width: 10, room: "hidden lg:table-cell", cell: (row) => mask.tracker(row.tracker_host) },
  category: {
    label: "torrent.category",
    sort: "category",
    ascending: true,
    width: 7,
    // The filter panel takes its room between the two widths.
    room: "hidden lg:table-cell wide:hidden full:table-cell",
    cell: (row) => mask.category(row.category),
  },
  tags: { label: "torrent.tags", width: 7, room: "hidden full:table-cell", cell: (row) => row.tags?.map(mask.tag).join(", ") },
  seeds: { label: "torrent.seeds", width: 4.5, class: END, room: "hidden full:table-cell", cell: (row) => swarm(row, row.num_seeds) },
  peers: { label: "torrent.peers", sort: "num_peers", width: 4.5, class: END, room: "hidden full:table-cell", cell: (row) => count(row.num_peers) },
  added: { label: "torrent.added", sort: "added_time", width: 8, class: "tabular-nums", cell: (row) => moment(row.added_time) },
  activity: {
    label: "torrent.activity",
    sort: "upload_rate",
    width: 10,
    class: END,
    cell: (row) => {
      const { mark, text } = activity(row);
      return <span class={`${tone(mark)} ${mark === "idle" ? "" : "font-semibold"}`}>{text}</span>;
    },
  },
  ratio: { label: "torrent.ratio", sort: "ratio", width: 4.5, class: END, cell: (row) => <span class="text-text">{decimal(row.ratio)}</span> },
  progress: { label: "race.progress", sort: "progress", width: 7, class: END, cell: (row) => percent(row.progress) },
  download: { label: "header.download", sort: "download_rate", width: 8, class: END, cell: (row) => speed(row.download_rate) },
  uploaded: { label: "panel.uploaded", sort: "total_upload", width: 7, class: END, cell: (row) => bytes(row.total_upload) },
  downloaded: { label: "panel.downloaded", sort: "total_download", width: 8, class: END, cell: (row) => bytes(row.total_download) },
  completed: { label: "torrent.completed", sort: "completed_time", width: 8, class: "tabular-nums", cell: (row) => moment(row.completed_time ?? 0) },
  seeding_time: { label: "limit.seeding_time_limit", sort: "seeding_time", width: 9, class: END, cell: (row) => (row.seeding_time ? uptime(row.seeding_time) : NONE) },
  swarm_seeds: { label: "torrent.swarm_seeds", width: 9, class: END, cell: (row) => swarm(row, row.swarm_seeds) },
  swarm_leechers: { label: "torrent.swarm_leechers", width: 10, class: END, cell: (row) => swarm(row, row.swarm_leechers) },
  folder: { label: "panel.folder", width: 18, cell: (row) => <span title={mask.folder(row.save_path)}>{mask.folder(row.save_path)}</span> },
  links: { label: "torrent.links", sort: "link_count", width: 8, class: END, cell: (row) => links(row, Math.max(0, (row.link_count ?? 0) - 1)) },
  links_outside: { label: "torrent.links_outside", sort: "external_links", width: 11, class: END, cell: (row) => links(row, row.external_links) },
  engine: { label: "panel.engine", width: 7, cell: (row) => engineOf(row) ?? mask.node(row.agent) },
};

/** The columns after the name. Those someone chose are all there, and the list scrolls sideways for them. */
export function columnsOf(role: Role): { columns: readonly Column[]; least?: string } {
  const ids = chosen(role);
  if (!ids) return { columns: USUAL.map((id) => COLUMNS[id]) };
  const columns = ids.map((id) => ({ ...COLUMNS[id], room: undefined }));
  return { columns, least: `${columns.reduce((sum, c) => sum + (c.width ?? 0), 16)}rem` };
}

export function ColumnsDialog({ role, onClose }: { role: Role; onClose: () => void }) {
  const order = useSignal(ordered(role));
  const shown = useSignal<ReadonlySet<ColumnId>>(new Set(chosen(role) ?? USUAL));
  const list = useRef<HTMLUListElement>(null);
  const wrong = useSignal("");
  /** What is held, which after a refusal is what was there before. */
  const reread = () => {
    order.value = ordered(role);
    shown.value = new Set(chosen(role) ?? USUAL);
  };
  /** Not one at a time: a quick second press must count too. */
  const send = (ids: readonly ColumnId[] | null) =>
    choose(role, ids).then(
      () => void (wrong.value = ""),
      (e: unknown) => {
        wrong.value = e instanceof Error ? e.message : String(e);
        reread();
      },
    );
  const put = (ids: readonly ColumnId[], on: ReadonlySet<ColumnId>) => {
    order.value = [...ids];
    shown.value = on;
    void send(ids.filter((id) => on.has(id)));
  };
  const flip = (id: ColumnId) => {
    const on = new Set(shown.value);
    if (!on.delete(id)) on.add(id);
    put(order.value, on);
  };
  const shift = (id: ColumnId, by: -1 | 1) => {
    put(shifted(order.value, id, by), shown.value);
    // Its row changes place on the page, which takes the focus off it.
    setTimeout(() => list.current?.querySelector<HTMLElement>(`[data-shift="${id} ${by}"]`)?.focus());
  };
  const arrow = (id: ColumnId, by: -1 | 1, name: string, at: number) => {
    const Icon = by < 0 ? ArrowUp : ArrowDown;
    const end = at + by < 0 || at + by >= order.value.length;
    return (
      <button
        type="button"
        data-shift={`${id} ${by}`}
        aria-label={t(by < 0 ? "columns.up" : "columns.down", { name })}
        aria-disabled={end}
        onClick={() => !end && shift(id, by)}
        class="flex size-9 shrink-0 cursor-pointer items-center justify-center rounded-lg text-muted hover:text-text aria-disabled:cursor-default aria-disabled:opacity-30"
      >
        <Icon size={15} aria-hidden="true" />
      </button>
    );
  };
  return (
    <Dialog
      title={t("columns.choose")}
      onClose={onClose}
      footer={
        <>
          <DialogButton
            tone="plain"
            onClick={() => {
              void send(null);
              reread();
            }}
          >
            {t("columns.usual")}
          </DialogButton>
          <DialogButton tone="main" onClick={onClose}>
            {t("common.close")}
          </DialogButton>
        </>
      }
    >
      <p class="pb-3 text-[0.8125rem] text-muted">{t("columns.about")}</p>
      {wrong.value && (
        <p role="alert" class="pb-3 text-[0.8125rem] text-bad wrap-anywhere">
          {t("columns.not_saved", { reason: wrong.value })}
        </p>
      )}
      <ul ref={list} class="text-[0.8125rem]">
        {order.value.map((id, at) => {
          const name = t(COLUMNS[id].label);
          return (
            <li key={id} class="flex items-center border-t border-line first:border-t-0">
              <label class="flex min-h-9 min-w-0 flex-1 cursor-pointer items-center gap-3">
                <input type="checkbox" checked={shown.value.has(id)} onChange={() => flip(id)} class="size-4 shrink-0 accent-accent" />
                <span class={shown.value.has(id) ? "font-semibold" : "text-muted"}>{name}</span>
              </label>
              {arrow(id, -1, name, at)}
              {arrow(id, 1, name, at)}
            </li>
          );
        })}
      </ul>
    </Dialog>
  );
}
