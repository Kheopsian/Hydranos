import { useSignal } from "@preact/signals";
import { Check, Minus } from "lucide-preact";
import type { ComponentChildren } from "preact";
import { useEffect } from "preact/hooks";
import { t } from "../../../i18n";
import { categories, readLabels, tags, unread } from "../../../state/labels";
import type { Selection, TorrentPicks } from "../../../state/selection";
import { run, tasks } from "../../../state/tasks";

const ITEM =
  "flex h-11 w-full cursor-pointer items-center gap-2 rounded-md px-2 text-left text-[0.8125rem] font-semibold hover:bg-raised disabled:cursor-default disabled:opacity-60 disabled:hover:bg-transparent aria-disabled:opacity-60 md:h-8";

/** Some have it: a press gives it to all. */
type Ticked = boolean | "mixed";

function Tick({ on }: { on: Ticked }) {
  const Icon = on === "mixed" ? Minus : Check;
  return (
    <span class="flex w-4 shrink-0 justify-center text-accent">
      {on !== false && <Icon size={15} aria-hidden="true" />}
    </span>
  );
}

function Loaded({ ready, children }: { ready: boolean; children: ComponentChildren }) {
  useEffect(() => void readLabels(), []);
  if (ready) return <>{children}</>;
  return unread.value ? (
    <div class="p-2 text-[0.8125rem]">
      <p class="text-muted">{t("label.unread")}</p>
      <button
        type="button"
        onClick={() => void readLabels()}
        class="cursor-pointer py-1 font-semibold text-accent hover:underline"
      >
        {t("common.retry")}
      </button>
    </div>
  ) : (
    <div aria-busy="true" class="h-24 animate-pulse rounded-md bg-raised" />
  );
}

/** The category all of them have, or undefined. */
function shared(now: Selection): string | undefined {
  if (now.by !== "rows") return undefined;
  const [first, ...others] = new Set([...now.rows.values()].map((r) => r.category));
  return others.length ? undefined : first;
}

/** One category for everything selected. */
export function CategoryChoice({ picks, close }: { picks: TorrentPicks; close: () => void }) {
  const moves = useSignal(false);
  const mine = shared(picks.now.value);
  const pick = async (name: string) => {
    const { value } = picks.now;
    const move_files = moves.value;
    close();
    const params = { category: name, move_files, allow_breaking_hardlinks: false };
    const started = await run("category", value, picks, params, name || t("filter.no_category"));
    // A moved torrent keeps its category until its files are there.
    if (started && !move_files) picks.relabel(value, () => ({ category: name }));
  };
  return (
    <Loaded ready={categories.value !== null}>
      <ul class="min-h-0 overflow-y-auto">
        {categories.value?.map(({ name, save_path, mode }) => (
          <li key={name}>
            <button type="button" title={save_path} onClick={() => void pick(name)} class={ITEM}>
              <Tick on={mine === name} />
              <span class="min-w-0 flex-1 truncate">{name}</span>
              {mine === name && <span class="sr-only">{t("label.current")}</span>}
              {moves.value && mode !== picks.view && (
                <span class="text-xs font-normal text-muted">{t("label.other_engine")}</span>
              )}
            </button>
          </li>
        ))}
        <li>
          {/* It has no folder to move the files to. */}
          <button type="button" disabled={moves.value} onClick={() => void pick("")} class={ITEM}>
            <Tick on={mine === ""} />
            {t("filter.no_category")}
          </button>
        </li>
      </ul>
      <label class="flex h-11 shrink-0 cursor-pointer items-center justify-between gap-2 border-t border-line px-2 pt-1 text-[0.8125rem] font-semibold md:h-9">
        {t("label.move_too")}
        <input
          type="checkbox"
          role="switch"
          checked={moves.value}
          onChange={(e) => (moves.value = e.currentTarget.checked)}
          class="relative h-[1.125rem] w-8 cursor-pointer appearance-none rounded-full bg-line-strong transition-colors before:absolute before:top-0.5 before:left-0.5 before:size-3.5 before:rounded-full before:bg-text before:transition-transform checked:bg-accent checked:before:translate-x-3.5 checked:before:bg-on-accent"
        />
      </label>
    </Loaded>
  );
}

