import { count } from "../../../format";
import { type Key, t } from "../../../i18n";
import { download, type Format } from "../../../state/export";
import { countOf, engineOf, type Selection, type TorrentPicks } from "../../../state/selection";
import { nodes, nodesUnread } from "../../../state/send";
import { Dialog, DialogButton } from "../../dialog";
import { MENU_ITEM } from "../../menu";

const FORMATS: readonly (readonly [Format, Key])[] = [
  ["zip", "export.zip"],
  ["txt", "export.txt"],
  ["csv", "export.csv"],
];

/** What to download of the selected torrents. The .torrent files are asked about first. */
export function ExportChoice({ picks, close, ask }: { picks: TorrentPicks; close: () => void; ask: () => void }) {
  const press = (format: Format) => {
    if (format === "zip") return ask();
    close();
    void download(picks.now.value, picks.view, format);
  };
  return (
    <ul>
      {FORMATS.map(([format, label]) => (
        <li key={format}>
          <button type="button" onClick={() => press(format)} class={MENU_ITEM}>
            {t(label)}
          </button>
        </li>
      ))}
    </ul>
  );
}

/** Asked since the trackers in a .torrent file hold the passkey. */
export function TorrentFilesDialog(props: { picks: TorrentPicks; selection: Selection; onClose: () => void }) {
  const { selection, picks, onClose } = props;
  const n = countOf(selection);
  const away =
    selection.by === "rows"
      ? [...selection.rows.values()].some((r) => engineOf(r) === null)
      : nodesUnread.value || !!nodes.value?.some((node) => node.enabled);
  const go = (bare: boolean) => {
    onClose();
    void download(selection, picks.view, "zip", bare);
  };
  return (
    <Dialog
      title={t("export.zip_title", { count: n, n: count(n) })}
      onClose={onClose}
      footer={
        <>
          <DialogButton tone="plain" onClick={() => go(false)}>
            {t("export.with")}
          </DialogButton>
          <DialogButton tone="main" autofocus onClick={() => go(true)}>
            {t("export.without")}
          </DialogButton>
        </>
      }
    >
      <div class="flex flex-col gap-2">
        <p>{t("export.passkey")}</p>
        <p class="text-muted">{t("export.bare")}</p>
        {away && <p class="text-muted">{t("export.away")}</p>}
      </div>
    </Dialog>
  );
}
