import { type Signal, useSignal } from "@preact/signals";
import { useEffect, useRef } from "preact/hooks";
import { status } from "../../api/stream";
import { count } from "../../format";
import { type Key, t } from "../../i18n";
import { hoard, hoardPicks, watchHoard } from "../../state/hoard";
import { countOf } from "../../state/selection";
import { byRole } from "../../state/roles";
import { closeTorrent, opened, openTorrent } from "../../state/route";
import { readNodes } from "../../state/send";
import { huge, phone, wide } from "../../state/screen";
import { ContextMenu, type Point } from "../../ui/torrents/actions/context";
import { ActionDialogs, type Asking } from "../../ui/torrents/actions/dialogs";
import { ActionBar, PhoneActions, PhoneSummary } from "../../ui/torrents/actions/bar";
import { Chips, ClearAll, FilterBar, useKeptFocus } from "../../ui/torrents/filters/bar";
import { FilterPanel } from "../../ui/torrents/filters/panel";
import { FilterSheet } from "../../ui/torrents/filters/sheet";
import { TorrentPanel } from "../../ui/torrents/panel";
import { TorrentRows } from "../../ui/torrents/rows";
import { SortMenu } from "../../ui/torrents/sort-menu";

function Figure({ value, label }: { value: number; label: Key }) {
  return (
    <p class="flex items-baseline gap-2 text-[0.8125rem] text-muted">
      <span class="text-lg leading-6 font-semibold text-text tabular-nums">{count(value)}</span>
      {t(label)}
    </p>
  );
}

function Figures() {
  const roles = status.value && byRole(status.value.engines);
  if (!roles) return null;
  return (
    <div class="flex min-h-9 items-center gap-6">
      <Figure value={roles.hoard.uploading} label="hoard.uploading" />
      <Figure value={roles.hoard.withPeers} label="hoard.with_peers" />
    </div>
  );
}

/** Two rows of buttons on a phone, the filters that are on in the second. */
function PhoneBar() {
  const box = useKeptFocus<HTMLDivElement>(hoard);
  return (
    <div ref={box} class="flex flex-col gap-3">
      <div class="flex gap-2">
        <FilterSheet list={hoard} />
        <SortMenu list={hoard} />
        <button
          type="button"
          onClick={() => (hoardPicks.picking.value = true)}
          class="h-9 shrink-0 cursor-pointer rounded-full border border-line-strong px-3.5 text-[0.8125rem] font-semibold text-muted"
        >
          {t("selection.start")}
        </button>
      </div>
      {hoard.filters.value.length > 0 && (
        <div class="-mx-4 flex shrink-0 gap-2 overflow-x-auto px-4">
          <Chips list={hoard} />
        </div>
      )}
    </div>
  );
}

function Empty() {
  if (!hoard.filters.value.length) return <p>{t("hoard.empty")}</p>;
  return (
    <>
      <p class="mb-3">{t("filter.none_found")}</p>
      <ClearAll list={hoard} />
    </>
  );
}

function Bar({ picking, asking }: { picking: boolean; asking: Signal<Asking | null> }) {
  if (phone.value) return picking ? <PhoneSummary picks={hoardPicks} /> : <PhoneBar />;
  if (picking) return <ActionBar picks={hoardPicks} asking={asking} />;
  return wide.value ? <Figures /> : <FilterBar list={hoard} />;
}

/** The panel shows what is selected next, and makes room for the actions on several. */
function useFollowed() {
  const now = hoardPicks.now.value;
  const n = countOf(now);
  const [one] = n === 1 && now.by === "rows" ? now.rows.values() : [];
  const what = one ? `${one.agent} ${one.hash}` : n;
  const before = useRef(what);
  const beside = huge.value;
  useEffect(() => {
    // The window got smaller: the panel would cover the actions.
    if (!beside && n > 1) closeTorrent();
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

export function Hoard() {
  useEffect(watchHoard, []);
  // Whether there are any decides what the menus offer.
  useEffect(() => void readNodes(), []);
  const picking = hoardPicks.picking.value || countOf(hoardPicks.now.value) > 0;
  const asking = useSignal<Asking | null>(null);
  const menu = useSignal<Point | null>(null);
  const torrent = opened.value;
  useFollowed();
  return (
    <>
      <div class="relative flex h-full gap-5">
        {wide.value && <FilterPanel list={hoard} />}
        <div inert={phone.value && torrent !== null} class="flex min-w-0 flex-1 flex-col gap-3">
          <Bar picking={picking} asking={asking} />
          <TorrentRows
            picks={hoardPicks}
            picking={picking}
            label={t("nav.hoard")}
            empty={<Empty />}
            onMenu={(at) => (menu.value = at)}
            onOpen={openTorrent}
            onPress={(at) => opened.value && openTorrent(at)}
            onEscape={() => (opened.value ? closeTorrent() : hoardPicks.clear())}
            onRemove={() => (asking.value = { about: "remove", selection: hoardPicks.now.value })}
          />
          {phone.value && picking && <PhoneActions picks={hoardPicks} asking={asking} />}
        </div>
        {torrent && <TorrentPanel picks={hoardPicks} at={torrent} onClose={closeTorrent} />}
      </div>
      <ContextMenu picks={hoardPicks} at={menu} asking={asking} onOpen={openTorrent} />
      <ActionDialogs picks={hoardPicks} asking={asking} />
    </>
  );
}