/** Which of the selected torrents have a tag, as far as this page can tell. */
function ticked(picks: TorrentPicks, tag: string): Ticked {
  const now = picks.now.value;
  if (now.by === "rows") {
    const with_it = [...now.rows.values()].filter((r) => r.tags.includes(tag)).length;
    return with_it === 0 ? false : with_it === now.rows.size || "mixed";
  }
  const n = picks.list.facets.value?.tag[tag] ?? 0;
  // Counted without the tag filters, and with the torrents taken out by hand.
  const exact = !now.except.size && !now.filters.some((f) => f.field === "tag");
  return n === 0 ? false : (exact && n === now.matched) || "mixed";
}

/** Tags to put on or take off. It stays open: several can be on. */
export function TagChoice({ picks }: { picks: TorrentPicks }) {
  /** What was asked here, until the list says the same. */
  const asked = useSignal<ReadonlyMap<string, boolean>>(new Map());
  const typed = useSignal("");
  const state = (tag: string) => asked.value.get(tag) ?? ticked(picks, tag);
  const busy = (tag: string) =>
    tasks.value.some((task) => task.action === "tags" && task.about === tag && !task.finished);

  const press = async (tag: string) => {
    // Two tasks on one tag could end in either order.
    if (busy(tag)) return;
    const { value } = picks.now;
    const before = asked.value;
    const on = state(tag) !== true;
    asked.value = new Map(before).set(tag, on);
    if (await run("tags", value, picks, { tags: [tag], op: on ? "add" : "remove" }, tag)) {
      picks.relabel(value, (r) => ({
        tags: on ? [...new Set([...r.tags, tag])] : r.tags.filter((x) => x !== tag),
      }));
    } else {
      const back = new Map(asked.value);
      back.delete(tag);
      asked.value = back;
    }
  };
  const add = (e: Event) => {
    e.preventDefault();
    // The daemon keeps them in one text, with commas in between.
    const names = typed.value.split(",").map((x) => x.trim()).filter(Boolean);
    typed.value = "";
    for (const name of new Set(names)) if (state(name) !== true) void press(name);
  };
  const names = [...new Set([...(tags.value ?? []), ...asked.value.keys()])].sort((a, b) => a.localeCompare(b));
  return (
    <Loaded ready={tags.value !== null}>
      {names.length > 0 && (
        <ul class="min-h-0 overflow-y-auto">
          {names.map((tag) => (
            <li key={tag}>
              <button
                type="button"
                role="checkbox"
                aria-checked={state(tag)}
                aria-disabled={busy(tag)}
                onClick={() => void press(tag)}
                class={ITEM}
              >
                <Tick on={state(tag)} />
                <span class="min-w-0 flex-1 truncate">{tag}</span>
              </button>
            </li>
          ))}
        </ul>
      )}
      <form onSubmit={add} class={`flex shrink-0 gap-2 ${names.length ? "border-t border-line pt-2" : ""}`}>
        <input
          type="text"
          value={typed.value}
          onInput={(e) => (typed.value = e.currentTarget.value)}
          placeholder={t("label.new_tag")}
          aria-label={t("label.new_tag")}
          class="h-11 min-w-0 flex-1 rounded-md border border-line-strong bg-page px-2 text-base md:h-8 md:text-[0.8125rem]"
        />
        <button
          type="submit"
          disabled={!typed.value.trim()}
          class="h-11 cursor-pointer rounded-md px-3 text-[0.8125rem] font-semibold text-accent disabled:cursor-default disabled:opacity-60 md:h-8"
        >
          {t("label.add")}
        </button>
      </form>
    </Loaded>
  );
}
