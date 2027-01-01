import { useSignal } from "@preact/signals";
import { ShieldCheck } from "lucide-preact";
import type { ComponentChildren } from "preact";
import type { Detail, Peer, Torrent, TorrentFile, TrackerState } from "../../../api/types";
import { bytes, count, decimal, moment, NONE, percent, speed, uptime } from "../../../format";
import { type Key, t } from "../../../i18n";
import { announces, atLeastOne, hostOf, narrower } from "../../../state/detail";
import type { FileList } from "../../../state/files";
import { isPrivate, mask } from "../../../state/private";
import { engineOf } from "../../../state/selection";
import { FileChoice } from "../../file-choice";

/** A name on the left, what it is on the right. */
export function Line(props: { label: string; children: ComponentChildren; tone?: string }) {
  return (
    <div class="flex items-baseline justify-between gap-4 py-1.75">
      <dt class="max-w-3/5 shrink-0 wrap-anywhere text-muted">{props.label}</dt>
      <dd class={`min-w-0 text-right font-semibold wrap-anywhere tabular-nums ${props.tone ?? ""}`}>
        {props.children}
      </dd>
    </div>
  );
}

export const Note = ({ children }: { children: ComponentChildren }) => <p class="py-2 text-muted">{children}</p>;

/** Drawn at once when asked for the rest. */
const MORE = 200;
function Some<T>(props: { items: readonly T[]; first: number; children: (item: T) => ComponentChildren }) {
  const more = useSignal(0);
  const shown = props.first + more.value;
  const left = props.items.length - shown;
  return (
    <>
      <ul>{props.items.slice(0, shown).map(props.children)}</ul>
      {left > 0 && (
        <button
          type="button"
          onClick={() => (more.value += MORE)}
          class="h-11 cursor-pointer self-start font-semibold text-accent hover:underline md:h-8"
        >
          {t("panel.show_more", { n: count(Math.min(left, MORE)) })}
        </button>
      )}
    </>
  );
}

export function Where({ row, detail }: { row: Torrent; detail: Detail | null }) {
  return (
    <dl>
      <Line label={t("panel.folder")}>{mask.folder(row.save_path) || NONE}</Line>
      {detail?.isolated_from && (
        <>
          <Line label={t("panel.asked_folder")}>{mask.folder(detail.isolated_from)}</Line>
          <p class="pb-1.75 text-xs text-muted">{t("panel.asked_folder_hint")}</p>
        </>
      )}
      <Line label={t("torrent.category")}>{mask.category(row.category) || t("filter.no_category")}</Line>
      <Line label={t("torrent.tags")}>{row.tags?.map(mask.tag).join(", ") || t("filter.no_tag")}</Line>
      <Line label={t("panel.engine")}>{engineOf(row) ?? mask.node(row.agent)}</Line>
    </dl>
  );
}

interface Announced {
  trackers: readonly TrackerState[];
  stopped: boolean;
}

export function TrackerLines({ trackers, stopped }: Announced) {
  if (!trackers.length) return null;
  const { bad, text } = announces(trackers, stopped);
  return (
    <dl>
      <Line label={t("panel.trackers")}>{[...new Set(trackers.map((x) => mask.tracker(hostOf(x.url))))].join(", ")}</Line>
      <Line label={t("tracker.announces")} tone={bad ? "text-bad" : ""}>
        {text}
      </Line>
    </dl>
  );
}

export function Trackers({ trackers, stopped, edit }: Announced & { edit: () => void }) {
  const button = (
    <button
      type="button"
      onClick={edit}
      class="mt-1 cursor-pointer self-start font-semibold text-accent hover:underline max-md:h-11"
    >
      {t("tracker.edit")}
    </button>
  );
  if (!trackers.length)
    return (
      <>
        <Note>{t("panel.no_trackers")}</Note>
        {button}
      </>
    );
  const { bad, text, message, last } = announces(trackers, stopped);
  return (
    <>
      <ul class="py-1">
        {trackers.map((tracker, i) => (
          <li key={i} class="py-0.75 wrap-anywhere">
            {mask.tracker(hostOf(tracker.url))}
          </li>
        ))}
      </ul>
      <p class={`font-semibold ${bad ? "text-bad" : ""}`}>{text}</p>
      {message && <p class="wrap-anywhere">{mask.text(message)}</p>}
      {last >= 0 && <p class="text-xs text-muted">{t("tracker.last", { time: atLeastOne(last) })}</p>}
      {trackers.length > 1 && <p class="text-xs text-muted">{t("tracker.shared")}</p>}
      {button}
    </>
  );
}

const FLAGS: Record<string, Key> = {
  i: "peer.flag_i",
  U: "peer.flag_U",
  E: "peer.flag_E",
  F: "peer.flag_F",
  S: "peer.flag_S",
  d: "peer.flag_d",
  D: "peer.flag_D",
};
const meaning = (flags: string) =>
  [...flags]
    .map((f) => FLAGS[f] && `${f}: ${t(FLAGS[f])}`)
    .filter(Boolean)
    .join("\n");

