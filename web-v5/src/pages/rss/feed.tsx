import { useSignal } from "@preact/signals";
import type { ComponentChildren } from "preact";
import { useId } from "preact/hooks";
import { count } from "../../format";
import { t } from "../../i18n";
import { isPrivate, mask } from "../../state/private";
import { type Feed, type FeedDraft, feedDraft, type FeedWrong, removeFeed, rss, saveFeed, feedName, wrongFeed } from "../../state/rss";
import { Dialog, DialogButton } from "../../ui/dialog";
import { useSaving } from "../../ui/saving";
import { TextInput } from "../../ui/text-input";

/** Adds a feed, or changes one. */
export function FeedDialog({ feed, onClose }: { feed: Feed | null; onClose: (saved: Feed | null) => void }) {
  const known = rss.value;
  const least = known?.min_refresh_secs ?? 300;
  const draft = useSignal<FeedDraft>(feedDraft(feed, known?.default_refresh_secs ?? 1800));
  const tried = useSignal(false);
  const { busy, failed, reason, run } = useSaving();
  const id = useId();
  const wrong = tried.value ? wrongFeed(draft.value, !feed, least) : null;
  const set = (part: Partial<FeedDraft>) => (draft.value = { ...draft.value, ...part });
  const field = (name: FeedWrong) => ({ id: `${id}-${name}`, invalid: wrong === name, describedby: `${id}-${name}-hint` });

  const save = async () => {
    tried.value = true;
    const first = wrongFeed(draft.value, !feed, least);
    if (first) return document.getElementById(`${id}-${first}`)?.focus();
    let saved: Feed | null = null;
    if (await run(async () => (saved = await saveFeed(draft.value, feed)))) onClose(saved);
  };
  const { url, name, folder, every } = draft.value;
  return (
    <Dialog
      title={feed ? t("rss.edit_title", { name: feedName(feed.path) }) : t("rss.new_feed")}
      onClose={() => onClose(null)}
      footer={
        <>
          <DialogButton tone="plain" onClick={() => onClose(null)}>
            {t("common.cancel")}
          </DialogButton>
          <DialogButton tone="main" busy={busy.value} onClick={() => void save()}>
            {t(feed ? "cat.save" : "rss.add_feed")}
          </DialogButton>
        </>
      }
    >
      <form
        class="flex flex-col gap-4 text-[0.8125rem]"
        onSubmit={(e) => {
          e.preventDefault();
          void save();
        }}
      >
        <Row id={`${id}-url`} label={t("rss.url")} hint={t(wrong === "url" ? "rss.wrong_url" : "rss.url_hint")} bad={wrong === "url"}>
          <TextInput {...field("url")} autofocus value={url} onInput={(url) => set({ url })} />
        </Row>
        <p class="-mt-2 text-xs text-muted">
          {t("rss.torznab")}{" "}
          <a href="https://github.com/Kheopsian/Hydranos/blob/main/docs/RSS-FEEDS.md" target="_blank" rel="noopener noreferrer" class="py-2 font-semibold text-accent hover:underline">
            {t("rss.guide")}
          </a>
        </p>
        <div class="grid gap-4 md:grid-cols-2">
          <Row id={`${id}-name`} label={t("cat.name")} hint={t(wrong === "name" ? "rss.wrong_name" : feed ? "rss.name_hint" : "rss.name_hint_new")} bad={wrong === "name"}>
            <TextInput {...field("name")} value={name} onInput={(name) => set({ name })} />
          </Row>
          <Row id={`${id}-path`} label={t("rss.folder")} hint={t(wrong === "path" ? "rss.wrong_folder" : "rss.folder_hint")} bad={wrong === "path"}>
            <input
              id={`${id}-path`}
              list={`${id}-folders`}
              aria-invalid={wrong === "path"}
              aria-describedby={`${id}-path-hint`}
              autocomplete="off"
              value={folder}
              onInput={(e) => set({ folder: e.currentTarget.value })}
              class="h-11 w-full min-w-0 rounded-md border border-line-strong bg-page px-2.5 text-base aria-invalid:border-bad md:h-8 md:text-[0.8125rem]"
            />
            <datalist id={`${id}-folders`}>
              {!isPrivate.value && known?.folders.map((path) => (
                <option key={path} value={path} />
              ))}
            </datalist>
          </Row>
        </div>
        <Row id={`${id}-every`} label={t("rss.every")} hint={t(wrong === "every" ? "rss.wrong_every" : "rss.every_hint", { n: count(least / 60) })} bad={wrong === "every"}>
          <TextInput {...field("every")} decimal value={every} onInput={(every) => set({ every })} class="w-28 text-right tabular-nums" />
        </Row>
        {failed.value && (
          <p role="alert" class="text-bad wrap-anywhere">
            {t("cat.not_saved", { reason: reason.value })}
          </p>
        )}
        {/* Enter in a field saves. */}
        <button type="submit" hidden />
      </form>
    </Dialog>
  );
}

function Row(props: { id: string; label: string; hint: string; bad: boolean; children: ComponentChildren }) {
  return (
    <div class="flex min-w-0 flex-col items-start gap-1">
      <label for={props.id} class="font-semibold">
        {props.label}
      </label>
      {props.children}
      <p id={`${props.id}-hint`} class={`text-xs ${props.bad ? "text-bad" : "text-muted"}`}>
        {props.hint}
      </p>
    </div>
  );
}

export function DeleteFeed({ feed, onClose }: { feed: Feed; onClose: (done: boolean) => void }) {
  const { busy, failed, reason, run } = useSaving();
  const used = rss.value?.rules.filter((r) => r.affectedFeeds.includes(feed.url)).map((r) => r.name) ?? [];
  return (
    <Dialog
      title={t("rss.delete_title", { name: feedName(feed.path) })}
      onClose={() => onClose(false)}
      footer={
        <>
          <DialogButton tone="plain" autofocus onClick={() => onClose(false)}>
            {t("common.cancel")}
          </DialogButton>
          <DialogButton tone="danger" busy={busy.value} onClick={async () => (await run(() => removeFeed(feed.id))) && onClose(true)}>
            {t("rss.delete")}
          </DialogButton>
        </>
      }
    >
      <p>{t("rss.delete_body")}</p>
      {used.length > 0 && <p class="pt-2 wrap-anywhere">{t("rss.delete_rules", { count: used.length, names: used.map(mask.title).join(", ") })}</p>}
      {failed.value && (
        <p role="alert" class="pt-3 text-bad wrap-anywhere">
          {t("rss.not_deleted", { reason: reason.value })}
        </p>
      )}
    </Dialog>
  );
}
