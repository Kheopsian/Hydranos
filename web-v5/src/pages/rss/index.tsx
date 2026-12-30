import { useSignal } from "@preact/signals";
import { useEffect, useRef } from "preact/hooks";
import { count, moment } from "../../format";
import { t } from "../../i18n";
import { every } from "../../state/drain";
import { readLabels } from "../../state/labels";
import { byFolder, type Feed, readRss, refreshAll, rss, rssFailed, shownPath, splitPath } from "../../state/rss";
import { useSaving } from "../../ui/saving";
import { Articles } from "./articles";
import { DeleteFeed, FeedDialog } from "./feed";

const BUTTON =
  "h-11 cursor-pointer rounded-lg border border-line-strong px-3 text-[0.8125rem] font-semibold hover:bg-raised aria-disabled:cursor-default aria-disabled:opacity-60 md:h-8.5";
const LOOK_MS = 15_000;
/** While a feed is being fetched. */
const SOON_MS = 1500;

export function Rss() {
  useEffect(() => every(readRss, LOOK_MS), []);
  useEffect(() => void readLabels(), []);
  const known = rss.value;
  const unread = known?.feeds.reduce((sum, f) => sum + f.unread, 0) ?? 0;
  const loading = known?.feeds.some((f) => f.loading);
  useEffect(() => {
    if (loading) return every(readRss, SOON_MS);
  }, [loading]);

  const open = useSignal<number | null>(null);
  const asking = useSignal<{ about: "edit" | "delete"; feed: Feed } | "new" | null>(null);
  const all = useSaving();
  const page = useRef<HTMLDivElement>(null);
  const feed = known?.feeds.find((f) => f.id === open.value);

  /** Back to the row of what was open. */
  const close = () => {
    const id = open.value;
    open.value = null;
    setTimeout(() => (page.current?.querySelector<HTMLElement>(`[data-id="${id}"]`) ?? page.current?.querySelector<HTMLElement>("[data-new]"))?.focus());
  };
  return (
    <div ref={page} class="flex items-start gap-4">
      <div class={`flex min-w-0 flex-1 flex-col gap-3 ${feed ? "lg:max-w-88 wide:max-w-92" : ""}`}>
        <div class="flex flex-wrap items-center gap-2">
          <p class="min-w-0 flex-1 text-[0.8125rem] text-muted">
            {known && [t("rss.count", { count: known.feeds.length, n: count(known.feeds.length) }), unread > 0 && t("rss.unread_n", { count: unread, n: count(unread) })].filter(Boolean).join(", ")}
          </p>
          {known?.enabled && known.feeds.length > 0 && (
            <button type="button" aria-disabled={all.busy.value} onClick={() => void all.run(refreshAll)} class={BUTTON}>
              {t("rss.refresh_all")}
            </button>
          )}
          <button type="button" data-new onClick={() => (asking.value = "new")} class={BUTTON}>
            {t("rss.new_feed")}
          </button>
        </div>
        {known && !known.enabled && <p class="rounded-lg bg-raised px-4 py-3 text-[0.8125rem]">{t("rss.off")}</p>}
        {rssFailed.value && (
          <p role="status" class="text-[0.8125rem] text-bad">
            {t(known ? "rss.stale" : "rss.unread")}
          </p>
        )}
        {all.failed.value && (
          <p role="alert" class="text-[0.8125rem] text-bad wrap-anywhere">
            {t("rss.not_refreshed", { reason: all.reason.value })}
          </p>
        )}
        {known ? (
          known.feeds.length ? (
            <Feeds feeds={known.feeds} here={open.value} onOpen={(id) => (open.value = id)} />
          ) : (
            <p class="rounded-xl border border-line bg-surface px-4 py-12 text-center text-muted">{t("rss.empty")}</p>
          )
        ) : (
          !rssFailed.value && <div aria-busy="true" class="h-60 animate-pulse rounded-xl border border-line bg-surface" />
        )}
      </div>
      {feed && known && (
        <Articles
          key={feed.id}
          feed={feed}
          enabled={known.enabled}
          onEdit={() => (asking.value = { about: "edit", feed })}
          onDelete={() => (asking.value = { about: "delete", feed })}
          onClose={close}
        />
      )}
      {asking.value === "new" || (asking.value && asking.value.about === "edit") ? (
        <FeedDialog
          feed={asking.value === "new" ? null : asking.value.feed}
          onClose={(saved) => {
            const isNew = asking.value === "new";
            asking.value = null;
            if (saved && isNew) open.value = saved.id;
          }}
        />
      ) : (
        asking.value && (
          <DeleteFeed
            feed={asking.value.feed}
            onClose={(done) => {
              asking.value = null;
              // The question gives the focus back first.
              if (done) setTimeout(close);
            }}
          />
        )
      )}
    </div>
  );
}

function Feeds({ feeds, here, onOpen }: { feeds: readonly Feed[]; here: number | null; onOpen: (id: number) => void }) {
  return (
    <>
      {byFolder(feeds).map(([folder, mine]) => (
        <section key={folder} aria-label={folder || t("rss.feeds")} class="overflow-hidden rounded-xl border border-line bg-surface">
          {folder && <h2 class="bg-raised px-4 py-1.5 text-xs font-semibold wrap-anywhere">{shownPath(folder)}</h2>}
          <ul>
            {mine.map((feed) => (
              <Line key={feed.id} feed={feed} here={here === feed.id} onOpen={() => onOpen(feed.id)} />
            ))}
          </ul>
        </section>
      ))}
    </>
  );
}

/** How its last fetch went. */
export function state(feed: Feed): { text: string; bad?: boolean } {
  if (feed.loading) return { text: t("rss.loading") };
  if (feed.blocked) return { text: t("rss.blocked", { reason: feed.blocked }), bad: true };
  // Its address changed: an error is about the one before.
  if (!feed.last_refresh) return { text: t("rss.never") };
  const time = moment(feed.last_refresh);
  if (feed.last_error) return { text: t("rss.failed", { time, reason: feed.last_error }), bad: true };
  return { text: t("rss.fetched", { time }) };
}

function Line({ feed, here, onOpen }: { feed: Feed; here: boolean; onOpen: () => void }) {
  const now = state(feed);
  return (
    <li class={`border-t border-line first:border-t-0 ${here ? "bg-accent/20" : "hover:bg-raised/50"}`}>
      <button
        type="button"
        data-id={feed.id}
        aria-current={here || undefined}
        onClick={onOpen}
        class="flex w-full cursor-pointer items-center gap-3 px-4 py-2.5 text-left text-xs text-muted -outline-offset-2"
      >
        <span class="min-w-0 flex-1">
          <span class="block truncate text-sm font-semibold text-text">{splitPath(feed.path).name}</span>
          <span class={`line-clamp-2 wrap-anywhere ${now.bad ? "text-bad" : ""}`}>{now.text}</span>
        </span>
        <span class={`shrink-0 tabular-nums ${feed.unread ? "font-semibold text-text" : ""}`}>
          {feed.unread ? t("rss.unread_n", { count: feed.unread, n: count(feed.unread) }) : t(feed.articles ? "rss.all_read" : "rss.no_article")}
        </span>
      </button>
    </li>
  );
}
