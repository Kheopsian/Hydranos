import { useSignal } from "@preact/signals";
import { ChevronLeft, Search as Glass, SearchX, X } from "lucide-preact";
import { useEffect, useId, useLayoutEffect, useRef } from "preact/hooks";
import { api } from "../api/client";
import type { Role, Torrent, TorrentPage } from "../api/types";
import { bytes, count, decimal } from "../format";
import { t } from "../i18n";
import { activity } from "../state/activity";
import { libraries } from "../state/libraries";
import { mask } from "../state/private";
import { linkTo, openTorrent, page } from "../state/route";
import { ROLES } from "../state/roles";
import { torrentSearch } from "../state/search";
import { MarkIcon } from "../ui/torrents/mark";

const search = torrentSearch((role, query) => api<TorrentPage>(`/api/${role}/page?${query}`));

/** Without a row, all the matches of the role. */
type Hit = { role: Role; row?: Torrent };

/** What the arrow keys walk through, in the order it is drawn. */
function hits(): Hit[] {
  const found = search.found.value;
  if (!found) return [];
  return ROLES.flatMap((role) => {
    const { rows, filtered } = found[role];
    return [...rows.map((row): Hit => ({ role, row })), ...(filtered > rows.length ? [{ role }] : [])];
  });
}

/** Open the torrent, or list every match. */
function go({ role, row }: Hit) {
  if (!row) libraries[role].list.filterBy([{ field: "search", value: search.found.value?.text ?? "" }]);
  const torrent = row && { hash: row.info_hash, agent: row.agent };
  if (torrent && page.peek() === role) openTorrent(torrent);
  else location.hash = linkTo(role, torrent);
}

const TINT = { race: "text-race", hoard: "text-hoard" } as const;

