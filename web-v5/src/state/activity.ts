import type { Torrent } from "../api/types";
import { percent, speed } from "../format";
import { t } from "../i18n";

export type Mark = "up" | "down" | "idle" | "stopped" | "waiting" | "checking" | "dead" | "error";

export interface Activity {
  mark: Mark;
  text: string;
}

/**
 * What a torrent is doing, in one mark and a few words. What needs a person
 * comes before what moves: a tracker that no longer knows the torrent is said
 * even while it still uploads. Tracker faults that clear on their own are not.
 */
export function activity(row: Torrent): Activity {
  if (row.state === "checking_files") {
    if (row.check_queued) return { mark: "waiting", text: t("torrent.check_waiting") };
    return {
      mark: "checking",
      text:
        row.checking_progress === null
          ? t("torrent.checking")
          : t("torrent.checking_at", { percent: percent(row.checking_progress) }),
    };
  }
  if (row.state === "stopped") return { mark: "stopped", text: t("torrent.stopped") };
  if (row.files_absent) return { mark: "error", text: t("torrent.disk_absent") };
  if (row.torrent_error || row.state === "error") return { mark: "error", text: t("torrent.error") };
  if (row.tracker_error_class === "dead") return { mark: "dead", text: t("torrent.dead") };
  if (row.tracker_error_class === "auth") return { mark: "dead", text: t("torrent.refused") };
  if (row.state === "queued") return { mark: "waiting", text: t("torrent.queued") };
  if (row.state === "downloading") {
    const done = percent(row.progress);
    return {
      mark: "down",
      text: row.download_rate > 0 ? `${done}, ${speed(row.download_rate)}` : done,
    };
  }
  if (row.upload_rate > 0) return { mark: "up", text: speed(row.upload_rate) };
  return { mark: "idle", text: t("torrent.idle") };
}