export function Peers({ peers, first }: { peers: readonly Peer[]; first: number }) {
  if (!peers.length) return <Note>{t("panel.no_peers")}</Note>;
  const name = (p: Peer, ip = p.ip) => `${ip.includes(":") ? `[${ip}]` : ip}:${p.port}`;
  // The fastest first; those that send nothing keep their place.
  const sorted = [...peers].sort(
    (a, b) => b.ul_rate + b.dl_rate - (a.ul_rate + a.dl_rate) || name(a).localeCompare(name(b)),
  );
  return (
    <Some items={sorted} first={first}>
      {(p) => (
        <li key={name(p)} class="flex items-center justify-between gap-4 py-1.25">
          <div class="min-w-0">
            <p class="truncate">{name(p, mask.address(p.ip))}</p>
            <p class="truncate text-xs text-muted">
              {p.client && `${p.client}, `}
              {p.progress >= 1 ? t("peer.seed") : percent(p.progress)}
              {p.flags && (
                <span class="pl-2" title={meaning(p.flags)}>
                  <span class="sr-only">{t("peer.flags")} </span>
                  {p.flags}
                </span>
              )}
            </p>
            {(p.total_upload > 0 || p.total_download > 0) && (
              <p class="truncate text-xs text-muted tabular-nums">
                {t("peer.totals", { up: bytes(p.total_upload), down: bytes(p.total_download) })}
              </p>
            )}
          </div>
          <div class="shrink-0 text-right font-semibold tabular-nums">
            {(p.ul_rate > 0 || !p.dl_rate) && <p class={p.ul_rate ? "text-good" : "text-muted"}>{speed(p.ul_rate)}</p>}
            {p.dl_rate > 0 && <p class="text-accent">{speed(p.dl_rate)}</p>}
          </div>
        </li>
      )}
    </Some>
  );
}

const PRIORITIES: readonly [number, Key][] = [
  [1, "file.normal"],
  [6, "file.high"],
  [7, "file.highest"],
];

/** `downloads`: it fetches what is missing, so an order makes sense. `chooses`: it can leave files out. */
export function Files(props: { list: FileList; downloads: boolean; chooses: boolean; first?: number; match: () => void }) {
  const { list, downloads } = props;
  const now = list.read.value;
  const said = list.said.value;
  if (!now)
    return list.failed.value ? (
      <Note>{t("panel.files_unread")}</Note>
    ) : (
      <div aria-busy="true" class="my-2 h-16 animate-pulse rounded-md bg-raised" />
    );
  if (!now.files.length) return <Note>{t("panel.no_files")}</Note>;
  const whole = (f: TorrentFile) => f.done === null || f.done >= f.size;
  // What is missing is what the list is opened for. Then by name, as the seasons of a show go.
  const sorted = [...now.files].sort((a, b) => Number(whole(a)) - Number(whole(b)) || a.path.localeCompare(b.path, undefined, { numeric: true }));
  const out = new Set(now.files.filter((f) => !f.priority && !whole(f)).map((f) => f.index));
  const toCome = (some: readonly TorrentFile[]) => some.reduce((sum, f) => sum + (whole(f) || f.checking ? 0 : f.size - (f.done ?? 0)), 0);
  const missing = toCome(now.files.filter((f) => !out.has(f.index)));
  const skipped = toCome(now.files.filter((f) => out.has(f.index)));
  const orders = downloads && !now.complete;
  return (
    <>
      {(missing > 0 || skipped > 0) && (
        <div class="flex flex-wrap items-center justify-between gap-x-3 pt-1.5">
          <p class="text-muted">
            {[missing > 0 && t("panel.missing", { size: bytes(missing) }), skipped > 0 && t("panel.left_out", { size: bytes(skipped) })]
              .filter(Boolean)
              .join(", ")}
          </p>
          {missing > 0 && (
            <button type="button" onClick={props.match} class="h-11 cursor-pointer font-semibold text-accent hover:underline md:h-7">
              {t("match.open")}
            </button>
          )}
        </div>
      )}
      <FileChoice
        files={sorted}
        out={out}
        first={props.first}
        fixed={whole}
        change={orders && props.chooses && now.files.length > 1 ? (some, on) => void list.setPriority(some.map((f) => f.index), on ? 1 : 0) : undefined}
        about={(f) =>
          f.checking && f.done !== null
            ? t("torrent.checking_at", { percent: percent(f.size ? f.done / f.size : 1) })
            : whole(f)
              ? bytes(f.size)
              : out.has(f.index)
                ? t("file.left_out", { size: bytes(f.size) })
                : t("torrent.done_of", { percent: percent((f.done ?? 0) / f.size), size: bytes(f.size) })
        }
        actions={(f) => (
          <>
            {orders && !whole(f) && !out.has(f.index) && (
              <select
                aria-label={t("file.priority", { name: mask.file(f.path) })}
                title={t("file.order_hint")}
                value={f.priority}
                onChange={(e) => void list.setPriority([f.index], Number(e.currentTarget.value))}
                class="h-11 shrink-0 rounded-md border border-line-strong bg-surface px-1.5 md:h-8"
              >
                {PRIORITIES.map(([value, label]) => (
                  <option key={value} value={value}>
                    {t(label)}
                  </option>
                ))}
              </select>
            )}
            {f.size > 0 && (
              <button
                type="button"
                aria-label={t("file.recheck", { name: mask.file(f.path) })}
                title={t("file.recheck", { name: mask.file(f.path) })}
                // Not disabled, or it would lose the focus.
                aria-disabled={f.checking}
                onClick={() => !f.checking && void list.recheck(f.index)}
                class="flex size-11 shrink-0 cursor-pointer items-center justify-center rounded-md text-muted hover:bg-raised hover:text-text aria-disabled:cursor-default aria-disabled:opacity-60 md:size-8"
              >
                <ShieldCheck size={15} aria-hidden="true" />
              </button>
            )}
          </>
        )}
      />
      {skipped > 0 && <p class="pt-1 text-xs text-muted">{t("file.shared_hint")} {t("file.private")}</p>}
      <p role="status" class="wrap-anywhere text-muted">
        {said && ("whole" in said ? t("file.whole") : t("file.refused", { error: said.error }))}
      </p>
    </>
  );
}

