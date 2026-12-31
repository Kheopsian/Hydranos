import { useSignal } from "@preact/signals";
import { useEffect, useId } from "preact/hooks";
import { count } from "../../format";
import { t } from "../../i18n";
import { readTargets } from "../../state/categories";
import { every } from "../../state/drain";
import { isSource } from "../../state/ip-filter";
import { categories, readLabels, unread as labelsUnread } from "../../state/labels";
import { mask } from "../../state/private";
import { AlreadyWatched, dropFolder, pathOf, readWatched, saveFolder, watched, type WatchFolder, type WatchStatus } from "../../state/watch";
import { BUTTON } from "../../ui/button";
import { Folder } from "../../ui/folder";
import { useSaving } from "../../ui/saving";
import { Switch, Toggle } from "../../ui/switch";
import { Pick } from "../../ui/value-fields";
import { Ask, Block, Line } from "./list";

const EVERY_MS = 10_000;

export function Watch() {
  const unread = useSignal(false);
  /** The one being changed, or null for a new one. */
  const open = useSignal<{ was: WatchFolder | null } | null>(null);
  const { busy, failed, reason, run } = useSaving();
  useEffect(
    () =>
      every(async () => {
        if (busy.value) return;
        try {
          await readWatched();
          unread.value = false;
        } catch {
          unread.value = true;
        }
      }, EVERY_MS),
    [],
  );
  const now = watched.value;
  return (
    <div id="config-watch" class="scroll-mt-1">
      <Block
        title={t("watch.title")}
        about={t("watch.about", { count: now?.scan_every_secs ?? 10 })}
        actions={
          <button type="button" aria-disabled={!now} onClick={() => now && (open.value = { was: null })} class={BUTTON}>
            {t("watch.add")}
          </button>
        }
      >
        {unread.value && (
          <p role="alert" class="pb-2 text-bad">
            {t("watch.unread")}
          </p>
        )}
        <p role="alert" class="pb-2 text-bad wrap-anywhere empty:hidden">
          {failed.value ? t("ip.failed", { reason: reason.value }) : ""}
        </p>
        {now?.folders.map(({ folder, status }) => (
          <Line key={folder.path} name={mask.folder(folder.path)} about={<About folder={folder} status={status} />} busy={busy.value} onRemove={() => void run(() => dropFolder(folder.path))}>
            <Toggle
              name={t("watch.use", { name: mask.folder(folder.path) })}
              on={folder.enabled}
              onChange={(enabled) => void run(() => saveFolder(folder.path, { ...folder, enabled }))}
            />
            <button type="button" aria-label={t("watch.edit_this", { name: mask.folder(folder.path) })} onClick={() => (open.value = { was: folder })} class={BUTTON}>
              {t("watch.edit")}
            </button>
          </Line>
        ))}
        {now?.folders.length === 0 && <p class="border-t border-line py-3 text-muted">{t("watch.none")}</p>}
      </Block>
      {open.value && <Edit was={open.value.was} onClose={() => (open.value = null)} />}
    </div>
  );
}

function About({ folder, status }: { folder: WatchFolder; status: WatchStatus }) {
  return (
    <>
      <span class="block">
        {[
          t("watch.into", { name: mask.category(folder.category) }),
          folder.engine && t("watch.on", { name: folder.engine }),
          t(folder.paused ? "watch.stopped" : "watch.starts"),
          !folder.enabled && t("watch.off"),
        ]
          .filter(Boolean)
          .join(", ")}
      </span>
      {status.error && folder.enabled && <span class="block text-bad">{t("watch.failed", { reason: status.error })}</span>}
      <span class="block">
        {status.last_scan
          ? `${t("watch.added", { count: status.added, n: count(status.added) })}${status.refused ? `, ${t("watch.refused", { count: status.refused, n: count(status.refused) })}` : ""}, ${t("watch.seen", { count: status.files_seen, n: count(status.files_seen) })}`
          : folder.enabled && t("watch.waiting")}
      </span>
      {status.refused > 0 && status.last_refusal && <span class="block text-warn">{t("watch.last_refusal", { reason: status.last_refusal })}</span>}
    </>
  );
}

const NEW: WatchFolder = { path: "", category: "", engine: "", paused: false, enabled: true };

function Edit({ was, onClose }: { was: WatchFolder | null; onClose: () => void }) {
  const id = useId();
  const draft = useSignal<WatchFolder>(was ?? NEW);
  const wrong = useSignal<"path" | "category" | null>(null);
  const twice = useSignal(false);
  const engines = useSignal<readonly string[]>([]);
  const { busy, failed, reason, run } = useSaving();
  useEffect(() => {
    void readLabels();
    readTargets().then(
      ({ targets }) => (engines.value = targets.filter((x) => !x.node).map((x) => x.engine)),
      () => {},
    );
  }, []);
  const set = (part: Partial<WatchFolder>) => {
    draft.value = { ...draft.value, ...part };
    wrong.value = null;
    twice.value = failed.value = false;
  };
  const go = async () => {
    const folder = { ...draft.value, path: pathOf(draft.value.path) };
    // The same shapes as a file of the server.
    wrong.value = !isSource(folder.path) || /^https?:/i.test(folder.path) ? "path" : !folder.category ? "category" : null;
    if (wrong.value) return;
    const done = await run(() =>
      saveFolder(was?.path ?? null, folder).catch((e) => {
        twice.value = e instanceof AlreadyWatched;
        throw e;
      }),
    );
    if (done) onClose();
  };
  const { path, category, engine, paused } = draft.value;
  const said = wrong.value
    ? t(`watch.wrong_${wrong.value}`)
    : twice.value
      ? t("watch.twice")
      : failed.value
        ? t("ip.failed", { reason: reason.value })
        : labelsUnread.value
          ? t("watch.no_categories")
          : "";
  return (
    <Ask title={t(was ? "watch.edit_title" : "watch.add_title")} go={t(was ? "watch.save" : "watch.add")} busy={busy.value} wrong={said} onClose={onClose} onGo={go}>
      <div class="flex flex-col gap-1">
        <label for={id} class="font-semibold">
          {t("watch.folder")}
        </label>
        <Folder id={id} value={path} invalid={wrong.value === "path" || twice.value} autofocus onInput={(v) => set({ path: v })} />
        <p id={`${id}-hint`} class="text-xs text-muted">
          {t("watch.folder_hint")}
        </p>
      </div>
      <div class="flex flex-col gap-1">
        <p class="font-semibold">{t("watch.category")}</p>
        <Pick
          name={t("watch.category")}
          value={category || null}
          masked={mask.category}
          options={(categories.value ?? []).map((c) => ({ value: c.name, label: mask.category(c.name) }))}
          invalid={wrong.value === "category"}
          onChange={(v) => set({ category: v })}
        />
      </div>
      <div class="flex flex-col gap-1">
        <p class="font-semibold">{t("watch.engine")}</p>
        <Pick name={t("watch.engine")} value={engine} none={t("watch.engine_none")} options={engines.value.map((e) => ({ value: e, label: e }))} onChange={(v) => set({ engine: v })} />
      </div>
      <Switch label={t("watch.start")} hint={t("watch.start_hint")} on={!paused} onChange={(on) => set({ paused: !on })} />
    </Ask>
  );
}
