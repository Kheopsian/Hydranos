import { useSignal } from "@preact/signals";
import { useEffect, useRef } from "preact/hooks";
import { count, moment } from "../../format";
import { t } from "../../i18n";
import { every } from "../../state/drain";
import { readLabels } from "../../state/labels";
import { isPrivate } from "../../state/private";
import { byFolder, type Feed, readRss, refreshAll, rss, rssFailed, feedName, splitPath } from "../../state/rss";
import type { RssRule } from "../../state/rss-rules";
import { useSaving } from "../../ui/saving";
import { useUnsaved } from "../../ui/unsaved";
import { Articles } from "./articles";
import { DeleteFeed, FeedDialog } from "./feed";
import { DeleteRule, RuleEditor } from "./rule";
import { Rules } from "./rules";

const BUTTON =
  "h-11 cursor-pointer rounded-lg border border-line-strong px-3 text-[0.8125rem] font-semibold hover:bg-raised aria-disabled:cursor-default aria-disabled:opacity-60 md:h-8.5";
const LOOK_MS = 15_000;
/** While a feed is being fetched. */
const SOON_MS = 1500;

export function Rss() {
  useEffect(() => every(readRss, LOOK_MS), []);
  useEffect(() => every(readLabels, 60_000), []);
  const known = rss.value;
  const unread = known?.feeds.reduce((sum, f) => sum + f.unread, 0) ?? 0;
  const loading = known?.feeds.some((f) => f.loading);
  useEffect(() => {
    if (loading) return every(readRss, SOON_MS);
  }, [loading]);

  /** What is open beside the lists. A new rule has no name yet. */
  const open = useSignal<{ feed: number } | { rule: RssRule | null } | null>(null);
  const asking = useSignal<{ about: "edit" | "delete"; feed: Feed } | "new" | null>(null);
  const deleting = useSignal<RssRule | null>(null);
  /** Said on the page, as the form is closed by then. */
  /** Told again at each drawing: private mode can change it. */
  const late = useSignal<(() => string) | null>(null);
  const all = useSaving();
  const page = useRef<HTMLDivElement>(null);
  const { setChanged, unlessKept, question } = useUnsaved();
  const at = open.value;
  const feed = at && "feed" in at ? known?.feeds.find((f) => f.id === at.feed) : undefined;
  const editing = at && "rule" in at ? at : null;
  const beside = feed || editing;
  const gone = deleting.value;

  const show = (next: NonNullable<typeof at>) => {
    const same = "feed" in next ? at && "feed" in at && at.feed === next.feed : editing && editing.rule?.name === next.rule?.name;
    if (same) return;
    late.value = null;
    unlessKept(() => (open.value = next));
  };
  /** Back to the row of what was open, or of what it is called now. */
  const close = (name = editing?.rule?.name) => {
    const id = at && "feed" in at ? String(at.feed) : null;
    open.value = null;
    setChanged(false);
    setTimeout(() => {
      const rows = [...(page.current?.querySelectorAll<HTMLElement>(id ? "[data-id]" : "[data-rule]") ?? [])];
      const row = rows.find((r) => (id ? r.dataset.id === id : r.dataset.rule === name));
      (row ?? page.current?.querySelector<HTMLElement>(id ? "[data-new]" : "[data-new-rule]"))?.focus();
    });
  };
  return (
    <div ref={page} class="flex items-start gap-4">
      <div class={`flex min-w-0 flex-1 flex-col gap-6 ${beside ? "lg:max-w-88 wide:max-w-92" : "wide:flex-row wide:items-start wide:gap-4"}`}>
        <section aria-label={t("rss.feeds")} class="flex w-full min-w-0 flex-1 flex-col gap-3">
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
              <Feeds feeds={known.feeds} here={feed?.id ?? null} onOpen={(id) => show({ feed: id })} />
            ) : (
              <p class="rounded-xl border border-line bg-surface px-4 py-12 text-center text-muted">{t("rss.empty")}</p>
            )
          ) : (
            !rssFailed.value && <div aria-busy="true" class="h-60 animate-pulse rounded-xl border border-line bg-surface" />
          )}
        </section>
        {known && (
          <section aria-label={t("rss.rules")} class="flex w-full min-w-0 flex-1 flex-col gap-3">
            <div class="flex flex-wrap items-center gap-2">
              <p class="min-w-0 flex-1 text-[0.8125rem] text-muted">
                {t("rss.rules_count", { count: known.rules.length, n: count(known.rules.length), on: count(known.rules.filter((r) => r.enabled).length) })}
              </p>
              <button type="button" data-new-rule onClick={() => show({ rule: null })} class={BUTTON}>
                {t("rss.new_rule")}
              </button>
            </div>
            {late.value && (
              <p role="alert" class="text-[0.8125rem] text-bad wrap-anywhere">
                {late.value()}
              </p>
            )}
            <Rules rules={known.rules} here={editing?.rule?.name ?? null} onOpen={(rule) => show({ rule })} />
          </section>
        )}
      </div>
      {feed && known && (
        <Articles
          key={feed.id}
          feed={feed}
          enabled={known.enabled}
          onEdit={() => (asking.value = { about: "edit", feed })}
          onDelete={() => (asking.value = { about: "delete", feed })}
          onClose={() => close()}
        />
      )}
      {editing && (
        <RuleEditor
          key={editing.rule?.name ?? ""}
          rule={editing.rule}
          onChanged={setChanged}
          onDelete={(rule) => (deleting.value = rule)}
          onLeave={() => unlessKept(() => close())}
          onSaved={close}
          onLate={(said) => (late.value = said)}
        />
      )}
      {asking.value === "new" || (asking.value && asking.value.about === "edit") ? (
        <FeedDialog
          feed={asking.value === "new" ? null : asking.value.feed}
          onClose={(saved) => {
            const isNew = asking.value === "new";
            asking.value = null;
            if (saved && isNew) show({ feed: saved.id });
          }}
        />
      ) : (
        asking.value && (
          <DeleteFeed
            feed={asking.value.feed}
            onClose={(done) => {
              asking.value = null;
              // The question gives the focus back first.
              if (done) setTimeout(() => close());
            }}
          />
        )
      )}
      {gone && (
        <DeleteRule
          rule={gone}
          onClose={(done) => {
            if (deleting.value?.name === gone.name) deleting.value = null;
            const now = open.value;
            // Another may be open by then.
            if (done && now && "rule" in now && now.rule?.name === gone.name) setTimeout(() => close(""));
          }}
        />
      )}
      {question}
    </div>
  );
}

function Feeds({ feeds, here, onOpen }: { feeds: readonly Feed[]; here: number | null; onOpen: (id: number) => void }) {
  return (
    <>
      {byFolder(feeds).map(([folder, mine]) => (
        <section key={folder} aria-label={feedName(folder) || t("rss.feeds")} class="overflow-hidden rounded-xl border border-line bg-surface">
          {folder && <h2 class="bg-raised px-4 py-1.5 text-xs font-semibold wrap-anywhere">{feedName(folder)}</h2>}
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
          <span class="block truncate text-sm font-semibold text-text">{isPrivate.value ? feedName(feed.path) : splitPath(feed.path).name}</span>
          <span class={`line-clamp-2 wrap-anywhere ${now.bad ? "text-bad" : ""}`}>{now.text}</span>
        </span>
        <span class={`shrink-0 tabular-nums ${feed.unread ? "font-semibold text-text" : ""}`}>
          {feed.unread ? t("rss.unread_n", { count: feed.unread, n: count(feed.unread) }) : t(feed.articles ? "rss.all_read" : "rss.no_article")}
        </span>
      </button>
    </li>
  );
}
