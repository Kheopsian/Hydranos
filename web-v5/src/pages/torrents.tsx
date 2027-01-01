import { type Signal, useSignal } from "@preact/signals";
import { useEffect, useRef } from "preact/hooks";
import { status } from "../api/stream";
import { count } from "../format";
import { type Key, t } from "../i18n";
import type { Role } from "../api/types";
import { libraries, type Library } from "../state/libraries";
import { countOf, type TorrentPicks } from "../state/selection";
import { byRole } from "../state/roles";
import { closeTorrent, opened, openTorrent } from "../state/route";
import { readNodes } from "../state/send";
import { huge, phone, wide } from "../state/screen";
import { RaceDisks } from "../ui/drain";
import { HoardDisks } from "../ui/hoard-disks";
import { ContextMenu, type Point } from "../ui/torrents/actions/context";
import { ActionDialogs, type Asking } from "../ui/torrents/actions/dialogs";
import { ActionBar, PhoneActions, PhoneSummary } from "../ui/torrents/actions/bar";
import { Chips, ClearAll, FilterBar, useKeptFocus } from "../ui/torrents/filters/bar";
import { FilterPanel } from "../ui/torrents/filters/panel";
import { FilterSheet } from "../ui/torrents/filters/sheet";
import { TorrentPanel } from "../ui/torrents/panel";
import { Running } from "../ui/torrents/running";
import { TorrentRows } from "../ui/torrents/rows";
import { SortMenu } from "../ui/torrents/sort-menu";

function Figure({ value, label }: { value: number; label: Key }) {
  return (
    <p class="flex items-baseline gap-2 text-[0.8125rem] text-muted">
      <span class="text-lg leading-6 font-semibold text-text tabular-nums">{count(value)}</span>
      {t(label)}
    </p>
  );
}

function Figures({ role }: { role: Role }) {
  const roles = status.value && byRole(status.value.engines);
  if (!roles) return null;
  return (
    <div class="flex min-h-9 items-center gap-6">
      <Figure value={roles[role].uploading} label="torrents.uploading" />
      <Figure value={roles[role].withPeers} label="torrents.with_peers" />
    </div>
  );
}

/** Two rows of buttons on a phone, the filters that are on in the second. */
function PhoneBar({ list, picks }: Library) {
  const box = useKeptFocus<HTMLDivElement>(list);
  return (
    <div ref={box} class="flex flex-col gap-3">
      <div class="flex gap-2">
        <FilterSheet list={list} />
        <SortMenu list={list} />
        <button
          type="button"
          onClick={() => (picks.picking.value = true)}
          class="h-11 shrink-0 cursor-pointer rounded-full border border-line-strong px-3.5 text-[0.8125rem] font-semibold text-muted"
        >
          {t("selection.start")}
        </button>
      </div>
      {list.filters.value.length > 0 && (
        <div class="-mx-4 flex shrink-0 gap-2 overflow-x-auto px-4">
          <Chips list={list} />
        </div>
      )}
    </div>
  );
}

function Empty({ role, list }: Library) {
  if (!list.filters.value.length) return <p>{t(role === "race" ? "race.empty" : "hoard.empty")}</p>;
  return (
    <>
      <p class="mb-3">{t("filter.none_found")}</p>
      <ClearAll list={list} />
    </>
  );
}

function Bar(props: { library: Library; picking: boolean; asking: Signal<Asking | null> }) {
  const { library, picking, asking } = props;
  const { role, list, picks } = library;
  if (phone.value) return picking ? <PhoneSummary picks={picks} /> : <PhoneBar {...library} />;
  if (picking) return <ActionBar picks={picks} asking={asking} />;
  return wide.value ? <Figures role={role} /> : <FilterBar list={list} />;
}

/** The panel shows what is selected next, and makes room for the actions on several. */
function useFollowed(picks: TorrentPicks) {
  const now = picks.now.value;
  const n = countOf(now);
  const [one] = n === 1 && now.by === "rows" ? now.rows.values() : [];
  const what = one ? `${one.agent} ${one.hash}` : n;
  const before = useRef(what);
  const beside = huge.value;
  const wasBeside = useRef(beside);
  useEffect(() => {
    // The window got smaller: the panel would cover the actions.
    if (wasBeside.current && !beside && n > 1) closeTorrent();
    wasBeside.current = beside;
  }, [beside]);
  useEffect(() => {
    // What was selected before the page or the panel opened says nothing.
    if (what === before.current) return;
    before.current = what;
    if (!opened.peek()) return;
    if (one) openTorrent(one);
    else if (n > 1 && !beside) closeTorrent();
  }, [what]);
}

function Torrents({ library }: { library: Library }) {
  const { role, list, running, picks } = library;
  useEffect(library.watch, []);
  // Whether there are any decides what the menus offer.
  useEffect(() => void readNodes(), []);
  const picking = picks.picking.value || countOf(picks.now.value) > 0;
  const asking = useSignal<Asking | null>(null);
  const menu = useSignal<Point | null>(null);
  const torrent = opened.value;
  useFollowed(picks);
  return (
    <>
      <div class="relative flex h-full gap-5">
        {wide.value && <FilterPanel list={list} />}
        <div inert={phone.value && torrent !== null} class="flex min-w-0 flex-1 flex-col gap-3">
          {!(phone.value && picking) && (role === "race" ? <RaceDisks /> : <HoardDisks />)}
          {running && !(phone.value && picking) && !list.filters.value.length && <Running list={running} />}
          <Bar library={library} picking={picking} asking={asking} />
          <TorrentRows
            role={role}
            picks={picks}
            picking={picking}
            label={t(role === "race" ? "nav.race" : "nav.hoard")}
            empty={<Empty {...library} />}
            onMenu={(at) => (menu.value = at)}
            onOpen={openTorrent}
            onPress={(at) => opened.value && openTorrent(at)}
            onEscape={() => (opened.value ? closeTorrent() : picks.clear())}
            onRemove={() => (asking.value = { about: "remove", selection: picks.now.value })}
          />
          {phone.value && picking && <PhoneActions picks={picks} asking={asking} />}
        </div>
        {torrent && <TorrentPanel picks={picks} at={torrent} onClose={closeTorrent} />}
      </div>
      <ContextMenu picks={picks} at={menu} asking={asking} onOpen={openTorrent} />
      <ActionDialogs picks={picks} asking={asking} />
    </>
  );
}

export const Race = () => <Torrents library={libraries.race} />;
export const Hoard = () => <Torrents library={libraries.hoard} />;
