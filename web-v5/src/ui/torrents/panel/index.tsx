import { useSignal } from "@preact/signals";
import { ChevronLeft, X } from "lucide-preact";
import type { ComponentChildren } from "preact";
import { useEffect, useId, useLayoutEffect, useMemo, useRef } from "preact/hooks";
import { ApiError } from "../../../api/client";
import { usePolled } from "../../../api/poll";
import type { Detail, Role, Torrent } from "../../../api/types";
import { bytes, count, decimal, moment, NONE, speed, uptime } from "../../../format";
import { t } from "../../../i18n";
import { activity } from "../../../state/activity";
import { type Place, readDetail, rowOf } from "../../../state/detail";
import { torrentFiles } from "../../../state/files";
import { mask } from "../../../state/private";
import { huge, phone } from "../../../state/screen";
import { engineOf, onePick, type TorrentPicks } from "../../../state/selection";
import { Buttons } from "../actions/bar";
import { ActionDialogs, type Asking } from "../actions/dialogs";
import { useListAfter } from "../focus";
import { MarkIcon, tone } from "../mark";
import { Figures, Files, Peers, TrackerLines, Trackers, Where } from "./parts";
import { Timeline } from "./timeline";
import { Waits } from "./waits";

interface Props {
  picks: TorrentPicks;
  at: Place;
  onClose: () => void;
}

const LOOK_MS = 2000;
const FILES_MS = 5000;
/** Peers and files shown under a title of their own, and in a tab. */
const FEW = 5;
const MANY = 50;

/** Above the list and its actions, under the progress of what was asked. */
const PLACES = {
  phone: "fixed inset-0 z-14 bg-page",
  // Over the right of the list, from edge to edge of the page.
  over: "absolute -top-4 -right-4 -bottom-4 z-25 w-115 border-l border-line bg-surface shadow-xl wide:-top-5 wide:-right-5 wide:-bottom-5",
  beside: "-my-5 -mr-5 w-130 shrink-0 border-l border-line bg-surface",
};

/** One torrent in detail. It stays open while another one takes its place. */
export function TorrentPanel(props: Props) {
  const box = useRef<HTMLDivElement>(null);
  const opening = useRef(true);
  const which = `${props.at.agent} ${props.at.hash}`;
  // Also when a search, which leaves with the focus, puts another torrent in it.
  useEffect(() => {
    if (!opening.current && document.activeElement !== document.body && !phone.value) return;
    opening.current = false;
    box.current?.focus({ preventScroll: true });
  }, [which]);
  useListAfter();
  return (
    <div
      ref={box}
      tabIndex={-1}
      data-panel
      role={phone.value ? "dialog" : "complementary"}
      aria-modal={phone.value || undefined}
      aria-label={t("panel.label")}
      onKeyDown={(e) => {
        if (e.key !== "Escape" || (e.target as Element).closest("dialog")) return;
        e.stopPropagation();
        props.onClose();
      }}
      class={`flex min-h-0 flex-col text-[0.8125rem] outline-none ${PLACES[phone.value ? "phone" : huge.value ? "beside" : "over"]}`}
    >
      <Inside key={which} {...props} />
    </div>
  );
}

function Inside({ picks, at, onClose }: Props) {
  const engine = engineOf(at);
  const read = usePolled<Detail | "gone" | "away">(async () => {
    if (engine === null) return "away";
    try {
      return await readDetail(picks.view, at);
    } catch (e) {
      if (e instanceof ApiError && e.status === 404) return "gone";
      throw e;
    }
  }, LOOK_MS);
  const { data, failed } = read.value;
  const detail = typeof data === "object" ? data : null;
  const held = picks.list.rows.value.find((r) => r.info_hash === at.hash && r.agent === at.agent);
  const row = data === "gone" ? null : rowOf(at, detail, held);

  const shown = useRef(true);
  useEffect(() => () => void (shown.current = false), []);
  // Removed: another torrent may have taken its place in the panel since.
  const one = useMemo(() => onePick(picks, () => shown.current && onClose()), []);
  const asking = useSignal<Asking | null>(null);
  // Not at each redraw: a label just given would be undone by what was read before it.
  useLayoutEffect(() => {
    if (row) one.follow(row);
  }, [detail ?? held]);

  const words =
    data === "gone"
      ? t("panel.gone")
      : data === "away"
        ? t(row ? "panel.away" : "panel.away_unknown")
        : failed
          ? t("panel.unread")
          : "";
  const actions = row && <Buttons picks={one} asking={asking} narrow={phone.value ? "phone" : "panel"} />;
  return (
    <>
      <Title row={row} onClose={onClose} />
      {actions && !phone.value && (
        <div class="flex shrink-0 flex-wrap gap-1.5 px-4.5 pb-3.5 huge:px-6">{actions}</div>
      )}
      <div class="flex min-h-0 flex-1 flex-col gap-3.5 overflow-y-auto px-4.5 pb-4.5 max-md:px-4 max-md:pt-3.5 huge:gap-4.5 huge:px-6">
        <p role="status" class="text-muted empty:-mt-3.5 huge:empty:-mt-4.5">
          {words}
        </p>
        {detail?.torrent_error && (
          <div class="rounded-lg bg-alert p-3 text-on-alert">
            <p class="font-semibold">{t("panel.cannot_read")}</p>
            {detail.torrent_error_msg && <p class="wrap-anywhere">{mask.text(detail.torrent_error_msg)}</p>}
            <p>{t(row?.files_absent ? "panel.disk_back" : "panel.restore")}</p>
          </div>
        )}
        {row ? (
          <>
            <Top row={row} detail={detail} />
            <Parts
              row={row}
              detail={detail}
              engine={engine}
              role={picks.view}
              edit={() => (asking.value = { about: "edit_trackers", selection: one.now.value })}
              match={() => (asking.value = { about: "match", selection: one.now.value })}
              matching={asking.value?.about === "match"}
            />
          </>
        ) : (
          !words && <div aria-busy="true" class="h-40 shrink-0 animate-pulse rounded-lg bg-raised" />
        )}
      </div>
      {actions && phone.value && (
        <div class="grid shrink-0 grid-cols-4 gap-2 border-t border-line bg-menu px-4 pt-2 pb-[calc(0.5rem+env(safe-area-inset-bottom))] *:min-w-0">
          {actions}
        </div>
      )}
      <ActionDialogs picks={one} asking={asking} />
    </>
  );
}

