import { useSignal } from "@preact/signals";
import { ShieldCheck } from "lucide-preact";
import type { ComponentChildren } from "preact";
import { useEffect } from "preact/hooks";
import { api } from "../../../api/client";
import type { Detail, Peer, Torrent, TorrentFile, TorrentFiles, TrackerState } from "../../../api/types";
import { bytes, count, decimal, moment, NONE, percent, speed, uptime } from "../../../format";
import { type Key, t } from "../../../i18n";
import { announces, hostOf, narrower } from "../../../state/detail";
import { engineOf } from "../../../state/selection";

/** A name on the left, what it is on the right. */
function Line(props: { label: string; children: ComponentChildren; tone?: string }) {
  return (
    <div class="flex items-baseline justify-between gap-4 py-1.75">
      <dt class="max-w-3/5 shrink-0 wrap-anywhere text-muted">{props.label}</dt>
      <dd class={`min-w-0 text-right font-semibold wrap-anywhere tabular-nums ${props.tone ?? ""}`}>
        {props.children}
      </dd>
    </div>
  );
}

const Note = ({ children }: { children: ComponentChildren }) => <p class="py-2 text-muted">{children}</p>;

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
      <Line label={t("panel.folder")}>{row.save_path || NONE}</Line>
      {detail?.isolated_from && <Line label={t("panel.asked_folder")}>{detail.isolated_from}</Line>}
      <Line label={t("torrent.category")}>{row.category || t("filter.no_category")}</Line>
      <Line label={t("torrent.tags")}>{row.tags?.join(", ") || t("filter.no_tag")}</Line>
      <Line label={t("panel.engine")}>{engineOf(row) ?? row.agent}</Line>
    </dl>
  );
}

export function TrackerLines({ trackers }: { trackers: readonly TrackerState[] }) {
  return (
    <dl>
      {trackers.map((tracker, i) => {
        const { bad, text } = announces(tracker);
        return (
          <Line key={i} label={hostOf(tracker.url)} tone={bad ? "text-bad" : ""}>
            {text}
          </Line>
        );
      })}
    </dl>
  );
}