/** A box, and the matches under it: a list the arrow keys move in. */
function Finder({ leave, page }: { leave: () => void; page?: boolean }) {
  const id = useId();
  const input = useRef<HTMLInputElement>(null);
  const at = useSignal(0);
  /** In the header, the list is there only while the box is used. */
  const used = useSignal(false);
  const all = hits();
  const text = search.text.value.trim();
  const found = search.found.value;
  const now = all[at.value] ? at.value : 0;
  // Other matches than those the arrows moved in.
  useLayoutEffect(() => void (at.value = 0), [found]);

  const choose = (hit: Hit) => {
    go(hit);
    search.type("");
    leave();
  };
  const keys = (e: KeyboardEvent) => {
    if (e.isComposing) return;
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      if (!all.length) return;
      at.value = (now + (e.key === "ArrowDown" ? 1 : all.length - 1)) % all.length;
      document.getElementById(`${id}-${at.value}`)?.scrollIntoView({ block: "nearest" });
    } else if (e.key === "Enter") {
      const hit = all[now];
      // Not a match of an older text, still shown while the new one is searched.
      if (hit && found?.text === text) choose(hit);
    } else if (e.key === "Escape") {
      e.preventDefault();
      if (search.text.value) search.type("");
      else leave();
    }
  };

  const group = (role: Role) => {
    const page = found?.[role];
    if (!page?.rows.length) return null;
    const some = page.filtered > page.rows.length;
    return (
      <div role="group" aria-labelledby={`${id}-${role}`} class="py-1">
        <p id={`${id}-${role}`} class={`px-3.5 py-1.5 text-[0.8125rem] font-semibold ${TINT[role]}`}>
          {t(role === "race" ? "nav.race" : "nav.hoard")}{" "}
          <span class="pl-1 font-normal text-muted">
            {some
              ? t("search.some", { shown: count(page.rows.length), n: count(page.filtered) })
              : count(page.filtered)}
          </span>
        </p>
        {all.map((hit, i) => {
          if (hit.role !== role) return null;
          return (
            <div
              key={i}
              id={`${id}-${i}`}
              role="option"
              aria-selected={i === now}
              // The box keeps the focus.
              onPointerDown={(e) => e.preventDefault()}
              onPointerMove={() => (at.value = i)}
              onClick={() => choose(hit)}
              class={`flex min-h-11 cursor-pointer items-center gap-2.5 px-3.5 py-1 ${i === now ? "bg-accent/20" : ""}`}
            >
              {hit.row ? (
                <>
                  <MarkIcon mark={activity(hit.row).mark} size={14} />
                  <span class="min-w-0 flex-1">
                    <span class="block truncate font-semibold">{mask.name(hit.row.name)}</span>
                    <span class="block truncate text-xs text-muted">
                      {t("torrent.size_ratio", {
                        size: bytes(hit.row.total_size),
                        ratio: decimal(hit.row.ratio),
                      })}
                    </span>
                  </span>
                </>
              ) : (
                <span class="text-[0.8125rem] font-semibold text-accent">
                  {t(role === "race" ? "search.all_race" : "search.all_hoard", { n: count(page.filtered) })}
                </span>
              )}
            </div>
          );
        })}
      </div>
    );
  };

  const open = (page || used.value) && text.length > 0 && (found !== null || search.failed.value || search.waiting.value);
  return (
    <div class={page ? "flex h-full flex-col" : "relative"}>
      <div class={page ? "flex h-14 shrink-0 items-center border-b border-line pr-4" : ""}>
        {page && (
          <button
            type="button"
            aria-label={t("search.back")}
            onClick={leave}
            class="flex h-14 w-13 shrink-0 cursor-pointer items-center justify-center text-muted"
          >
            <ChevronLeft size={22} aria-hidden="true" />
          </button>
        )}
        <div class="flex h-9 flex-1 items-center rounded-lg border border-line-strong bg-surface text-muted focus-within:outline-2 focus-within:outline-accent max-lg:h-10">
          <input
            ref={input}
            role="combobox"
            aria-label={t("search.label")}
            aria-expanded={open}
            aria-controls={`${id}-list`}
            aria-activedescendant={open && all.length ? `${id}-${now}` : undefined}
            aria-autocomplete="list"
            aria-keyshortcuts={page ? undefined : "/"}
            data-search={page ? undefined : ""}
            placeholder={t("search.label")}
            autocomplete="off"
            autocapitalize="none"
            spellcheck={false}
            enterkeyhint="search"
            autofocus={page}
            value={search.text.value}
            onInput={(e) => {
              at.value = 0;
              search.type(e.currentTarget.value);
            }}
            onKeyDown={keys}
            onFocus={() => (used.value = true)}
            onBlur={() => (used.value = false)}
            class="h-full min-w-0 flex-1 bg-transparent px-3 text-base text-text outline-none placeholder:text-muted lg:text-[0.8125rem]"
          />
          {search.text.value ? (
            <button
              type="button"
              aria-label={t("search.clear")}
              onPointerDown={(e) => e.preventDefault()}
              onClick={() => {
                search.type("");
                input.current?.focus();
              }}
              class="flex h-full w-10 cursor-pointer items-center justify-center hover:text-text"
            >
              <X size={15} aria-hidden="true" />
            </button>
          ) : (
            <span class="flex items-center gap-2 pr-2" aria-hidden="true">
              <Glass size={16} />
              {!page && <kbd class="rounded bg-line px-1.5 font-sans text-xs text-text">/</kbd>}
            </span>
          )}
        </div>
      </div>
      <div
        id={`${id}-list`}
        role="listbox"
        aria-label={t("search.label")}
        aria-busy={search.waiting.value}
        // A press on the scrollbar must not close the list.
        onPointerDown={(e) => e.preventDefault()}
        hidden={!open}
        class={
          page
            ? "min-h-0 flex-1 overflow-y-auto"
            : "absolute top-full right-0 z-30 mt-1.5 max-h-[70dvh] w-130 overflow-y-auto rounded-xl border border-line-strong bg-raised shadow-lg"
        }
      >
        {search.failed.value ? (
          <p class="p-6 text-center text-muted">{t("search.failed")}</p>
        ) : !found ? (
          <p class="p-6 text-center text-muted">{t("search.waiting")}</p>
        ) : all.length ? (
          <div class={search.waiting.value ? "opacity-50" : ""}>
            {group("race")}
            {group("hoard")}
          </div>
        ) : (
          <div
            class={`flex flex-col items-center gap-1.5 p-6 text-center ${search.waiting.value ? "opacity-50" : ""}`}
          >
            <SearchX size={22} class="text-muted" aria-hidden="true" />
            <p class="max-w-full truncate font-semibold">{t("search.none", { text: found.text })}</p>
            <p class="text-[0.8125rem] text-muted">
              {t("search.where", { n: count(found.race.total + found.hoard.total) })}
            </p>
          </div>
        )}
      </div>
      <p role="status" class="sr-only">
        {open && search.failed.value && t("search.failed")}
        {open && found && !search.waiting.value && t("search.count", {
          count: found.race.filtered + found.hoard.filtered,
          n: count(found.race.filtered + found.hoard.filtered),
        })}
      </p>
    </div>
  );
}

const typing = (node: Element | null) =>
  node instanceof HTMLElement && (node.isContentEditable || node.matches("input, textarea, select"));

/** The box in the header, and below its width a button that opens it as a page. */
export function Search() {
  const sheet = useRef<HTMLDialogElement>(null);
  // The box is there before the page opens, so opening it gives it the focus.
  const open = () => sheet.current?.showModal();
  useEffect(() => {
    const slash = (e: KeyboardEvent) => {
      if (e.key !== "/" || e.ctrlKey || e.metaKey || e.altKey) return;
      if (typing(document.activeElement) || document.querySelector("dialog[open]")) return;
      e.preventDefault();
      const box = document.querySelector<HTMLInputElement>("[data-search]");
      if (box?.offsetParent) box.focus();
      else open();
    };
    document.addEventListener("keydown", slash);
    return () => document.removeEventListener("keydown", slash);
  }, []);
  return (
    <>
      <div class="hidden w-62 lg:block full:w-95">
        <Finder leave={() => (document.activeElement as HTMLElement | null)?.blur()} />
      </div>
      <button
        type="button"
        aria-label={t("search.label")}
        onClick={open}
        class="-mr-2 flex h-11 w-11 shrink-0 cursor-pointer items-center justify-center text-muted hover:text-text lg:hidden"
      >
        <Glass size={20} aria-hidden="true" />
      </button>
      <dialog
        ref={sheet}
        aria-label={t("search.label")}
        onClose={() => search.type("")}
        class="m-0 h-dvh max-h-none w-screen max-w-none bg-page text-text"
      >
        <Finder page leave={() => sheet.current?.close()} />
      </dialog>
    </>
  );
}