function Title({ row, onClose }: { row: Torrent | null; onClose: () => void }) {
  const now = row && activity(row);
  const Icon = phone.value ? ChevronLeft : X;
  const leave = (
    <button
      type="button"
      aria-label={t("panel.close")}
      title={t("panel.close")}
      onClick={onClose}
      class="flex size-11 shrink-0 cursor-pointer items-center justify-center rounded-lg text-muted hover:text-text md:size-9"
    >
      <Icon size={phone.value ? 22 : 18} aria-hidden="true" />
    </button>
  );
  return (
    <header class="flex shrink-0 items-start gap-1 pt-3 pr-2 pb-3.5 pl-4.5 max-md:border-b max-md:border-line max-md:pb-2 max-md:pl-1 huge:pt-5 huge:pl-6">
      {phone.value && leave}
      <div class="min-w-0 flex-1 pt-1.5">
        <h2 class="text-base leading-5.5 font-semibold wrap-anywhere huge:text-lg">{row ? mask.name(row.name) : t("panel.label")}</h2>
        {now && (
          <p class={`flex items-center gap-1.5 pt-0.5 ${tone(now.mark)}`}>
            <MarkIcon mark={now.mark} size={14} />
            {now.text}
          </p>
        )}
      </div>
      {!phone.value && leave}
    </header>
  );
}

function Top({ row, detail }: { row: Torrent; detail: Detail | null }) {
  const whole = row.progress >= 1 || row.seed_only === true;
  const figures: readonly { label: string; value: string; tone?: string }[] = [
    { label: t("panel.uploading"), value: speed(row.upload_rate), tone: row.upload_rate ? "text-good" : "" },
    { label: t("panel.uploaded"), value: bytes(detail?.total_upload) },
    { label: t("torrent.ratio"), value: decimal(row.ratio) },
    { label: t("torrent.size"), value: bytes(row.total_size) },
    whole
      ? { label: t("panel.seeding_for"), value: detail ? uptime(detail.seeding_time) : NONE }
      : { label: t("panel.downloading"), value: speed(row.download_rate), tone: row.download_rate ? "text-accent" : "" },
    { label: t("torrent.added"), value: moment(row.added_time) },
  ];
  return (
    <dl class="grid shrink-0 grid-cols-3 gap-x-3 gap-y-3.5">
      {figures.map(({ label, value, tone }) => (
        <div key={label} class="min-w-0">
          <dt class="text-xs text-muted">{label}</dt>
          <dd class={`text-[0.9375rem] leading-5.25 font-semibold tabular-nums ${tone ?? ""}`}>{value}</dd>
        </div>
      ))}
    </dl>
  );
}

const TABS = {
  race: ["timeline", "summary", "peers", "files", "trackers"],
  hoard: ["summary", "peers", "files", "trackers"],
} as const;
type Tab = (typeof TABS)[Role][number];
/** Kept from one torrent to the next. */
const last: Record<Role, Tab> = { race: "timeline", hoard: "summary" };

interface Shown {
  row: Torrent;
  role: Role;
  /** Change its trackers. */
  edit: () => void;
  /** Find its missing files under other names. */
  match: () => void;
  /** It is being done. */
  matching: boolean;
}

