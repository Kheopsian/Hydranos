import type { Torrent } from "../api/types";

/** Those still downloading, the latest first. One just finished is left out before the list is read again. */
export const underWay = (rows: readonly Torrent[]) =>
  rows.filter((r) => r.state === "downloading" && r.progress < 1).sort((a, b) => b.added_time - a.added_time);

/** Until it is whole at the speed it has now, or null when it gets nothing. */
export const secondsLeft = ({ progress, total_size, download_rate }: Torrent) =>
  download_rate > 0 ? ((1 - progress) * total_size) / download_rate : null;
