import { ListFilter, X } from "lucide-preact";
import { useRef } from "preact/hooks";
import { count } from "../../../format";
import { t } from "../../../i18n";
import type { TorrentList } from "../../../state/list";
import { Groups } from "./choices";
import { groups } from "./groups";

/** The filters on a phone: a button, and a page of its own behind it. */
export function FilterSheet({ list }: { list: TorrentList }) {
  const sheet = useRef<HTMLDialogElement>(null);
  const close = () => sheet.current?.close();
  const kept = list.filtered.value;
  return (
    <>
      <button
        type="button"
        onClick={() => sheet.current?.showModal()}
        class="flex h-9 shrink-0 cursor-pointer items-center gap-2 rounded-full border border-line-strong px-3.5 text-[0.8125rem] font-semibold text-muted"
      >
        <ListFilter size={14} aria-hidden="true" />
        {t("filter.title")}
      </button>
      <dialog
        ref={sheet}
        aria-label={t("filter.title")}
        class="m-0 h-dvh max-h-none w-screen max-w-none flex-col bg-page text-text open:flex"
      >
        <header class="flex h-14 shrink-0 items-center justify-between border-b border-line pl-4">
          <h1 class="text-lg font-semibold">{t("filter.title")}</h1>
          <button
            type="button"
            aria-label={t("filter.close")}
            onClick={close}
            class="flex h-14 w-14 cursor-pointer items-center justify-center text-muted"
          >
            <X size={20} aria-hidden="true" />
          </button>
        </header>
        <div class="flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto px-2 py-3">
          <Groups list={list} groups={groups(list.facets.value, list.filters.value)} />
        </div>
        <footer class="flex shrink-0 gap-2 border-t border-line bg-raised px-4 py-2">
          <button
            type="button"
            onClick={() => list.filterBy([])}
            class="h-11 cursor-pointer rounded-lg border border-line-strong px-3.5 font-semibold"
          >
            {t("filter.clear")}
          </button>
          <button
            type="button"
            onClick={close}
            class="h-11 flex-1 cursor-pointer rounded-lg bg-accent font-semibold text-on-accent tabular-nums"
          >
            {t("filter.show", { n: kept === null ? "" : count(kept) })}
          </button>
        </footer>
      </dialog>
    </>
  );
}