const ACTIONS = {
  stop: "panel.then_stop",
  remove: "panel.then_remove",
  remove_with_files: "panel.then_remove_files",
} as const satisfies Record<Detail["share_limits"]["action"], Key>;

export function Figures({ hash, detail: d }: { hash: string; detail: Detail }) {
  const from = (text: string, engine: boolean) => (engine ? t("panel.from_engine", { limit: text }) : text);
  const speeds = (own: number, engine: number) => {
    const n = narrower(own, engine);
    return n ? from(speed(n), n !== own) : t("panel.no_limit");
  };
  const limited = d.upload_limit || d.engine_upload_limit || d.download_limit || d.engine_download_limit;
  const { effective: now, action, ...own } = d.share_limits;
  const share = [
    now.ratio >= 0 && from(`${t("limit.ratio_limit")} ${decimal(now.ratio)}`, own.ratio_limit === -2),
    now.seeding_time >= 0 &&
      from(`${t("limit.seeding_time_limit")} ${uptime(now.seeding_time * 60)}`, own.seeding_time_limit === -2),
    now.inactive_seeding_time >= 0 &&
      from(
        `${t("limit.inactive_seeding_time_limit")} ${uptime(now.inactive_seeding_time * 60)}`,
        own.inactive_seeding_time_limit === -2,
      ),
  ].filter(Boolean);
  const guess = (n: number | null) => (d.dht_swarm_saturated ? t("panel.at_least", { n: count(n) }) : count(n));
  return (
    <dl>
      <Line label={t("panel.downloaded")}>{bytes(d.total_download)}</Line>
      <Line label={t("panel.average_up")}>{speed(d.avg_upload_rate)}</Line>
      {d.total_download > 0 && <Line label={t("panel.average_down")}>{speed(d.avg_download_rate)}</Line>}
      <Line label={t("limit.rate")}>
        {limited
          ? t("panel.limits_both", {
              up: speeds(d.upload_limit, d.engine_upload_limit),
              down: speeds(d.download_limit, d.engine_download_limit),
            })
          : t("panel.none")}
      </Line>
      <Line label={t("limit.share")}>
        {share.length ? `${share.join(", ")}, ${t(ACTIONS[action])}` : t("panel.none")}
      </Line>
      {d.swarm_counted && (
        <Line label={t("panel.swarm")}>
          {t("panel.both", { seeds: count(d.swarm_seeds), peers: count(d.swarm_leechers) })}
        </Line>
      )}
      {d.dht_swarm_seeds !== null && (
        <Line label={t("panel.dht")}>
          {t("panel.both", { seeds: guess(d.dht_swarm_seeds), peers: guess(d.dht_swarm_leechers) })}
        </Line>
      )}
      <Line label={t("panel.pieces")}>
        {t("panel.pieces_of", { have: count(d.pieces_have), total: count(d.pieces_total), size: bytes(d.piece_length) })}
      </Line>
      {d.pieces_have !== null && d.pieces_have < d.pieces_total && (
        <div aria-hidden="true" class="mb-2 h-1.5 overflow-hidden rounded-full bg-line">
          <div class="h-full bg-accent" style={{ width: `${(100 * d.pieces_have) / d.pieces_total}%` }} />
        </div>
      )}
      {d.completed_time > 0 && <Line label={t("panel.finished")}>{moment(d.completed_time)}</Line>}
      <Line label={t("copy.hash")}>{isPrivate.value ? "•••" : hash}</Line>
    </dl>
  );
}