export function Trackers({ trackers }: { trackers: readonly TrackerState[] }) {
  if (!trackers.length) return <Note>{t("panel.no_trackers")}</Note>;
  return (
    <ul>
      {trackers.map((tracker, i) => {
        const { bad, text, message } = announces(tracker);
        const last = tracker.endpoints[0]?.last_announce ?? -1;
        return (
          <li key={i} class="py-1.75">
            <p class="flex items-baseline justify-between gap-4">
              <span class="max-w-3/5 shrink-0 wrap-anywhere text-muted">{hostOf(tracker.url)}</span>
              <span class={`text-right font-semibold ${bad ? "text-bad" : ""}`}>{text}</span>
            </p>
            {message && <p class="wrap-anywhere">{message}</p>}
            {last >= 0 && <p class="text-xs text-muted">{t("tracker.last", { time: uptime(last) })}</p>}
          </li>
        );
      })}
    </ul>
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
  const name = (p: Peer) => `${p.ip.includes(":") ? `[${p.ip}]` : p.ip}:${p.port}`;
  // The fastest first; those that send nothing keep their place.
  const sorted = [...peers].sort(
    (a, b) => b.ul_rate + b.dl_rate - (a.ul_rate + a.dl_rate) || name(a).localeCompare(name(b)),
  );
  return (
    <Some items={sorted} first={first}>
      {(p) => (
        <li key={name(p)} class="flex items-center justify-between gap-4 py-1.25">
          <div class="min-w-0">
            <p class="truncate">{name(p)}</p>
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
const FILES_MS = 5000;

/** `moving`: it downloads or is being checked, so the figures change. */
export function Files(props: { hash: string; engine: string; moving: boolean; first: number }) {
  const read = useSignal<TorrentFiles | null>(null);
  const failed = useSignal(false);
  const said = useSignal("");
  const busy = useSignal<number | null>(null);
  const at = `/api/torrents/${props.hash}`;
  const engine = `?engine=${encodeURIComponent(props.engine)}`;

  useEffect(() => {
    let mine = true;
    const load = async () => {
      if (document.hidden) return;
      try {
        const next = await api<TorrentFiles>(`${at}/files${engine}`);
        if (!mine) return;
        read.value = next;
        failed.value = false;
      } catch {
        if (mine) failed.value = true;
      }
    };
    void load();
    // A failure is tried again too.
    const timer = setInterval(() => (props.moving || failed.value) && void load(), FILES_MS);
    return () => {
      mine = false;
      clearInterval(timer);
    };
  }, [props.moving]);

  const send = async (file: TorrentFile, path: string, body: object) => {
    if (busy.value !== null) return;
    busy.value = file.index;
    said.value = "";
    try {
      const answer = await api<{ scope?: string }>(`${at}/${path}${engine}`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(body),
      });
      if (answer.scope === "torrent") said.value = t("file.whole");
      read.value = await api<TorrentFiles>(`${at}/files${engine}`);
    } catch (e) {
      said.value = t("file.refused", { error: e instanceof Error ? e.message : String(e) });
      // The list of choices goes back to what the daemon holds.
      if (read.value) read.value = { ...read.value };
    } finally {
      busy.value = null;
    }
  };

  const now = read.value;
  if (!now)
    return failed.value ? (
      <Note>{t("panel.files_unread")}</Note>
    ) : (
      <div aria-busy="true" class="my-2 h-16 animate-pulse rounded-md bg-raised" />
    );
  if (!now.files.length) return <Note>{t("panel.no_files")}</Note>;
  const whole = (f: TorrentFile) => f.done === null || f.done >= f.size;
  // What is missing is what the list is opened for.
  const sorted = [...now.files].sort((a, b) => Number(whole(a)) - Number(whole(b)) || b.size - a.size);
  return (
    <>
      <Some items={sorted} first={props.first}>
        {(f) => (
          <li key={f.index} class="flex items-center gap-3 py-1.25">
            <div class="min-w-0 flex-1">
              <p class="wrap-anywhere">{f.path}</p>
              <p class="text-xs text-muted tabular-nums">
                {f.checking && f.done !== null
                  ? t("torrent.checking_at", { percent: percent(f.size ? f.done / f.size : 1) })
                  : whole(f)
                    ? bytes(f.size)
                    : t("torrent.done_of", { percent: percent((f.done ?? 0) / f.size), size: bytes(f.size) })}
              </p>
            </div>
            {!now.complete && !whole(f) && (
              <select
                key={`${f.priority} ${busy.value}`}
                aria-label={t("file.priority", { name: f.path })}
                title={t("file.order_hint")}
                disabled={busy.value !== null}
                value={f.priority}
                onChange={(e) =>
                  void send(f, "download-order", { file_ids: [f.index], priority: Number(e.currentTarget.value) })
                }
                class="h-11 shrink-0 rounded-md border border-line-strong bg-surface px-1.5 disabled:opacity-60 md:h-8"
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
                aria-label={t("file.recheck", { name: f.path })}
                title={t("file.recheck", { name: f.path })}
                disabled={f.checking || busy.value !== null}
                onClick={() => void send(f, "files/recheck", { index: f.index })}
                class="flex size-11 shrink-0 cursor-pointer items-center justify-center rounded-md text-muted hover:bg-raised hover:text-text disabled:cursor-default disabled:opacity-60 md:size-8"
              >
                <ShieldCheck size={15} aria-hidden="true" />
              </button>
            )}
          </li>
        )}
      </Some>
      <p role="status" class="wrap-anywhere text-muted">
        {said.value}
      </p>
    </>
  );
}

export function Figures({ detail: d }: { detail: Detail }) {
  const limit = (n: number) => (n ? speed(n) : t("panel.no_limit"));
  const up = narrower(d.upload_limit, d.engine_upload_limit);
  const down = narrower(d.download_limit, d.engine_download_limit);
  const { ratio, seeding_time, inactive_seeding_time } = d.share_limits.effective;
  const share = [
    ratio >= 0 && `${t("limit.ratio_limit")} ${decimal(ratio)}`,
    seeding_time >= 0 && `${t("limit.seeding_time_limit")} ${uptime(seeding_time * 60)}`,
    inactive_seeding_time >= 0 && `${t("limit.inactive_seeding_time_limit")} ${uptime(inactive_seeding_time * 60)}`,
  ].filter(Boolean);
  const guess = (n: number | null) => (d.dht_swarm_saturated ? t("panel.at_least", { n: count(n) }) : count(n));
  return (
    <dl>
      <Line label={t("panel.downloaded")}>{bytes(d.total_download)}</Line>
      <Line label={t("panel.average_up")}>{speed(d.avg_upload_rate)}</Line>
      {d.total_download > 0 && <Line label={t("panel.average_down")}>{speed(d.avg_download_rate)}</Line>}
      <Line label={t("limit.rate")}>
        {up || down ? t("panel.limits_both", { up: limit(up), down: limit(down) }) : t("panel.none")}
      </Line>
      <Line label={t("limit.share")}>{share.join(", ") || t("panel.none")}</Line>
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
    </dl>
  );
}
