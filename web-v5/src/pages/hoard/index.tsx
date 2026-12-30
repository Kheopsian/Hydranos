import { useEffect } from "preact/hooks";
import { status } from "../../api/stream";
import { count } from "../../format";
import { type Key, t } from "../../i18n";
import { hoard, watchHoard } from "../../state/hoard";
import { byRole } from "../../state/roles";
import { phone } from "../../state/screen";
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

export function Hoard() {
  useEffect(watchHoard, []);
  const roles = status.value && byRole(status.value.engines);
  return (
    <div class="flex h-full flex-col gap-3">
      {phone.value ? (
        <SortMenu list={hoard} />
      ) : (
        roles && (
          <div class="flex min-h-9 items-center gap-6">
            <Figure value={roles.hoard.uploading} label="hoard.uploading" />
            <Figure value={roles.hoard.withPeers} label="hoard.with_peers" />
          </div>
        )
      )}
      <TorrentRows list={hoard} label={t("nav.hoard")} empty={t("hoard.empty")} />
    </div>
  );
}
