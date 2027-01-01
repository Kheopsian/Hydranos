import { signal } from "@preact/signals";
import { api, ApiError, fileAt, send } from "../api/client";
import { addFiles, adding, type Choice, nameOf, unfolded } from "./add";

/** A magnet whose files are looked for, before it is added. */
export interface Preview {
  link: string;
  name: string;
  /** Why they cannot be shown. */
  failed?: string;
}
interface Told {
  info_hash: string;
  state: "resolving" | "failed" | "ready";
  name?: string;
  error?: string;
}

/** Those of the open Add window. */
export const previews = signal<readonly Preview[]>([]);

const EVERY_MS = 1500;
/** The daemon gives up by itself after three minutes. One that stopped answering does not. */
const TRIES = 150;

const isMagnet = (link: string) => /^magnet:/i.test(link);
export const canShow = (links: readonly string[]) => links.some((link) => isMagnet(link) && !previews.value.some((p) => p.link === link && !p.failed));

const held = (link: string) => previews.value.find((p) => p.link === link);
const drop = (link: string) => (previews.value = previews.value.filter((p) => p.link !== link));
const path = (hash: string) => `/api/magnets/preview/${hash}`;
/** What the daemon calls those that run, to stop them. */
const hashes = new Map<Preview, string>();

async function look(mine: Preview, { category, engine }: Choice, found: (link: string) => void): Promise<void> {
  const { link } = mine;
  const wanted = () => held(link) === mine;
  const stop = (hash: string) => void send("DELETE", path(hash)).catch(() => {});
  try {
    let told = await send<Told>("POST", "/api/magnets/preview", { magnet_uri: link, category, engine });
    if (!wanted()) return stop(told.info_hash);
    hashes.set(mine, told.info_hash);
    for (let tries = 0; told.state === "resolving" && tries < TRIES; tries++) {
      await new Promise((then) => setTimeout(then, EVERY_MS));
      if (!wanted()) return;
      try {
        told = await api<Told>(path(told.info_hash));
      } catch (e) {
        // A reading can be missed. What is gone does not come back.
        if (e instanceof ApiError && e.status < 500) throw e;
      }
    }
    if (told.state !== "ready") throw new Error(told.error ?? "");
    const torrent = await fileAt(`${path(told.info_hash)}/torrent`);
    if (!wanted()) return;
    drop(link);
    // From here it is a file like those dropped in the window.
    found(link);
    // Two of the same name and size are told apart by their date, here made of the hash.
    const lastModified = parseInt(told.info_hash.slice(0, 12), 16);
    const read = addFiles([new File([torrent], `${told.name || mine.name}.torrent`, { lastModified })]);
    // Its files were asked for.
    unfolded.value = adding.value?.find((f) => f.file.lastModified === lastModified)?.id ?? null;
    await read;
  } catch (e) {
    const failed = e instanceof Error ? e.message : String(e);
    if (wanted()) previews.value = previews.value.map((p) => (p === mine ? { ...p, failed } : p));
  } finally {
    hashes.delete(mine);
  }
}

/** Look for the files of the magnets among these links. Each leaves the field once it is a file. */
export function showFiles(links: readonly string[], choice: Choice, found: (link: string) => void): void {
  for (const link of new Set(links.filter(isMagnet))) {
    const old = held(link);
    if (old && !old.failed) continue;
    drop(link);
    const mine: Preview = { link, name: nameOf(link) };
    previews.value = [...previews.value, mine];
    void look(mine, choice, found);
  }
}

export function stopPreview(preview: Preview): void {
  const hash = hashes.get(preview);
  drop(preview.link);
  if (hash) void send("DELETE", path(hash)).catch(() => {});
}

/** The window closes. What is being added takes over its preview, which then must not be stopped. */
export function leavePreviews(adding = false): void {
  if (adding) previews.value = [];
  else previews.value.forEach(stopPreview);
}
