import { FolderPlus, Plus, X } from "lucide-preact";
import type { ComponentChildren } from "preact";
import { useEffect, useId, useRef } from "preact/hooks";
import { t } from "../i18n";
import { type Group, isGroup, newId, nextTo, put } from "../state/tree";
import { Fault, PICK, type Wrongs } from "./value-fields";

export const ICON = "flex size-11 shrink-0 cursor-pointer items-center justify-center rounded-md text-muted hover:text-text md:size-8";

interface Shared<L> {
  /** The ways the conditions of a group can go together. */
  kinds: readonly Group<L>["kind"][];
  wrong: Wrongs;
  /** What to know of a group. */
  hint?: (group: Group<L>) => string | undefined;
  newLine: () => L;
  /** One condition. `set` replaces it, or takes it out. */
  line: (line: L, set: (next: L | null) => void) => ComponentChildren;
}
type Swap<L> = (id: number, next: L | Group<L> | null) => void;

/** Conditions, in groups that go inside one another. Each line has its id as `data-item`. */
export function ConditionTree<L extends { id: number }>(props: Shared<L> & { root: Group<L>; onChange: (root: Group<L>) => void }) {
  const { root } = props;
  const box = useRef<HTMLDivElement>(null);
  /** What takes the focus once it is drawn. */
  const next = useRef<number | null>(null);
  useEffect(() => {
    if (next.current === null) return;
    const at = box.current?.querySelector<HTMLElement>(`[data-item="${next.current}"]`);
    next.current = null;
    (at?.querySelector<HTMLElement>("select") ?? at)?.focus();
  });
  const swap: Swap<L> = (id, item) => {
    if (!item) next.current = nextTo(root, id);
    // A new one was put in this group: it is the last.
    else if (isGroup(item) && item.of.length > (find(root, id)?.of.length ?? 0)) {
      const last = item.of.at(-1);
      next.current = last ? (isGroup(last) ? (last.of[0]?.id ?? last.id) : last.id) : null;
    }
    props.onChange(id === root.id && item && isGroup(item) ? item : put(root, id, item));
  };
  return (
    <div ref={box}>
      <Items group={root} {...props} swap={swap} />
    </div>
  );
}

const find = <L extends { id: number }>(group: Group<L>, id: number): Group<L> | undefined =>
  group.id === id ? group : group.of.flatMap((x) => (isGroup(x) ? (find(x, id) ?? []) : []))[0];

function Items<L extends { id: number }>({ group, nested, swap, ...shared }: Shared<L> & { group: Group<L>; nested?: boolean; swap: Swap<L> }) {
  const { wrong, hint, newLine, line } = shared;
  const id = useId();
  const add = (item: L | Group<L>) => swap(group.id, { ...group, of: [...group.of, item] });
  const button = "inline-flex h-11 cursor-pointer items-center gap-1.5 rounded-md border border-line-strong px-2.5 font-semibold hover:bg-raised md:h-8";
  return (
    <div
      role="group"
      aria-label={t(`wf.${group.kind}`)}
      data-item={group.id}
      tabIndex={-1}
      class={`flex flex-col gap-2 outline-none ${nested ? "rounded-lg bg-raised p-2.5" : ""}`}
    >
      <div class="flex items-center gap-2">
        <select
          aria-label={t("wf.group_kind")}
          value={group.kind}
          aria-invalid={wrong.has(group.id)}
          aria-describedby={`${id}-wrong`}
          onChange={(e) => swap(group.id, { ...group, kind: e.currentTarget.value as Group<L>["kind"] })}
          class={`${PICK} font-semibold`}
        >
          {shared.kinds.map((kind) => (
            <option key={kind} value={kind}>
              {t(`wf.${kind}`)}
            </option>
          ))}
        </select>
        {nested && (
          <button type="button" aria-label={t("wf.remove_group")} title={t("wf.remove_group")} onClick={() => swap(group.id, null)} class={`${ICON} ml-auto`}>
            <X size={16} aria-hidden="true" />
          </button>
        )}
      </div>
      <Fault id={`${id}-wrong`} wrong={wrong.get(group.id)} hint={hint?.(group)} />
      {group.of.map((item) =>
        isGroup(item) ? (
          <Items key={item.id} group={item} nested swap={swap} {...shared} />
        ) : (
          <div key={item.id} data-item={item.id} class="border-t border-line pt-2 first:border-t-0">
            {line(item, (next) => swap(item.id, next))}
          </div>
        ),
      )}
      <div class="flex gap-2">
        <button type="button" onClick={() => add(newLine())} class={button}>
          <Plus size={15} aria-hidden="true" />
          {t("wf.condition")}
        </button>
        <button type="button" onClick={() => add({ id: newId(), kind: "any", of: [newLine()] })} class={button}>
          <FolderPlus size={15} aria-hidden="true" />
          {t("wf.group")}
        </button>
      </div>
    </div>
  );
}
