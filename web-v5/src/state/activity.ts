import type { Torrent } from "../api/types";
import { percent, speed } from "../format";
import { type Key, t } from "../i18n";

export type Mark = "up" | "down" | "idle" | "stopped" | "waiting" | "checking" | "dead" | "error";

export interface Activity {
  mark: Mark;
  text: string;
}

const REFUSALS: Record<string, Key | undefined> = { dead: "torrent.unknown_somewhere", auth: "torrent.refused_somewhere" };

/** Words, and how far the download got when it is not complete. */
const partial = (text: string, row: Torrent) =>
  row.progress < 1 ? `${text}, ${percent(row.progress)}` : text;

/**
 * What a torrent is doing, in one mark and a few words. What needs a person
 * comes before what moves: a tracker that no longer knows the torrent is said
 * even while it still uploads. Tracker faults that clear on their own are not
 * said, and one the daemon does not recognise only when nothing else is. So is
 * the refusal of one tracker, which may still change: a new torrent is often
 * unknown for a while, and another tracker may have it.
 */
export function activity(row: Torrent): Activity {
  const refusal = REFUSALS[row.tracker_message_class ?? ""];
  if (row.state === "checking_files") {
    if (row.check_queued) return { mark: "waiting", text: t("torrent.check_waiting") };
    return {
      mark: "checking",
      text:
        // A node older than this field does not send it.
        row.checking_progress == null
          ? t("torrent.checking")
          : t("torrent.checking_at", { percent: percent(row.checking_progress) }),
    };
  }
  if (row.state === "stopped") return { mark: "stopped", text: partial(t("torrent.stopped"), row) };
  if (row.files_absent) return { mark: "error", text: t("torrent.disk_absent") };
  if (row.torrent_error || row.state === "error") return { mark: "error", text: t("torrent.error") };
  if (row.tracker_error_class === "dead") return { mark: "dead", text: t("torrent.dead") };
  if (row.tracker_error_class === "auth") return { mark: "dead", text: t("torrent.refused") };
  if (row.state === "queued") return { mark: "waiting", text: partial(t("torrent.queued"), row) };
  if (row.state === "downloading") {
    const done = percent(row.progress);
    if (refusal && !row.download_rate) return { mark: "error", text: `${done}, ${t(refusal)}` };
    return {
      mark: "down",
      text: row.download_rate > 0 ? `${done}, ${speed(row.download_rate)}` : done,
    };
  }
  if (row.upload_rate > 0) return { mark: "up", text: speed(row.upload_rate) };
  if (row.tracker_error_class === "other") return { mark: "error", text: t("torrent.tracker_error") };
  if (refusal) return { mark: "error", text: t(refusal) };
  if (row.state === "seed_only") return { mark: "idle", text: t("torrent.seed_only") };
  return { mark: "idle", text: t("torrent.idle") };
}
