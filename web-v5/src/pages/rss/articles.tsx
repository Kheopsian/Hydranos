import { useSignal } from "@preact/signals";
import { useEffect, useRef } from "preact/hooks";
import { bytes, count, moment } from "../../format";
import { t } from "../../i18n";
import { categories } from "../../state/labels";
import { inOrder } from "../../state/order";
import { addArticle, type Article, type Feed, markRead, readArticles, refresh, shownPath, webLink } from "../../state/rss";
import { useSaving } from "../../ui/saving";
import { Side } from "../../ui/side";
import { state } from "./index";

const BUTTON =
  "h-11 cursor-pointer rounded-lg border border-line-strong px-3 text-[0.8125rem] font-semibold hover:bg-raised aria-disabled:cursor-default aria-disabled:opacity-60 md:h-8.5";
const FIRST = 50;

/** What a feed holds, and what became of it. */
export function Articles(props: { feed: Feed; enabled: boolean; onEdit: () => void; onDelete: () => void; onClose: () => void }) {
  const { feed, enabled } = props;
  const known = useSignal<readonly Article[] | null>(null);
  const unread = useSignal(false);
  const most = useSignal(FIRST);
  /** Where one added by hand goes. */
  const category = useSignal("");
  const only = useSignal(false);
  const doing = useSaving();
  const order = useRef(inOrder()).current;
  const read = async () => {
    const isNewer = order.begin();
    try {
      const got = await readArticles(feed.id);
      if (!isNewer()) return;
      known.value = got;
      unread.value = false;
    } catch {
      if (isNewer()) unread.value = true;
    }
  };
  // Anything that changes one of its articles changes one of these.
  useEffect(() => void read(), [feed.last_refresh, feed.articles, feed.unread, feed.loading]);

  const now = state(feed);
  const shown = known.value?.filter((a) => !only.value || !a.read) ?? [];
  return (
    <Side
      title={shownPath(feed.path)}
      about={[feed.url_masked, feed.title].filter(Boolean).join(" · ")}
      roomy
      onClose={props.onClose}
      footer={
        <>
          <button type="button" onClick={props.onDelete} class={`${BUTTON} mr-auto`}>
            {t("rss.delete")}
          </button>
          <button type="button" onClick={props.onEdit} class={BUTTON}>
            {t("rss.edit")}
          </button>
          {/* It stays when all are read: it has the focus. */}
          <button type="button" aria-disabled={doing.busy.value || !feed.unread} onClick={() => feed.unread && void doing.run(() => markRead(feed.id))} class={BUTTON}>
            {t("rss.mark_read")}
          </button>
          {enabled && (
            <button type="button" aria-disabled={doing.busy.value || feed.loading} onClick={() => !feed.loading && void doing.run(() => refresh(feed.id))} class={BUTTON}>
              {t("rss.refresh")}
            </button>
          )}
        </>
      }
    >
      <div class="flex flex-col gap-3 text-[0.8125rem]">
        <p class={`wrap-anywhere ${now.bad ? "text-bad" : "text-muted"}`}>
          {now.text} {t("rss.checked_every", { n: count(Math.round(feed.refresh_secs / 60)) })}
        </p>
        {doing.failed.value && (
          <p role="alert" class="text-bad wrap-anywhere">
            {t("rss.not_done", { reason: doing.reason.value })}
          </p>
        )}
        {unread.value && <p role="status" class="text-bad">{t("rss.articles_unread")}</p>}
        {known.value && known.value.length > 0 && (
          <div class="flex flex-wrap items-center gap-x-4 gap-y-2">
            <label class="flex h-11 cursor-pointer items-center gap-2 md:h-8">
              <input type="checkbox" checked={only.value} onChange={(e) => (only.value = e.currentTarget.checked)} class="size-4 accent-accent" />
              {t("rss.only_unread")}
            </label>
            {enabled && (
              <label class="flex min-w-0 items-center gap-2 md:ml-auto">
                {t("rss.add_to")}
                <select
                  value={category.value}
                  onChange={(e) => (category.value = e.currentTarget.value)}
                  class="h-11 min-w-0 cursor-pointer rounded-md border border-line-strong bg-page px-2.5 text-base md:h-8 md:text-[0.8125rem]"
                >
                  <option value="">{t("filter.no_category")}</option>
                  {categories.value?.map((c) => (
                    <option key={c.name} value={c.name}>
                      {c.name}
                    </option>
                  ))}
                </select>
              </label>
            )}
          </div>
        )}
        {known.value ? (
          shown.length ? (
            <ul class="border-b border-line">
              {shown.slice(0, most.value).map((article) => (
                <Line key={article.guid} feed={feed} article={article} category={enabled ? category.value : null} onDone={read} />
              ))}
            </ul>
          ) : (
            <p class="py-8 text-center text-muted">{t(known.value.length ? "rss.none_unread" : "rss.no_article")}</p>
          )
        ) : (
          !unread.value && <div aria-busy="true" class="h-60 animate-pulse rounded-lg bg-raised" />
        )}
        {shown.length > most.value && (
          <button type="button" onClick={() => (most.value += 200)} class="h-11 cursor-pointer self-start font-semibold text-accent hover:underline md:h-8">
            {t("wf.more")}
          </button>
        )}
      </div>
    </Side>
  );
}

function became({ rule, at, outcome }: NonNullable<Article["taken"]>): { text: string; bad?: boolean } {
  const time = moment(at);
  const byHand = rule === "(manual)";
  const refused = /^refused: (.*)$/s.exec(outcome)?.[1];
  if (refused !== undefined) return { text: t(byHand ? "rss.refused" : "rss.refused_by", { rule, time, reason: refused }), bad: true };
  if (outcome === "already") return { text: t("rss.already", { time }) };
  return { text: t(byHand ? "rss.added" : "rss.added_by", { rule, time }) };
}

/** `category` is null when nothing can be added. */
function Line({ feed, article, category, onDone }: { feed: Feed; article: Article; category: string | null; onDone: () => Promise<void> }) {
  const { busy, failed, reason, run } = useSaving();
  const { title, taken } = article;
  const link = webLink(article.link);
  const about = [moment(article.date), article.size > 0 && bytes(article.size), article.category, article.author].filter(Boolean);
  const after = taken && became(taken);
  const add = async () => {
    await run(() => addArticle(feed.id, article.guid, category ?? ""));
    // Refused for good, it says so itself from now on.
    await onDone();
  };
  return (
    <li class="flex items-start gap-3 border-t border-line py-2.5">
      <div class="min-w-0 flex-1">
        <p class={`wrap-anywhere ${article.read ? "" : "font-semibold"}`}>
          {!article.read && <span role="img" aria-label={t("rss.is_unread")} class="mr-2 inline-block size-2 rounded-full bg-accent" />}
          {link ? (
            <a href={link} target="_blank" rel="noopener noreferrer" class="hover:underline">
              {title}
            </a>
          ) : (
            title
          )}
        </p>
        <p class="text-xs text-muted wrap-anywhere tabular-nums">{about.join(" · ")}</p>
        {after && <p class={`text-xs wrap-anywhere ${after.bad ? "text-bad" : "text-muted"}`}>{after.text}</p>}
        {failed.value && !after?.bad && (
          <p role="alert" class="text-xs text-bad wrap-anywhere">
            {t("rss.not_added", { reason: reason.value })}
          </p>
        )}
      </div>
      {category !== null && article.torrent_url && (
        <button type="button" aria-label={t("rss.add_named", { title })} aria-disabled={busy.value} onClick={() => void add()} class={BUTTON}>
          {t("rss.add")}
        </button>
      )}
    </li>
  );
}
