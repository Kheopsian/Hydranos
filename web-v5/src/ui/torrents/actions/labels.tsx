import { useSignal } from "@preact/signals";
import { Check, Minus } from "lucide-preact";
import type { ComponentChildren } from "preact";
import { useEffect, useLayoutEffect, useRef } from "preact/hooks";
import { t } from "../../../i18n";
import { categories, readLabels, tags, type Ticked, unread, worn } from "../../../state/labels";
import { mask } from "../../../state/private";
import type { TorrentPicks } from "../../../state/selection";
import { run, tasks } from "../../../state/tasks";
import { MENU_ITEM } from "../../menu";
import { TextInput } from "../../text-input";

export function Tick({ on }: { on: Ticked }) {
  const Icon = on === "mixed" ? Minus : Check;
  return (
    <span class="flex w-4 shrink-0 justify-center text-accent">
      {on !== false && <Icon size={15} aria-hidden="true" />}
    </span>
  );
}

function Loaded({ ready, children }: { ready: boolean; children: ComponentChildren }) {
  const box = useRef<HTMLDivElement>(null);
  useEffect(() => void readLabels(), []);
  // "Try again" leaves with the focus: Escape must still close the menu.
  useLayoutEffect(() => {
    if (document.activeElement === document.body) box.current?.focus({ preventScroll: true });
  }, [ready, unread.value]);
  return (
    <div ref={box} tabIndex={-1} class="flex min-h-0 flex-col gap-3 outline-none">
      {ready ? (
        children
      ) : unread.value ? (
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
      )}
    </div>
  );
}

/** One category for everything selected. */
export function CategoryChoice({ picks, close }: { picks: TorrentPicks; close: () => void }) {
  const moves = useSignal(false);
  const now = picks.now.value;
  const facets = picks.list.facets.value;
  // Two tasks could end in either order.
  const busy = tasks.value.some((task) => task.action === "category" && !task.finished);
  const pick = (name: string) => {
    close();
    const params = { category: name, move_files: moves.value };
    void run("category", now, picks, params, name || t("filter.no_category"));
  };
  const known = categories.value ?? [];
  // Torrents can have one that was never created: it is shown, not offered.
  const others = new Set(now.by === "rows" ? [...now.rows.values()].map((r) => r.category) : Object.keys(facets?.category ?? {}));
  for (const { name } of known) others.delete(name);
  others.delete("");
  const lines = [
    ...known.map(({ name, save_path, mode }) => ({ name, folder: save_path, mode, off: false })),
    ...[...others].filter((name) => worn(now, facets, "category", name)).map((name) => ({ name, folder: "", mode: picks.view, off: true })),
    { name: "", folder: "", mode: picks.view, off: false },
  ];
  return (
    <Loaded ready={categories.value !== null}>
      <ul class="min-h-0 overflow-y-auto">
        {lines.map(({ name, folder, mode, off }) => {
          const on = worn(now, facets, "category", name);
          return (
            <li key={name}>
              <button
                type="button"
                title={mask.folder(folder) || undefined}
                // Without a folder, there is nowhere to move the files.
                disabled={busy || off || (moves.value && !folder)}
                onClick={() => pick(name)}
                class={MENU_ITEM}
              >
                <Tick on={on} />
                <span class="min-w-0 flex-1 truncate">{mask.category(name) || t("filter.no_category")}</span>
                {on === true && <span class="sr-only">{t("label.current")}</span>}
                {folder && mode !== picks.view && (
                  <span class="text-xs font-normal text-muted">{t("label.other_engine")}</span>
                )}
              </button>
            </li>
          );
        })}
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

/** Tags to put on or take off. It stays open: several can be on. */
export function TagChoice({ picks }: { picks: TorrentPicks }) {
  const typed = useSignal("");
  const field = useRef<HTMLInputElement>(null);
  const now = picks.now.value;
  const facets = picks.list.facets.value;
  const running = tasks.value.filter((task) => task.action === "tags" && !task.finished);
  const busy = (tag: string) => running.find((task) => task.about === tag);
  /** What is being done counts as done. */
  const state = (tag: string): Ticked => {
    const task = busy(tag);
    return task ? task.params.op === "add" : worn(now, facets, "tag", tag);
  };
  const press = (tag: string) => {
    // Two tasks on one tag could end in either order.
    if (busy(tag)) return;
    const op = state(tag) === true ? "remove" : "add";
    void run("tags", picks.now.value, picks, { tags: [tag], op }, tag);
  };
  const add = (e: Event) => {
    e.preventDefault();
    // The daemon keeps them in one text, with commas in between.
    const wanted = new Set(typed.value.split(",").map((x) => x.trim()).filter(Boolean));
    // One that is being taken off stays in the field, to be added after.
    typed.value = [...wanted].filter((tag) => busy(tag) && state(tag) !== true).join(", ");
    for (const tag of wanted) if (state(tag) !== true) press(tag);
    field.current?.focus();
  };
  // The daemon lists those of one engine: the torrents may have others.
  const names = new Set([
    ...(tags.value ?? []),
    ...Object.keys(facets?.tag ?? {}),
    ...(now.by === "rows" ? [...now.rows.values()].flatMap((r) => r.tags) : (now.put?.tags.keys() ?? [])),
    ...running.flatMap((task) => task.params.tags ?? []),
  ]);
  return (
    <Loaded ready={tags.value !== null}>
      {names.size > 0 && (
        <ul class="min-h-0 overflow-y-auto">
          {[...names]
            .sort((a, b) => a.localeCompare(b))
            .map((tag) => (
              <li key={tag}>
                <button
                  type="button"
                  role="checkbox"
                  aria-checked={state(tag)}
                  aria-disabled={!!busy(tag)}
                  onClick={() => press(tag)}
                  class={MENU_ITEM}
                >
                  <Tick on={state(tag)} />
                  <span class="min-w-0 flex-1 truncate">{mask.tag(tag)}</span>
                </button>
              </li>
            ))}
        </ul>
      )}
      <form onSubmit={add} class={`flex shrink-0 gap-2 ${names.size ? "border-t border-line pt-2" : ""}`}>
        <TextInput
          box={field}
          value={typed.value}
          onInput={(value) => (typed.value = value)}
          placeholder={t("label.new_tag")}
          name={t("label.new_tag")}
          class="flex-1"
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
