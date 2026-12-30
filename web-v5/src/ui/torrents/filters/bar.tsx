import { useSignal } from "@preact/signals";
import { ChevronDown, TriangleAlert, X } from "lucide-preact";
import type { ComponentChildren } from "preact";
import { useEffect, useLayoutEffect, useRef } from "preact/hooks";
import { count } from "../../../format";
import { t } from "../../../i18n";
import { without } from "../../../state/filters";
import type { TorrentList } from "../../../state/list";
import { Choices, Groups } from "./choices";
import { ABOUT, type Group, type GroupId, groups, said, sum } from "./groups";

/** A menu's width, w-72, and the margin of the page. */
const WIDTH = 288 + 16;

/** Keep the keyboard in `box` when the filter button it was on goes away. */
export function useKeptFocus<E extends HTMLElement>(list: TorrentList) {
  const box = useRef<E>(null);
  const opened = useRef(false);
  useLayoutEffect(() => {
    if (opened.current && document.activeElement === document.body)
      box.current?.querySelector<HTMLElement>("button")?.focus();
    opened.current = true;
  }, [list.filters.value]);
  return box;
}

/** A button that opens a small panel, closed by Escape or a press outside. */
function Menu(props: { label: ComponentChildren; children: ComponentChildren }) {
  const open = useSignal(false);
  /** Opens towards the left where the right has no room. */
  const back = useSignal(false);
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
  useLayoutEffect(() => {
    const left = box.current?.getBoundingClientRect().left ?? 0;
    back.value = left + WIDTH > innerWidth;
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
        <div class={`absolute top-full z-20 mt-1 flex max-h-[min(28rem,60dvh)] w-72 flex-col gap-3 overflow-y-auto rounded-xl border border-line-strong bg-surface p-2 shadow-lg ${back.value ? "right-0" : "left-0"}`}>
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
        const whole = about ? `${t(about)}: ${name}` : name;
        return (
          <button
            key={`${f.field} ${f.value}`}
            type="button"
            aria-label={t("filter.off", { name: whole })}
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
  const all = groups(list);
  const box = useKeptFocus<HTMLDivElement>(list);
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
  const act = all.find((g) => g.id === "act");
  const clears = all.find((g) => g.id === "clears");
  const need = sum(act);
  const faults = [act, clears].filter((g): g is Group => g !== undefined);
  return (
    <div ref={box} class="flex flex-wrap items-center gap-2">
      {all
        .filter((g) => MENUS.includes(g.id))
        .map((g) => (
          <Menu
            key={g.id}
            label={
              <>
                {t(g.menu)}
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
      {(need > 0 || sum(clears) > 0) && (
        <Menu
          label={
            <>
              <span class="font-semibold text-text">
                {need ? t("filter.need", { count: need, n: count(need) }) : t("filter.faults")}
              </span>
              {need ? <TriangleAlert size={14} class="text-bad" aria-hidden="true" /> : down}
            </>
          }
        >
          <Groups list={list} groups={faults} />
        </Menu>
      )}
    </div>
  );
}
