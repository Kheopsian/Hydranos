import { type Signal, useSignal } from "@preact/signals";
import { useEffect } from "preact/hooks";
import { status } from "../../api/stream";
import { count } from "../../format";
import { type Key, t } from "../../i18n";
import { hoard, hoardPicks, watchHoard } from "../../state/hoard";
import { countOf } from "../../state/selection";
import { byRole } from "../../state/roles";
import { phone, wide } from "../../state/screen";
import { ContextMenu, type Point } from "../../ui/torrents/actions/context";
import { ActionDialogs, type Asking } from "../../ui/torrents/actions/dialogs";
import { ActionBar, PhoneActions, PhoneSummary } from "../../ui/torrents/actions/bar";
import { Chips, ClearAll, FilterBar, useKeptFocus } from "../../ui/torrents/filters/bar";
import { FilterPanel } from "../../ui/torrents/filters/panel";
import { FilterSheet } from "../../ui/torrents/filters/sheet";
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

export function Hoard() {
  useEffect(watchHoard, []);
  const picking = hoardPicks.picking.value || countOf(hoardPicks.now.value) > 0;
  const asking = useSignal<Asking | null>(null);
  const menu = useSignal<Point | null>(null);
  return (
    <>
      <div class="flex h-full gap-5">
        {wide.value && <FilterPanel list={hoard} />}
        <div class="flex min-w-0 flex-1 flex-col gap-3">
          <Bar picking={picking} asking={asking} />
          <TorrentRows
            picks={hoardPicks}
            picking={picking}
            label={t("nav.hoard")}
            empty={<Empty />}
            onMenu={(at) => (menu.value = at)}
            onRemove={() => (asking.value = { about: "remove", selection: hoardPicks.now.value })}
          />
          {phone.value && picking && <PhoneActions picks={hoardPicks} asking={asking} />}
        </div>
      </div>
      <ContextMenu picks={hoardPicks} at={menu} asking={asking} />
      <ActionDialogs picks={hoardPicks} asking={asking} />
    </>
  );
}