function Parts({ row, role, detail, engine, edit, match, matching }: Shown & { detail: Detail | null; engine: string | null }) {
  if (!detail || engine === null) return <Where row={row} detail={detail} />;
  return <Known row={row} role={role} detail={detail} engine={engine} edit={edit} match={match} matching={matching} />;
}

function Known({ row, role, detail, engine, edit, match, matching }: Shown & { detail: Detail; engine: string }) {
  const id = useId();
  const tab = useSignal<Tab>(last[role]);
  const few = phone.value || huge.value;
  const moving = row.state === "downloading" || row.state === "checking_files";
  const list = useMemo(() => torrentFiles(row.info_hash, engine), []);
  const seen = few || tab.value === "files";
  // A check that was too short to be seen still changes it.
  const settled = moving ? null : row.progress;
  useEffect(() => {
    void list.load();
    // Once more in any case: a check just asked for may not have begun yet.
    let again = true;
    const timer = setInterval(() => {
      if (document.hidden || !(again || list.due() || (seen && moving))) return;
      again = false;
      void list.load();
    }, FILES_MS);
    return () => clearInterval(timer);
  }, [seen, moving, settled, matching]);
  const where = <Where row={row} detail={detail} />;
  const waits = (
    <Section title={t("wf.wait")}>
      {/* Asked again when something it can be about changes. */}
      <Waits key={`${row.state} ${row.category} ${row.tags?.join()}`} hash={row.info_hash} engine={engine} />
    </Section>
  );
  const stopped = row.state === "stopped";
  const tabs: readonly Tab[] = TABS[role];
  const parts: Record<Exclude<Tab, "summary">, ComponentChildren> = {
    timeline: <Timeline engine={engine} torrent={row} />,
    peers: <Peers peers={detail.peers} first={few ? FEW : MANY} />,
    files: <Files list={list} downloads={!detail.seed_only} chooses={role === "hoard"} first={few ? FEW : undefined} match={match} />,
    trackers: <Trackers trackers={detail.trackers} stopped={stopped} edit={edit} />,
  };
  if (few)
    return (
      <>
        {role === "race" && <Section title={t("panel.timeline")}>{parts.timeline}</Section>}
        <Section title={t("panel.trackers")}>{parts.trackers}</Section>
        <Section title={t("panel.peers")} n={detail.peers.length}>
          {parts.peers}
        </Section>
        <Section title={t("panel.files")} n={list.read.value?.files.length}>{parts.files}</Section>
        <Section title={t("panel.where")}>{where}</Section>
        {waits}
        <Section title={t("panel.more")}>
          <Figures hash={row.info_hash} detail={detail} />
        </Section>
      </>
    );
  const numbers: Partial<Record<Tab, number>> = {
    peers: detail.peers.length,
    files: list.read.value?.files.length,
    trackers: detail.trackers.length,
  };
  const show = (next: Tab) => (tab.value = last[role] = next);
  const keys = (e: KeyboardEvent) => {
    const step = e.key === "ArrowRight" ? 1 : e.key === "ArrowLeft" ? -1 : 0;
    const next = tabs[(tabs.indexOf(tab.value) + step + tabs.length) % tabs.length];
    if (!step || !next) return;
    e.preventDefault();
    show(next);
    document.getElementById(`${id}-${next}`)?.focus();
  };
  return (
    <>
      <div role="tablist" onKeyDown={keys} class="flex shrink-0 gap-4.5 border-b border-line">
        {tabs.map((name) => (
          <button
            key={name}
            id={`${id}-${name}`}
            type="button"
            role="tab"
            aria-selected={tab.value === name}
            aria-controls={`${id}-part`}
            tabIndex={tab.value === name ? 0 : -1}
            onClick={() => show(name)}
            class="-mb-px h-9 cursor-pointer border-b-2 border-transparent font-semibold text-muted hover:text-text aria-selected:border-accent aria-selected:text-accent"
          >
            {t(`panel.${name}`)}
            {numbers[name] !== undefined && ` ${count(numbers[name])}`}
          </button>
        ))}
      </div>
      <div id={`${id}-part`} role="tabpanel" aria-labelledby={`${id}-${tab.value}`} class="flex flex-col">
        {tab.value === "summary" ? (
          <>
            {where}
            <TrackerLines trackers={detail.trackers} stopped={stopped} />
            {waits}
            <Figures hash={row.info_hash} detail={detail} />
          </>
        ) : (
          parts[tab.value]
        )}
      </div>
    </>
  );
}

function Section({ title, n, children }: { title: string; n?: number; children: ComponentChildren }) {
  const id = useId();
  return (
    <section aria-labelledby={id} class="flex shrink-0 flex-col">
      <h3 id={id} class="flex h-8 items-center gap-2 text-[0.9375rem] font-semibold">
        {title}
        {n !== undefined && n > 0 && <span class="font-normal text-muted">{count(n)}</span>}
      </h3>
      {children}
    </section>
  );
}
