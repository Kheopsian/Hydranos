import type { Signal } from "@preact/signals";
import { useEffect } from "preact/hooks";
import { t } from "../../../i18n";
import { countOf, type Selection, type TorrentPicks } from "../../../state/selection";
import type { Target } from "../../../state/send";
import { Dialog } from "../../dialog";
import { CopyChoice } from "./copy";
import { ExportChoice, TorrentFilesDialog } from "./export";
import { CategoryChoice, TagChoice } from "./labels";
import { LimitChoice, LimitDialog } from "./limits";
import { MatchDialog } from "./match";
import { MoveDialog } from "./move";
import { RemoveDialog } from "./remove";
import { AnnounceDialog, TrackerChoice, TrackersDialog } from "./trackers";
import { LeaveDialog, SendChoice } from "./send";

/**
 * What is asked, and the selection it was asked for. Limits, a move and a removal
 * act on that one; the lists stay open, and follow what is selected now.
 */
export interface Asking {
  about:
    | "category"
    | "tags"
    | "order"
    | "engine"
    | "tracker"
    | "edit_trackers"
    | "announce"
    | "copy"
    | "export"
    | "torrent_files"
    | "limits"
    | "share_limits"
    | "move"
    | "match"
    | "leave"
    | "remove";
  selection: Selection;
  /** The engine to leave for. */
  target?: Target;
}

const LIVE: readonly (Asking["about"] | undefined)[] = ["category", "tags", "order", "engine", "export"];

/** The questions the bar, the menu and the keyboard open. */
export function ActionDialogs({ picks, asking }: { picks: TorrentPicks; asking: Signal<Asking | null> }) {
  const now = picks.now.value;
  const { about, selection, target } = asking.value ?? {};
  // What was selected by filters was acted on meanwhile: they may match others by now.
  const gone =
    selection?.by === "filters"
      ? now.by !== "filters" || now.filters !== selection.filters
      : LIVE.includes(about) && countOf(now) === 0;
  useEffect(() => {
    if (gone) asking.value = null;
  }, [gone]);
  if (!about || !selection || gone) return null;
  const close = () => (asking.value = null);
  const [row] = selection.by === "rows" ? selection.rows.values() : [];
  switch (about) {
    case "category":
      return (
        <Dialog title={t("torrent.category")} onClose={close}>
          <CategoryChoice picks={picks} close={close} />
        </Dialog>
      );
    case "tags":
      return (
        <Dialog title={t("torrent.tags")} onClose={close}>
          <TagChoice picks={picks} />
        </Dialog>
      );
    case "order":
      return (
        <Dialog key="order" title={t("limit.menu")} onClose={close}>
          <LimitChoice picks={picks} ask={(kind) => (asking.value = { about: kind, selection: picks.now.value })} />
        </Dialog>
      );
    case "engine":
      return (
        <Dialog key="engine" title={t("send.menu")} onClose={close}>
          <div class="flex flex-col gap-3">
            <SendChoice
              picks={picks}
              close={close}
              ask={(target) => (asking.value = { about: "leave", selection: picks.now.value, target })}
            />
          </div>
        </Dialog>
      );
    case "leave":
      return target && <LeaveDialog picks={picks} selection={selection} target={target} onClose={close} />;
    case "tracker":
      return (
        row && (
          <Dialog key="tracker" title={t("torrent.tracker")} onClose={close}>
            <div class="flex flex-col gap-2">
              <TrackerChoice row={row} close={close} edit={() => (asking.value = { about: "edit_trackers", selection })} />
            </div>
          </Dialog>
        )
      );
    case "edit_trackers":
      return row && <TrackersDialog key="edit_trackers" row={row} picks={picks} onClose={close} />;
    case "announce":
      return <AnnounceDialog picks={picks} selection={selection} onClose={close} />;
    case "copy":
      return (
        row && (
          <Dialog key="copy" title={t("copy.menu")} onClose={close}>
            <CopyChoice row={row} close={close} />
          </Dialog>
        )
      );
    case "export":
      return (
        <Dialog key="export" title={t("export.menu")} onClose={close}>
          <ExportChoice
            picks={picks}
            close={close}
            ask={() => (asking.value = { about: "torrent_files", selection: picks.now.value })}
          />
        </Dialog>
      );
    case "torrent_files":
      return <TorrentFilesDialog key="torrent_files" picks={picks} selection={selection} onClose={close} />;
    case "limits":
    case "share_limits":
      return <LimitDialog key={about} kind={about} picks={picks} selection={selection} onClose={close} />;
    case "move":
      return <MoveDialog picks={picks} selection={selection} onClose={close} />;
    case "match":
      return row && <MatchDialog key="match" row={row} picks={picks} selection={selection} onClose={close} />;
    case "remove":
      return <RemoveDialog picks={picks} selection={selection} onClose={close} />;
  }
}
