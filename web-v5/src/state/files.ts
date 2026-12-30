import { signal } from "@preact/signals";
import { api } from "../api/client";
import type { TorrentFile, TorrentFiles } from "../api/types";

interface Order {
  engine: string;
  file_priorities: number[];
  complete: boolean;
}

/** The files of one copy of a torrent, and what can be asked for one of them. */
export function torrentFiles(hash: string, engine: string) {
  const at = `/api/torrents/${hash}`;
  const copy = `?engine=${encodeURIComponent(engine)}`;
  const read = signal<TorrentFiles | null>(null);
  const failed = signal(false);
  /** What came of the last thing asked, when it is not plain. */
  const said = signal<{ whole: true } | { error: string } | null>(null);
  /** An answer is dropped when something was asked since. */
  let turn = 0;
  let waiting = 0;
  let last = Promise.resolve();

  const load = async () => {
    if (waiting) return;
    const mine = ++turn;
    try {
      // The list is that of the first engine which has the torrent: the priorities are read for this one.
      const [list, { copies }] = await Promise.all([
        api<TorrentFiles>(`${at}/files${copy}`),
        api<{ copies: Order[] }>(`${at}/download-order${copy}`),
      ]);
      if (mine !== turn) return;
      const order = copies.find((c) => c.engine === engine);
      read.value = {
        complete: order?.complete ?? list.complete,
        files: list.files.map((f) => ({ ...f, priority: order?.file_priorities[f.index] ?? f.priority })),
      };
      failed.value = false;
    } catch {
      if (mine === turn) failed.value = true;
    }
  };

  /** One after the other: the arrow keys go through the priorities. */
  const ask = (path: string, body: object) => {
    turn++;
    waiting++;
    said.value = null;
    last = last.then(async () => {
      try {
        const answer = await api<{ scope?: string }>(`${at}/${path}${copy}`, {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(body),
        });
        if (answer.scope === "torrent") said.value = { whole: true };
      } catch (e) {
        said.value = { error: e instanceof Error ? e.message : String(e) };
      }
      waiting--;
      await load();
    });
    return last;
  };
  const change = (index: number, next: Partial<TorrentFile>) => {
    if (read.value)
      read.value = { ...read.value, files: read.value.files.map((f) => (f.index === index ? { ...f, ...next } : f)) };
  };

  return {
    read,
    failed,
    said,
    load,
    setPriority(index: number, priority: number) {
      change(index, { priority });
      return ask("download-order", { file_ids: [index], priority });
    },
    recheck: (index: number) => ask("files/recheck", { index }),
    /** Something is still to come, whatever the torrent does. */
    due: () => !read.value || failed.value || read.value.files.some((f) => f.checking),
  };
}
export type FileList = ReturnType<typeof torrentFiles>;
