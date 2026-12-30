import { useSignal } from "@preact/signals";
import { ChevronDown, TriangleAlert, X } from "lucide-preact";
import type { ComponentChildren } from "preact";
import { useEffect, useLayoutEffect, useRef } from "preact/hooks";
import { count } from "../../../format";
import { t } from "../../../i18n";
import { without } from "../../../state/filters";
import type { TorrentList } from "../../../state/list";
import { Choices, Groups } from "./choices";
import { ABOUT, type Group, type GroupId, groups, said } from "./groups";

/** A button that opens a small panel, closed by Escape or a press outside. */
function Menu(props: { label: ComponentChildren; children: ComponentChildren }) {
  const open = useSignal(false);
  const box = useRef<HTMLDivElement>(null);
  const button = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (!open.value) return;
    const outside = (e: Event) => {
      if (!box.current?.contains(e.target as Node)) open.value = false;
    };
    document.addEventListener("pointerdown", outside);
    document.addEventListener("focusin", outside);
    return () => {
      document.removeEventListener("pointerdown", outside);
      document.removeEventListener("focusin", outside);
    };
  }, [open.value]);
  return (
    <div
      ref={box}
      class="relative"
      onKeyDown={(e) => {
        if (e.key !== "Escape" || !open.value) return;
        open.value = false;
        button.current?.focus();
      }}
    >
      <button
        ref={button}
        type="button"
        aria-expanded={open.value}
        onClick={() => (open.value = !open.value)}
        class="flex h-9 cursor-pointer items-center gap-2 rounded-lg border border-line-strong bg-surface px-3 text-[0.8125rem] whitespace-nowrap text-muted hover:text-text"
      >
        {props.label}
      </button>
      {open.value && (
        <div class="absolute top-full left-0 z-20 mt-1 flex max-h-[min(28rem,60dvh)] w-72 flex-col gap-3 overflow-y-auto rounded-xl border border-line-strong bg-surface p-2 shadow-lg">
          {props.children}
        </div>
      )}
    </div>
  );
}

export function Chips({ list }: { list: TorrentList }) {
  return (
    <>
      {list.filters.value.map((f) => {
        const name = said(f);
        const about = ABOUT[f.field];
        return (
          <button
            key={`${f.field} ${f.value}`}
            type="button"
            aria-label={t("filter.off", { name })}
            onClick={() => list.filterBy(without(list.filters.value, f))}
            class="flex h-11 max-w-80 shrink-0 cursor-pointer items-center gap-2 rounded-full border border-accent bg-accent/20 px-3 text-[0.8125rem] md:h-9 md:rounded-lg"
          >
            {about && <span class="hidden text-muted md:inline">{t(about)}</span>}
            <span class="truncate font-semibold">{name}</span>
            <X size={14} class="shrink-0" aria-hidden="true" />
          </button>
        );
      })}
    </>
  );
}

export function ClearAll({ list }: { list: TorrentList }) {
  return (
    <button
      type="button"
      onClick={() => list.filterBy([])}
      class="cursor-pointer text-[0.8125rem] font-semibold whitespace-nowrap text-accent hover:underline"
    >
      {t("filter.clear")}
    </button>
  );
}

const MENUS: readonly GroupId[] = ["status", "tracker", "category", "tag"];

/** The filters where there is no room for the panel: a row of menus. */
export function FilterBar({ list }: { list: TorrentList }) {
  const all = groups(list.facets.value, list.filters.value);
  const box = useRef<HTMLDivElement>(null);
  const moved = useRef(false);
  // The menu or chip that was pressed is gone: keep the keyboard in the bar.
  useLayoutEffect(() => {
    if (moved.current && document.activeElement === document.body)
      box.current?.querySelector<HTMLElement>("button")?.focus();
    moved.current = true;
  }, [list.filters.value]);
  const down = <ChevronDown size={14} aria-hidden="true" />;
  if (list.filters.value.length) {
    return (
      <div ref={box} class="flex flex-wrap items-center gap-2">
        <Chips list={list} />
        <Menu
          label={
            <>
              {t("filter.add")}
              {down}
            </>
          }
        >
          <Groups list={list} groups={all} />
        </Menu>
        <ClearAll list={list} />
      </div>
    );
  }
  const need = all.find((g) => g.id === "act")?.choices.reduce((n, c) => n + (c.count ?? 0), 0) ?? 0;
  const faults = all.filter((g: Group) => g.id === "act" || g.id === "clears");
  return (
    <div ref={box} class="flex flex-wrap items-center gap-2">
      {all
        .filter((g) => MENUS.includes(g.id))
        .map((g) => (
          <Menu
            key={g.id}
            label={
              <>
                {t(ABOUT[g.choices[0]!.field] ?? g.label)}
                <span class="font-semibold text-text">{t(g.id === "status" ? "filter.all" : "filter.any")}</span>
                {down}
              </>
            }
          >
            <div>
              <Choices list={list} group={g} whole />
            </div>
          </Menu>
        ))}
      {need > 0 && (
        <Menu
          label={
            <>
              <span class="font-semibold text-text">{t("filter.need", { count: need, n: count(need) })}</span>
              <TriangleAlert size={14} class="text-bad" aria-hidden="true" />
            </>
          }
        >
          <Groups list={list} groups={faults} />
        </Menu>
      )}
    </div>
  );
}
